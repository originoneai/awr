#![cfg(feature = "pg-tests")]

mod common;
#[path = "fixtures/workstream_access.rs"]
mod fixture;
#[path = "fixtures/delivery_integration.rs"]
mod integration_fixture;
#[path = "fixtures/delivery_acceptance.rs"]
mod source_fixture;

use VerificationOutcome::{Failed, Passed, Running, Unknown};
use awr_team::delivery::*;
use awr_team::{CompletionStage, ManualAttestationPolicy, WorkContract, request_hash};
use awr_team_pg::*;
use fixture::{A, PROJECT, TENANT, command, prepare, query, setup};
use integration_fixture::{
    CONTENT, Fixture, INPUT, SUPERVISOR, WORKER, run, setup_content_integration,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use source_fixture::SourceFixture;
use tokio_postgres::Client;

fn text(value: &Value) -> String {
    value.as_str().unwrap().to_owned()
}

fn outcome<T>(result: &PgResult<T>) -> String {
    match result {
        Ok(_) => "ok".to_owned(),
        Err(error) => format!("{error:?}"),
    }
}

async fn change(db: &Client, statement: &str) {
    assert_eq!(db.execute(statement, &[]).await.unwrap(), 1, "{statement}");
}

async fn count(db: &Client, table: &str) -> i64 {
    db.query_one(
        &format!("SELECT count(*) FROM awr_team.{table} WHERE work_id='a'"),
        &[],
    )
    .await
    .unwrap()
    .get(0)
}

async fn facts(case: &Fixture) -> Value {
    let store = DeliveryReleaseStore::from_config(case.config.clone());
    json!(
        store
            .five_fact_projection(TENANT, PROJECT, "a")
            .await
            .unwrap()
    )
}

async fn view(case: &Fixture, operation: &str) -> PgResult<Value> {
    let mut request = query(operation);
    if operation != "work.inbox" {
        request.work_id = Some("a".to_owned());
    }
    case.reads
        .query(TENANT, PROJECT, SUPERVISOR, request)
        .await
        .map(|answer| answer["data"].clone())
}

async fn neutral(case: &Fixture) -> Value {
    let response = case.store.inspect(TENANT, PROJECT, A, "a").await.unwrap();
    response.get("data").cloned().unwrap_or(response)
}

fn live_fact(response: &Value, fact: &str) -> bool {
    response["facts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["fact_id"] == fact && entry["current"] == true)
}

fn mentions_run(value: &Value, run_id: &str) -> bool {
    match value {
        Value::Object(map) => {
            map.get("run_id").is_some_and(|id| id == run_id)
                || map.values().any(|item| mentions_run(item, run_id))
        }
        Value::Array(list) => list.iter().any(|item| mentions_run(item, run_id)),
        _ => false,
    }
}

async fn finalize(case: &Fixture, key: &str) -> PgResult<Value> {
    let header = prepare(&case.reads, SUPERVISOR, "a").await;
    finish_given(case, &header, key).await
}

async fn check_blocked(case: &Fixture, label: &str) {
    let status = facts(case).await;
    let finished = finalize(case, label).await;
    let receipts = count(&case.admin, "completion_receipts").await;
    eprintln!(
        "{label}: merged={} closable={} finalize={} completions={receipts}",
        status["merged"]["status"],
        status["goal_closable"],
        outcome(&finished)
    );
    assert_ne!(status["merged"]["status"], "satisfied");
    assert_eq!(status["goal_closable"], false);
    assert!(finished.is_err());
    assert_eq!(receipts, 0);
}

async fn start_dispatch(case: &Fixture) -> String {
    let prepared = case.prepared().await;
    let intent = text(&prepared["integration_id"]);
    let lease = case.leased(&intent).await;
    case.dispatched(&intent, &text(&lease["lease_id"])).await;
    intent
}

async fn confirmed() -> SourceFixture {
    let source = SourceFixture::new(false).await;
    source.f.check("r17-initial", Passed).await;
    source.f.integrate().await;
    let state = facts(&source.f).await;
    assert_eq!(state["goal_closable"], true);
    assert_eq!(state["merged"]["status"], "satisfied");
    assert_eq!(count(&source.f.admin, "completion_receipts").await, 0);
    source
}

async fn confirm_fact(
    case: &Fixture,
    key: &str,
    intent: &str,
    observation: &str,
) -> PgResult<Value> {
    let request = case.confirm_request(key, intent, observation);
    case.store
        .confirm_integration(TENANT, PROJECT, WORKER, request)
        .await
        .map(|answer| answer["data"].clone())
}

async fn readiness(case: &Fixture, key: &str) -> PgResult<Value> {
    let mut request = case.request.clone();
    request.request_id = key.into();
    case.store
        .prepare_integration(TENANT, PROJECT, SUPERVISOR, request)
        .await
}

fn reservation(case: &Fixture, label: &str) -> ReserveDeliveryInspection {
    ReserveDeliveryInspection {
        read_set: case.set.clone(),
        lease_seconds: 90,
        request_id: format!("check-{label}"),
        connector_id: case.request.connector_id.clone(),
        candidate_digest: case.request.candidate_digest.clone(),
        connector_version: case.request.connector_version.clone(),
    }
}

async fn ordered_input(
    case: &Fixture,
    label: &str,
    entries: Vec<DeliveryRecord>,
) -> IngestDeliveryFacts {
    let reserved = case
        .store
        .reserve_inspection(TENANT, PROJECT, WORKER, reservation(case, label))
        .await
        .unwrap();
    let records = entries
        .into_iter()
        .map(|record| DeliveryEnvelope {
            record,
            protocol_version: DELIVERY_PROTOCOL_VERSION,
            protocol: DELIVERY_PROTOCOL.to_owned(),
        })
        .collect();
    IngestDeliveryFacts {
        connector_id: case.request.connector_id.clone(),
        inspection_id: text(&reserved["data"]["inspection_id"]),
        read_set: case.set.clone(),
        records,
        event_id: label.into(),
        request_id: format!("report-{label}"),
    }
}

async fn ingest(case: &Fixture, input: IngestDeliveryFacts) -> PgResult<Value> {
    case.store
        .ingest_facts(TENANT, PROJECT, WORKER, input)
        .await
        .map(|answer| answer["data"]["observation_receipt"].clone())
}

fn observed_check(case: &Fixture, key: &str, outcome: VerificationOutcome) -> DeliveryRecord {
    DeliveryRecord::Verification(VerificationRun {
        check: "report".to_owned(),
        run_id: key.to_owned(),
        binding: case.selection.candidate.binding.clone(),
        provenance: FactProvenance {
            source: FactSource::AdapterObservation,
            reference: format!("fixture://validation/{key}"),
            observed_at_unix_ms: Some(123),
            recorded_at_unix_ms: 456,
        },
        result_artifact: (outcome == Passed)
            .then(|| case.selection.candidate.manifest.entries[0].clone()),
        outcome,
    })
}

#[tokio::test]
async fn delayed_mixed_batch_does_not_replace_newer_verification_or_integration() {
    let source = SourceFixture::new(false).await;
    let case = &source.f;
    case.check("starting-point", Passed).await;
    let intent = start_dispatch(case).await;
    let early = ordered_input(
        case,
        "early",
        vec![
            observed_check(case, "slow-pass", Passed),
            case.observation(&intent, IntegrationOutcome::Applied),
        ],
    )
    .await;
    let late = ordered_input(
        case,
        "late",
        vec![
            case.observation(&intent, IntegrationOutcome::Rejected),
            observed_check(case, "fresh-failure", Failed),
        ],
    )
    .await;
    let winner = ingest(case, late).await.unwrap();
    let delayed = ingest(case, early.clone()).await.unwrap();
    assert_eq!(winner["state"], "applied");
    assert_eq!(delayed["state"], "superseded");
    assert_eq!(ingest(case, early).await.unwrap(), delayed);
    let display = neutral(case).await;
    for index in 0..2 {
        assert!(live_fact(&display, &text(&winner["fact_ids"][index])));
        assert!(!live_fact(&display, &text(&delayed["fact_ids"][index])));
    }
    let result = confirm_fact(
        case,
        "inspect-late",
        &intent,
        &text(&delayed["fact_ids"][1]),
    )
    .await;
    eprintln!(
        "generations {} then {}: superseded current={:?}",
        winner["generation"],
        delayed["generation"],
        result.as_ref().ok().map(|receipt| &receipt["current"])
    );
    assert!(!result.is_ok_and(|receipt| receipt["current"] == true));
    assert_ne!(facts(case).await["verified"]["status"], "satisfied");
    case.check("corrected", Passed).await;
    assert_eq!(facts(case).await["verified"]["status"], "satisfied");
    check_blocked(case, "delayed-observation").await;
}

#[tokio::test]
async fn external_merge_and_neutral_head_follow_applied_state() {
    let case = setup_content_integration().await;
    let DeliveryRecord::IntegrationObservation(mut observation) =
        case.observation("external-target", IntegrationOutcome::Applied)
    else {
        unreachable!()
    };
    observation.request_id = None;
    let fact = case
        .ingest_record(
            "outside",
            DeliveryRecord::IntegrationObservation(observation),
        )
        .await;
    for state in ["applied", "superseded", "applied"] {
        change(
            &case.admin,
            &format!("UPDATE awr_team.delivery_inbox SET state='{state}' WHERE event_id='outside'"),
        )
        .await;
        let current = live_fact(&neutral(&case).await, &fact);
        let merged = facts(&case).await["merged"]["status"] == "satisfied";
        eprintln!("external {state}: current={current} merged={merged}");
        assert_eq!((current, merged), (state == "applied", state == "applied"));
    }
}

#[tokio::test]
async fn eligibility_copy_at_confirmation_must_match_the_preparation() {
    let source = SourceFixture::new(false).await;
    let case = &source.f;
    case.check("checked", Passed).await;
    let intent = start_dispatch(case).await;
    let observation = case
        .ingest_record(
            "report-ready",
            case.observation(&intent, IntegrationOutcome::Applied),
        )
        .await;
    change(&case.admin, "UPDATE awr_team.delivery_integration_intents SET eligibility_json=jsonb_set(eligibility_json,'{read_set,authority_version}',to_jsonb('83'::text)) WHERE state='dispatched' AND eligibility_json#>>'{read_set,authority_version}'=request_json#>>'{prepare,read_set,authority_version}' AND eligibility_json#>>'{read_set,authority_version}'<>'83'").await;
    let result = confirm_fact(case, "confirm-copy", &intent, &observation).await;
    let row = case.admin.query_one("SELECT state,confirmation_current,request_json#>>'{prepare,read_set,authority_version}',eligibility_json#>>'{read_set,authority_version}' FROM awr_team.delivery_integration_intents WHERE id=$1", &[&intent]).await.unwrap();
    let current = row.get::<_, Option<bool>>(1);
    eprintln!(
        "authority prepare={} eligibility={} confirm={} returned_current={:?} stored_state={} stored_current={current:?} guards={}",
        row.get::<_, String>(2),
        row.get::<_, String>(3),
        outcome(&result),
        result.as_ref().ok().map(|value| &value["current"]),
        row.get::<_, String>(0),
        case.guards().await
    );
    check_blocked(case, "copy-recheck").await;
    assert_ne!(
        current,
        Some(true),
        "a stored authority mismatch must not be confirmed as current"
    );
}

#[tokio::test]
async fn eligibility_and_preparation_each_retain_all_original_fields() {
    let source = confirmed().await;
    let case = &source.f;
    let original = case.admin.query_one("SELECT request_json,eligibility_json FROM awr_team.delivery_integration_intents WHERE state='confirmed'", &[]).await.unwrap();
    let request: Value = original.get(0);
    let eligibility: Value = original.get(1);
    let mut checked = 0;
    for column in ["request_json", "eligibility_json"] {
        for field in [
            "connector_id",
            "connector_version",
            "candidate_digest",
            "selection_version",
            "read_set,authority_version",
            "read_set,source_snapshot_id",
            "read_set,ownership_version",
            "read_set,coordinator_epoch",
            "read_set,contract_hash",
            "read_set,workstream_id",
            "read_set,work_id",
        ] {
            let prefix = if column == "request_json" {
                "prepare,"
            } else {
                ""
            };
            let path = format!("{prefix}{field}");
            let sql = format!(
                "UPDATE awr_team.delivery_integration_intents SET {column}=jsonb_set({column},'{{{path}}}',to_jsonb('734'::text)) WHERE {column}#>>'{{{path}}}'<>'734'"
            );
            change(&case.admin, &sql).await;
            let projected = facts(case).await;
            let result = source.try_finalize(&format!("matrix-{checked}")).await;
            eprintln!(
                "{column} {field}: merged={} finalize={}",
                projected["merged"]["status"],
                outcome(&result)
            );
            assert_ne!(projected["merged"]["status"], "satisfied");
            assert!(result.is_err());
            assert_eq!(case.admin.execute("UPDATE awr_team.delivery_integration_intents SET request_json=$1,eligibility_json=$2 WHERE state='confirmed'", &[&request,&eligibility]).await.unwrap(),1);
            checked += 1;
        }
    }
    assert_eq!(checked, 22);
    assert_eq!(count(&case.admin, "completion_receipts").await, 0);
    source.try_finalize("intact-matrix").await.unwrap();
}

#[tokio::test]
async fn numeric_selection_version_is_not_the_prepared_string_version() {
    let source = confirmed().await;
    let case = &source.f;
    change(&case.admin, "UPDATE awr_team.delivery_integration_intents SET request_json=jsonb_set(request_json,'{prepare,selection_version}',to_jsonb((request_json#>>'{prepare,selection_version}')::bigint)) WHERE jsonb_typeof(request_json#>'{prepare,selection_version}')='string'").await;
    let stored: Value = case
        .admin
        .query_one(
            "SELECT request_json->'prepare' FROM awr_team.delivery_integration_intents",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert!(serde_json::from_value::<PrepareDeliveryIntegration>(stored).is_err());
    let schedule = schedule(case).await;
    let projection = facts(case).await;
    let result = source.try_finalize("typed-selection").await;
    let receipts = count(&case.admin, "completion_receipts").await;
    eprintln!(
        "prepare.selection_version=number eligibility.selection_version=string schedule={} merged={} closable={} finalize={} completions={receipts}",
        outcome(&schedule),
        projection["merged"]["status"],
        projection["goal_closable"],
        outcome(&result)
    );
    assert!(schedule.is_err());
    assert!(
        result.is_err() && receipts == 0 && projection["merged"]["status"] != "satisfied",
        "typed preparation and completion must agree"
    );
}

#[tokio::test]
async fn claim_epoch_is_live_but_confirmation_status_is_historical() {
    let source = confirmed().await;
    let case = &source.f;
    let intent = case.integrate().await;
    for epoch in ["later-epoch", case.set.coordinator_epoch.as_str()] {
        assert_eq!(
            case.admin
                .execute(
                    "UPDATE awr_team.claims SET coordinator_epoch=$1 WHERE id=$2",
                    &[&epoch, &case.selection.claim_id]
                )
                .await
                .unwrap(),
            1
        );
        let detail = case
            .store
            .inspect_integration(TENANT, PROJECT, SUPERVISOR, "a", &intent)
            .await
            .unwrap();
        let expected = epoch == case.set.coordinator_epoch;
        assert_eq!(detail["confirmation_current"], true);
        assert_eq!(detail["current_binding"], expected);
        assert_eq!(neutral(case).await["selected_current"], expected);
        assert_eq!(
            facts(case).await["merged"]["status"] == "satisfied",
            expected
        );
        eprintln!(
            "epoch restored={expected}: original confirmation current=true, current_binding={}",
            detail["current_binding"]
        );
    }
}

#[tokio::test]
async fn inspection_columns_and_applied_state_are_rechecked_on_completion() {
    let source = confirmed().await;
    let case = &source.f;
    let inspection: String = case.admin.query_one("SELECT inbox.inspection_id FROM awr_team.delivery_integration_intents intent JOIN awr_team.delivery_facts fact ON fact.id=intent.confirmation_fact_id JOIN awr_team.delivery_inbox inbox ON inbox.id=fact.inbox_id", &[]).await.unwrap().get(0);
    change(&case.admin,"INSERT INTO awr_team.delivery_candidates(tenant_id,project_id,binding_digest,work_id,candidate_id,candidate_version,body_json) SELECT tenant_id,project_id,repeat('7',64),work_id,'another-candidate',candidate_version,body_json FROM awr_team.delivery_candidates WHERE work_id='a'").await;
    for (index, (field, replacement)) in [
        ("source_snapshot_id", "'other'"),
        ("coordinator_epoch", "'previous'"),
        ("selection_version", "selection_version+1"),
        ("ownership_version", "ownership_version+1"),
        ("connector_version", "connector_version+1"),
        ("binding_digest", "repeat('7',64)"),
    ]
    .into_iter()
    .enumerate()
    {
        let original: String = case
            .admin
            .query_one(
                &format!("SELECT {field}::text FROM awr_team.delivery_inspections WHERE id=$1"),
                &[&inspection],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(
            case.admin
                .execute(
                    &format!(
                        "UPDATE awr_team.delivery_inspections SET {field}={replacement} WHERE id=$1"
                    ),
                    &[&inspection]
                )
                .await
                .unwrap(),
            1
        );
        check_blocked(case, &format!("inspection-{index}")).await;
        let cast = if field.ends_with("version") {
            "::bigint"
        } else {
            ""
        };
        assert_eq!(case.admin.execute(&format!("UPDATE awr_team.delivery_inspections SET {field}=$2::text{cast} WHERE id=$1"), &[&inspection, &original]).await.unwrap(),1);
    }
    assert_eq!(
        case.admin
            .execute(
                "UPDATE awr_team.delivery_inbox SET state='superseded' WHERE inspection_id=$1",
                &[&inspection]
            )
            .await
            .unwrap(),
        1
    );
    check_blocked(case, "after-inbox-change").await;
    assert_eq!(
        case.admin
            .execute(
                "UPDATE awr_team.delivery_inbox SET state='applied' WHERE inspection_id=$1",
                &[&inspection]
            )
            .await
            .unwrap(),
        1
    );
    source.try_finalize("restored-inspection").await.unwrap();
}

async fn schedule(case: &Fixture) -> PgResult<Value> {
    let request = DeliveryScheduleQuery {
        work_id: "a".into(),
        connector_id: "git".into(),
        cursor: None,
        limit: 16,
    };
    case.store.schedule(TENANT, PROJECT, WORKER, request).await
}

async fn store_json(db: &Client, table: &str, column: &str, id: &str, value: &Value) {
    let sql = format!("UPDATE awr_team.{table} SET {column}=$2 WHERE id=$1");
    assert_eq!(db.execute(&sql, &[&id, value]).await.unwrap(), 1);
}

async fn envelope(case: &Fixture, id: &str) -> Value {
    case.admin
        .query_one(
            "SELECT envelope_json FROM awr_team.delivery_facts WHERE id=$1",
            &[&id],
        )
        .await
        .unwrap()
        .get(0)
}

async fn replace_envelope(case: &Fixture, id: &str, value: &Value) {
    store_json(&case.admin, "delivery_facts", "envelope_json", id, value).await;
}

async fn add_sibling(case: &Fixture, basis: &str, label: &str) {
    let mut copy = envelope(case, basis).await;
    let reference = format!("fixture://batch/{label}");
    copy["record"]["data"]["observation_reference"] = json!(reference);
    serde_json::from_value::<DeliveryEnvelope>(copy.clone())
        .unwrap()
        .validate()
        .unwrap();
    let slot = request_hash(&json!(["integration_content_proof", reference])).unwrap();
    assert_eq!(case.admin.execute("INSERT INTO awr_team.delivery_facts(tenant_id, project_id, id, inbox_id, slot, envelope_json) SELECT tenant_id, project_id, $2, inbox_id, $3, $4 FROM awr_team.delivery_facts WHERE id=$1", &[&basis,&label,&slot,&copy]).await.unwrap(),1);
}

#[tokio::test]
async fn rewritten_proof_batch_counts_proofs_separately_from_ingest_records() {
    let case = setup_content_integration().await;
    let intent = start_dispatch(&case).await;
    let mut records = case.rewritten_records(&intent);
    let DeliveryRecord::IntegrationContentProof(base) = records.pop().unwrap() else {
        unreachable!()
    };
    for index in 1..=30 {
        let mut sibling = base.clone();
        sibling.observation_reference = format!("fixture://evidence/{index}");
        records.push(DeliveryRecord::IntegrationContentProof(sibling));
    }
    records.push(DeliveryRecord::IntegrationContentProof(base));
    let input = ordered_input(&case, "boundary", records).await;
    let mut oversized = input.clone();
    oversized.records.push(DeliveryEnvelope {
        protocol: DELIVERY_PROTOCOL.into(),
        protocol_version: DELIVERY_PROTOCOL_VERSION,
        record: observed_check(&case, "one-more", Passed),
    });
    assert!(ingest(&case, oversized).await.is_err());
    let batch = ingest(&case, input).await.unwrap();
    let ids = batch["fact_ids"].as_array().unwrap();
    assert_eq!(ids.len(), 32);
    let observation = text(&ids[0]);
    let matching = text(&ids[31]);
    add_sibling(&case, &matching, "proof-32").await;
    add_sibling(&case, &matching, "proof-33").await;
    let over = confirm_fact(&case, "too-many-proofs", &intent, &observation).await;
    assert!(matches!(over, Err(PgError::EvidenceInvalid)));
    assert_eq!(case.guards().await, 1);
    change(
        &case.admin,
        "DELETE FROM awr_team.delivery_facts WHERE id='proof-33'",
    )
    .await;
    let intact = envelope(&case, "proof-32").await;
    let mut invalid = intact.clone();
    invalid["record"]["data"]["provenance"]["reference"] = json!("");
    replace_envelope(&case, "proof-32", &invalid).await;
    let invalid_before = confirm_fact(&case, "invalid-sibling", &intent, &observation).await;
    assert!(invalid_before.is_err());
    replace_envelope(&case, "proof-32", &intact).await;
    let exact = confirm_fact(&case, "valid-batch", &intent, &observation)
        .await
        .unwrap();
    assert_eq!(exact["current"], true);
    assert_eq!(exact["content_proof"]["fact_id"], matching);
    assert_eq!(facts(&case).await["merged"]["status"], "satisfied");
    eprintln!(
        "33 records refused; 33 proofs={}; malformed sibling={}; 32 proofs confirmed, matching witness selected",
        outcome(&over),
        outcome(&invalid_before)
    );
    replace_envelope(&case, "proof-32", &invalid).await;
    check_blocked(&case, "sibling-after").await;
    replace_envelope(&case, "proof-32", &envelope(&case, &matching).await).await;
    check_blocked(&case, "duplicate-after").await;
    replace_envelope(&case, "proof-32", &intact).await;
    add_sibling(&case, &matching, "proof-33").await;
    check_blocked(&case, "limit-after").await;
    change(
        &case.admin,
        "DELETE FROM awr_team.delivery_facts WHERE id='proof-33'",
    )
    .await;
    finalize(&case, "batch-restored").await.unwrap();
}

#[tokio::test]
async fn required_slot_survives_combined_kind_name_and_outcome_drift_until_renewal() {
    let source = confirmed().await;
    let case = &source.f;
    for (index, result) in [Failed, Running, Unknown, Failed].into_iter().enumerate() {
        let label = format!("drift-{index}");
        let id = case.check(&label, result.clone()).await;
        let mut record = envelope(case, &id).await;
        let edit = &mut record["record"];
        edit["data"]["check"] = json!(format!("alternate-{index}"));
        match index {
            0 => edit["data"]["provenance"]["source"] = json!("caller_declared"),
            1 => edit["kind"] = json!("other"),
            2 => {
                edit["data"].as_object_mut().unwrap().remove("check");
                edit["data"]["outcome"] = json!({"status":"unknown"});
            }
            _ => {
                edit.as_object_mut().unwrap().remove("kind");
                edit["data"].as_object_mut().unwrap().remove("outcome");
            }
        }
        let header = prepare(&case.reads, SUPERVISOR, "a").await;
        replace_envelope(case, &id, &record).await;
        let before = facts(case).await;
        let display = neutral(case).await;
        let attempt = finish_given(case, &header, &label).await;
        eprintln!(
            "{label}: initial={result:?}, verified={} neutral_current={} finalize={}",
            before["verified"]["status"],
            live_fact(&display, &id),
            outcome(&attempt)
        );
        assert!(!live_fact(&display, &id));
        assert_ne!(before["verified"]["status"], "satisfied");
        assert_eq!(before["goal_closable"], false);
        assert!(attempt.is_err());
        assert_eq!(count(&case.admin, "completion_receipts").await, 0);
        let renewed = case.check(&format!("renewal-{index}"), Passed).await;
        assert!(live_fact(&neutral(case).await, &renewed));
        assert_eq!(facts(case).await["goal_closable"], true);
    }
    source.try_finalize("after-renewals").await.unwrap();
}

async fn finish_given(case: &Fixture, header: &Value, key: &str) -> PgResult<Value> {
    let args = json!({"expected_session_version":"1","session_id":"session-supervisor","context_complete":true,"evidence_id":case.request.evidence_id});
    case.reads
        .commands()
        .execute(
            TENANT,
            PROJECT,
            SUPERVISOR,
            command(header, key, "delivery.finalize", args),
        )
        .await
}

async fn displayed(case: &Fixture, run_id: &str) -> Vec<&'static str> {
    let mut shown = vec![];
    for operation in [
        "work.prepare",
        "work.observe",
        "work.snapshot",
        "work.inbox",
    ] {
        let report = view(case, operation).await;
        if report
            .as_ref()
            .is_ok_and(|value| mentions_run(value, run_id))
        {
            shown.push(operation);
        }
    }
    shown
}

#[tokio::test]
async fn mismatched_positive_check_is_not_advertised_or_used_for_preparation() {
    let source = SourceFixture::new(false).await;
    let case = &source.f;
    case.check("baseline-failure", Failed).await;
    let id = case.check("visible-run", Passed).await;
    let intact = envelope(case, &id).await;
    let live = displayed(case, "visible-run").await;
    eprintln!("unmodified positive check shown by {live:?}");
    assert!(live.contains(&"work.snapshot") && live.contains(&"work.observe"));
    for (index, (field, value)) in [
        ("/record/data/check", json!("different")),
        ("/record/data/provenance/source", json!("operator_recorded")),
        ("/record/kind", json!("unspecified")),
    ]
    .into_iter()
    .enumerate()
    {
        let mut altered = intact.clone();
        *altered.pointer_mut(field).unwrap() = value;
        replace_envelope(case, &id, &altered).await;
        let display = displayed(case, "visible-run").await;
        let projection = facts(case).await;
        let result = readiness(case, &format!("changed-check-{index}")).await;
        eprintln!(
            "{field}: visible={display:?} verified={} prepare={}",
            projection["verified"]["status"],
            outcome(&result)
        );
        assert!(display.is_empty() && !live_fact(&neutral(case).await, &id));
        assert_ne!(projection["verified"]["status"], "satisfied");
        assert!(result.is_err());
    }
    case.check("matching-again", Passed).await;
    readiness(case, "fresh-admission").await.unwrap();
}

#[tokio::test]
async fn fact_slot_and_head_must_agree_before_integration_preparation() {
    let source = SourceFixture::new(false).await;
    let case = &source.f;
    let id = case.check("single-positive", Passed).await;
    assert!(live_fact(&neutral(case).await, &id));
    let other = request_hash(&json!(["verification", "supplement"])).unwrap();
    assert_eq!(
        case.admin
            .execute(
                "UPDATE awr_team.delivery_facts SET slot=$2 WHERE id=$1 AND slot<>$2",
                &[&id, &other]
            )
            .await
            .unwrap(),
        1
    );
    let state = facts(case).await;
    let current = live_fact(&neutral(case).await, &id);
    let displayed = displayed(case, "single-positive").await;
    let prepared = readiness(case, "fact-slot").await;
    eprintln!(
        "fact.slot changed, head.slot unchanged: verified={} neutral_current={current} visible={displayed:?} prepare={} guards={}",
        state["verified"]["status"],
        outcome(&prepared),
        case.guards().await
    );
    if let Ok(data) = &prepared {
        let intent = text(&data["data"]["integration_id"]);
        let lease = case
            .store
            .lease_integration(
                TENANT,
                PROJECT,
                WORKER,
                case.lease_request("slot-lease", &intent),
            )
            .await;
        eprintln!("different slot: lease={}", outcome(&lease));
        if let Ok(grant) = lease {
            let request =
                case.dispatch_request("slot-dispatch", &intent, &text(&grant["data"]["lease_id"]));
            let dispatch = case
                .store
                .dispatch_integration(TENANT, PROJECT, WORKER, request)
                .await;
            eprintln!(
                "different slot: dispatch={} permit={} (no repository action)",
                outcome(&dispatch),
                dispatch.as_ref().is_ok_and(|item| item.permit.is_some())
            );
        }
    }
    assert!(!current && displayed.is_empty());
    assert!(
        prepared.is_err() && case.guards().await == 0,
        "the only observed check has a different stored slot"
    );
}

async fn contract(case: &Fixture) -> WorkContract {
    let body: Value = case.admin.query_one("SELECT contract_json FROM awr_team.work_contracts WHERE work_id='a' AND snapshot_id=$1", &[&case.set.source_snapshot_id]).await.unwrap().get(0);
    serde_json::from_value(body).unwrap()
}

async fn write_contract(case: &Fixture, body: &WorkContract, hash: &str) {
    assert_eq!(case.admin.execute("UPDATE awr_team.work_contracts SET contract_json=$1,contract_hash=$2 WHERE work_id='a' AND snapshot_id=$3", &[&json!(body),&hash,&case.set.source_snapshot_id]).await.unwrap(),1);
}

#[tokio::test]
async fn contract_mismatch_cannot_leave_live_candidate_or_integration_displays() {
    let source = confirmed().await;
    let case = &source.f;
    let intent = case.integrate().await;
    let header = prepare(&case.reads, SUPERVISOR, "a").await;
    assert_eq!(
        view(case, "delivery.submission.describe").await.unwrap()["stored_selection"]["current"],
        true
    );
    let mut changed = contract(case).await;
    changed
        .acceptance
        .push("Reconcile counts by region".to_owned());
    assert_ne!(changed.hash().unwrap(), case.set.contract_hash);
    write_contract(case, &changed, &case.set.contract_hash).await;
    let projection = facts(case).await;
    let snapshot = neutral(case).await;
    let description = view(case, "delivery.submission.describe").await;
    let detail = case
        .store
        .inspect_integration(TENANT, PROJECT, SUPERVISOR, "a", &intent)
        .await;
    let admission = readiness(case, "different-contract").await;
    let finish = finish_given(case, &header, "different-final").await;
    eprintln!(
        "body changed: merged={} approved={} selected_current={} candidate_current={} submission_description={:?} current_binding={:?} prepare={} finalize={}",
        projection["merged"]["status"],
        projection["approved"]["status"],
        snapshot["selected_current"],
        snapshot["submission"]["candidate_current"],
        description
            .as_ref()
            .map(|value| &value["stored_selection"]["current"]),
        detail.as_ref().map(|value| &value["current_binding"]),
        outcome(&admission),
        outcome(&finish)
    );
    let mut conflicting = Vec::new();
    for operation in [
        "work.prepare",
        "work.observe",
        "work.snapshot",
        "work.inbox",
    ] {
        let response = view(case, operation).await;
        let shown = response
            .as_ref()
            .is_ok_and(|value| mentions_run(value, "r17-initial"));
        eprintln!(
            "{operation} result={} shows_run={shown} candidate_current={:?}",
            outcome(&response),
            response.as_ref().ok().and_then(candidate_current)
        );
        if shown {
            conflicting.push(operation);
        }
    }
    assert_eq!(snapshot["selected_current"], false);
    assert_ne!(snapshot["submission"]["candidate_current"], true);
    assert_eq!(description.unwrap()["stored_selection"]["current"], false);
    assert_eq!(projection["goal_closable"], false);
    assert_ne!(projection["approved"]["status"], "satisfied");
    assert!(admission.is_err() && finish.is_err());
    assert_eq!(count(&case.admin, "completion_receipts").await, 0);
    assert!(
        conflicting.is_empty() && !detail.is_ok_and(|value| value["current_binding"] == true),
        "conflicting live views: {conflicting:?}"
    );
}

fn candidate_current(value: &Value) -> Option<bool> {
    match value {
        Value::Object(fields) => value["candidate"]["current"]
            .as_bool()
            .or_else(|| fields.values().find_map(candidate_current)),
        Value::Array(items) => items.iter().find_map(candidate_current),
        _ => None,
    }
}

fn release(key: &str) -> RecordReleaseRequest {
    RecordReleaseRequest {
        project_id: PROJECT.into(),
        tenant_id: TENANT.into(),
        work_id: "a".into(),
        recorded_by_actor_id: "agent".into(),
        target_environment: "review".into(),
        recipient: None,
        release_version: key.into(),
        completion_receipt_id: None,
        artifact_digest: "9".repeat(64),
        delivery_receipt_ref: format!("fixture://distribution/{key}"),
        trust_level: ReleaseTrustLevel::OperatorRecorded,
        post_release_check_status: PostReleaseCheckStatus::Passed,
        reason: Some("The distribution record was checked.".into()),
        automatically_verified: false,
    }
}

#[tokio::test]
async fn manual_policy_requires_both_body_hash_and_work_identity_for_release_and_rollback() {
    let case = setup_content_integration().await;
    let api = DeliveryReleaseStore::from_config(case.config.clone());
    let mut policy = contract(&case).await;
    policy.manual_attestation_policy = Some(ManualAttestationPolicy {
        allow_operator_recorded_integration: true,
        allow_operator_recorded_release: true,
        ..Default::default()
    });
    let good = policy.hash().unwrap();
    write_contract(&case, &policy, &good).await;
    let first = api.record_release(&release("r17-base")).await.unwrap();
    let restore = RecordRollbackRequest {
        project_id: PROJECT.into(),
        tenant_id: TENANT.into(),
        work_id: "a".into(),
        recorded_by_actor_id: "agent".into(),
        restored_release_version: "earlier".into(),
        rollback_of_release_id: first.release_id,
        restored_artifact_digest: "3".repeat(64),
        delivery_receipt_ref: "fixture://distribution/revert".into(),
        trust_level: ReleaseTrustLevel::OperatorRecorded,
        post_release_check_status: PostReleaseCheckStatus::Passed,
        reason: "Restore the previous report".into(),
        automatically_verified: false,
    };
    for mode in ["body", "work"] {
        let mut different = policy.clone();
        let hash = if mode == "body" {
            different.hard_rules.push("Require a second count".into());
            good.clone()
        } else {
            different.work_id = awr_team::WorkId::new("c").unwrap();
            different.hash().unwrap()
        };
        write_contract(&case, &different, &hash).await;
        let publish = api.record_release(&release(mode)).await;
        let rollback = api.record_rollback(&restore).await;
        eprintln!(
            "{mode} mismatch: manual release={} rollback={}",
            outcome(&publish),
            outcome(&rollback)
        );
        assert!(
            matches!(publish, Err(PgError::SourceDivergence))
                && matches!(rollback, Err(PgError::SourceDivergence))
        );
        assert_eq!(count(&case.admin, "delivery_releases").await, 1);
    }
    write_contract(&case, &policy, &good).await;
    api.record_rollback(&restore).await.unwrap();
}

async fn review_data(
    db: &Client,
    reads: &WorkstreamReadStore,
    api: &ReviewStore,
    ordinary: bool,
) -> String {
    fixture::enable_writes(db).await;
    let active = prepare(reads, A, "a").await;
    let mut rules: WorkContract =
        serde_json::from_value(active["data"]["published_contract"].clone()).unwrap();
    rules.verification_requirements = vec!["report".into()];
    rules.completion_policy = if ordinary {
        "ordinary_confirm"
    } else {
        "independent_review"
    }
    .into();
    rules.required_completion_stages = if ordinary {
        vec![CompletionStage::Verified]
    } else {
        vec![
            CompletionStage::Implemented,
            CompletionStage::Verified,
            CompletionStage::Approved,
        ]
    };
    let digest = rules.hash().unwrap();
    assert_eq!(db.execute("UPDATE awr_team.work_contracts SET contract_json=$1,contract_hash=$2 WHERE work_id='a'", &[&json!(rules), &digest]).await.unwrap(),1);
    db.batch_execute("UPDATE awr_team.workstream_modes SET enabled=false WHERE tenant_id='reader-tenant';
        UPDATE awr_team.project_memberships SET independent_review=true,role='developer',membership_version=membership_version+1 WHERE actor_id='reviewer';
        INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status) VALUES('reader-tenant','reporter','system','Report processor','active');
        INSERT INTO awr_team.project_memberships(tenant_id,project_id,actor_id,role) VALUES('reader-tenant','reader-project','reporter','admin');
        UPDATE awr_team.workstream_grants SET can_manage=true WHERE client_id='cli-a'").await.unwrap();
    let report = b"Regional totals match the submitted inventory";
    let output = format!("{:x}", Sha256::digest(report));
    if !ordinary {
        db.execute("INSERT INTO awr_team.executions(id,executor_actor_id,tenant_id,project_id,scope_id,work_id,state,coordinator_epoch,contract_hash,input_digest,result_digest,fence) VALUES('totals','reporter',$1,$2,'main','a','succeeded','epoch-a',$3,$4,$5,1)", &[&TENANT,&PROJECT,&digest,&INPUT,&output]).await.unwrap();
    }
    let payload = json!({"check":"report","passed":true,"output_digest":output,"note":"Compared the totals for each region."});
    api.record_evidence(
        TENANT,
        PROJECT,
        "reporter",
        "a",
        &digest,
        None,
        &payload,
        Some(report),
        Some(INPUT),
        false,
        (!ordinary).then_some("totals"),
    )
    .await
    .unwrap()
    .id
}

async fn bind_author(db: &Client, people: &[&str]) {
    db.execute(
        "DELETE FROM awr_team.person_agent_bindings WHERE agent_id='agent'",
        &[],
    )
    .await
    .unwrap();
    for person in people {
        db.execute("INSERT INTO awr_team.persons(tenant_id,project_id,id,display_name,status) VALUES($1,$2,$3,$3,'active') ON CONFLICT DO NOTHING",&[&TENANT,&PROJECT,person]).await.unwrap();
        db.execute("INSERT INTO awr_team.person_agent_bindings(tenant_id,project_id,id,person_id,agent_id,status) VALUES($1,$2,$3,$4,'agent','active')",&[&TENANT,&PROJECT,&format!("link-{person}"),person]).await.unwrap();
    }
}

#[tokio::test]
async fn original_and_current_author_are_excluded_and_ambiguous_reassignment_is_not_independent() {
    for original in ["reviewer", "planner"] {
        let (_guard, db, name, reads) = setup().await;
        let config = common::with_app_role(&common::test_config(), &name);
        let api = ReviewStore::from_config(config.clone());
        let projection = DeliveryReleaseStore::from_config(config);
        let evidence = review_data(&db, &reads, &api, false).await;
        bind_author(&db, &[original]).await;
        let round = api
            .open_review(TENANT, PROJECT, "agent", "a", &evidence)
            .await
            .unwrap()
            .id;
        let pin: String = db
            .query_one(
                "SELECT author_person_id FROM awr_team.review_rounds WHERE id=$1",
                &[&round],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(pin, original);
        for people in [
            vec!["reviewer"],
            vec!["planner", "analyst"],
            vec!["analyst"],
        ] {
            bind_author(&db, &people).await;
            let decision = api
                .decide_review(
                    TENANT,
                    PROJECT,
                    "reviewer",
                    &round,
                    "approve",
                    "Matched regional inventory against the report.",
                )
                .await;
            eprintln!(
                "pinned={pin} live={people:?} decision={}",
                outcome(&decision)
            );
            let independent = original != "reviewer" && people == ["analyst"];
            assert_eq!(decision.is_ok(), independent);
            assert_eq!(count(&db, "review_decisions").await, i64::from(independent));
        }
        if original == "planner" {
            for people in [
                vec!["reviewer"],
                vec!["planner", "analyst"],
                vec!["analyst"],
            ] {
                bind_author(&db, &people).await;
                let projected = json!(
                    projection
                        .five_fact_projection(TENANT, PROJECT, "a")
                        .await
                        .unwrap()
                );
                let result = api
                    .complete(
                        TENANT,
                        PROJECT,
                        "agent",
                        "cli-a",
                        &format!("close-{}", people[0]),
                        "a",
                        "main",
                        &evidence,
                        None,
                        true,
                    )
                    .await;
                eprintln!(
                    "after vote, live={people:?} approved={} complete={}",
                    projected["approved"]["status"],
                    outcome(&result)
                );
                assert_eq!(
                    projected["approved"]["status"] == "satisfied",
                    people == ["analyst"]
                );
                assert_eq!(result.is_ok(), people == ["analyst"]);
            }
        }
    }
}

async fn replace_event_epoch(db: &Client, id: &str, value: &Value) {
    assert_eq!(db.execute("UPDATE awr_team.events SET payload_json=jsonb_set(payload_json,'{coordinator_epoch}',$2) WHERE payload_json->>'evidence_id'=$1 AND event_type='evidence.recorded'", &[&id,value]).await.unwrap(),1);
}

#[tokio::test]
async fn non_string_epoch_cannot_replace_a_prior_string_even_if_postgres_text_matches() {
    for workstream in [false, true] {
        let (_guard, db, name, reads) = setup().await;
        let config = common::with_app_role(&common::test_config(), &name);
        let api = ReviewStore::from_config(config.clone());
        let projection = DeliveryReleaseStore::from_config(config);
        let evidence = review_data(&db, &reads, &api, true).await;
        if workstream {
            change(
                &db,
                "UPDATE awr_team.workstream_modes SET enabled=true WHERE tenant_id='reader-tenant'",
            )
            .await;
        }
        replace_event_epoch(&db, &evidence, &json!("preceding-epoch")).await;
        change(&db,"INSERT INTO awr_team.events(tenant_id,project_id,id,project_revision,event_index,event_type,actor_id,work_id,payload_json) SELECT tenant_id,project_id,'next-event',project_revision,event_index+51,event_type,actor_id,work_id,payload_json FROM awr_team.events WHERE event_type='evidence.recorded'").await;
        for (index, value) in [
            json!(500),
            json!(false),
            json!([1]),
            json!({"number":1}),
            Value::Null,
            json!(""),
            json!("epoch-a"),
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(db.execute("UPDATE awr_team.events SET payload_json=jsonb_set(payload_json,'{coordinator_epoch}',$1) WHERE id='next-event'",&[&value]).await.unwrap(),1);
            change(&db,"UPDATE awr_team.projects SET coordinator_epoch=COALESCE((SELECT NULLIF(payload_json->>'coordinator_epoch','') FROM awr_team.events WHERE id='next-event'),'epoch-a') WHERE tenant_id='reader-tenant'").await;
            let status = json!(
                projection
                    .five_fact_projection(TENANT, PROJECT, "a")
                    .await
                    .unwrap()
            );
            let key = format!("complete-{index}");
            let result = if workstream {
                let header = prepare(&reads, A, "a").await;
                let args = json!({"evidence_id":evidence,"session_id":"session-a","expected_session_version":"1","context_complete":true});
                reads
                    .commands()
                    .execute(
                        TENANT,
                        PROJECT,
                        A,
                        command(&header, &key, "work.complete", args),
                    )
                    .await
                    .map(drop)
            } else {
                api.complete(
                    TENANT, PROJECT, "agent", "cli-a", &key, "a", "main", &evidence, None, true,
                )
                .await
                .map(drop)
            };
            let valid = value == "epoch-a";
            eprintln!(
                "workstream={workstream} event={value} verified={} complete={}",
                status["verified"]["status"],
                outcome(&result)
            );
            assert_eq!(status["goal_closable"], valid);
            assert_eq!(result.is_ok(), valid);
            assert_eq!(count(&db, "completion_receipts").await, i64::from(valid));
        }
    }
}

#[tokio::test]
async fn selected_attachment_checks_its_event_and_cannot_displace_an_execution_review() {
    for simulated in [true, false] {
        let source = SourceFixture::new(simulated).await;
        let case = &source.f;
        let api = ReviewStore::from_config(case.config.clone());
        let args = json!({"session_id":"session-a","expected_session_version":"1","artifact_text":CONTENT,"input_digest":INPUT,"dirty_tree":false,
            "payload":{"output_digest":case.selection.candidate.manifest.entries[0].sha256,"note":"Include the supplemental calculation.","delivery_candidate_digest":case.request.candidate_digest}});
        let header = prepare(&case.reads, A, "a").await;
        let submission = case
            .reads
            .commands()
            .execute(
                TENANT,
                PROJECT,
                A,
                command(&header, "supplement", "evidence.submit", args),
            )
            .await;
        if simulated {
            eprintln!(
                "simulated attachment without execution={}",
                outcome(&submission)
            );
            assert!(matches!(submission, Err(PgError::Protocol(_))));
            assert_eq!(count(&case.admin, "review_rounds").await, 1);
            continue;
        }
        let id = text(&submission.unwrap()["receipt"]["data"]["evidence_id"]);
        assert_eq!(neutral(case).await["submission"]["candidate_current"], true);
        for epoch in [
            Value::Null,
            json!(""),
            json!(97),
            json!(false),
            json!(["epoch-a"]),
            json!({"value":"epoch-a"}),
            json!(case.set.coordinator_epoch),
        ] {
            replace_event_epoch(&case.admin, &id, &epoch).await;
            let response = neutral(case).await;
            eprintln!(
                "simulated={simulated} event={epoch} current={} reason={}",
                response["submission"]["candidate_current"], response["submission"]["reason"]
            );
            assert_eq!(
                response["submission"]["candidate_current"] == true,
                epoch == case.set.coordinator_epoch
            );
        }
        change(
            &case.admin,
            "UPDATE awr_team.workstream_modes SET enabled=false WHERE tenant_id='reader-tenant'",
        )
        .await;
        let existing = api
            .open_review(TENANT, PROJECT, "agent", "a", &case.request.evidence_id)
            .await
            .unwrap()
            .id;
        let before = count(&case.admin, "review_rounds").await;
        let attempt = api.open_review(TENANT, PROJECT, "agent", "a", &id).await;
        let state: String = case
            .admin
            .query_one(
                "SELECT state FROM awr_team.review_rounds WHERE id=$1",
                &[&existing],
            )
            .await
            .unwrap()
            .get(0);
        eprintln!(
            "simulated={simulated} event-only admission={} existing_round={state}",
            outcome(&attempt)
        );
        assert!(matches!(attempt, Err(PgError::EvidenceInvalid)));
        assert_eq!(state, "open");
        assert_eq!(count(&case.admin, "review_rounds").await, before);
    }
}

async fn operator_case() -> SourceFixture {
    let source = confirmed().await;
    let db = &source.f.admin;
    change(
        db,
        "UPDATE awr_team.actors SET kind='human' WHERE id='supervisor'",
    )
    .await;
    change(db,"UPDATE awr_team.project_memberships SET role='admin',business_roles=NULL WHERE actor_id='supervisor'").await;
    assert!(db.execute("UPDATE awr_team.workstream_grants SET can_manage=true,can_reconcile_execution=true WHERE client_id='cli-supervisor'",&[]).await.unwrap()>0);
    source
}

async fn last_execution(case: &Fixture) -> Value {
    let mut request = query("execution.inspect");
    request.work_id = Some("a".into());
    request.execution_id = Some(
        case.admin
            .query_one("SELECT id FROM awr_team.executions WHERE work_id='a'", &[])
            .await
            .unwrap()
            .get(0),
    );
    case.reads
        .query(TENANT, PROJECT, SUPERVISOR, request)
        .await
        .unwrap()["data"]
        .clone()
}

async fn reconcile(case: &Fixture, label: &str, state: &str, stopped: bool) -> String {
    let snapshot = last_execution(case).await;
    let current = prepare(&case.reads, SUPERVISOR, "a").await;
    let prior: Value = case.admin.query_one("SELECT jsonb_build_object('input_digest',input_digest,'output_digest',result_digest,'observed_paths',observed_paths_json,'environment_digest',environment_digest) FROM awr_team.executions WHERE work_id='a'",&[]).await.unwrap().get(0);
    let mut report = prior;
    report["note"] =
        json!("Reviewed the output against the inventory and the recorded work paths.");
    report["executor_stopped"] = json!(stopped);
    report["outcome"] = json!(state);
    let settled = stopped && state == "succeeded";
    let request = json!({"session_id":"session-supervisor","expected_session_version":"1","expected_execution_version":snapshot["execution_version"],
        "expected_work_version":current["data"]["runtime"]["work_version"],"execution_id":snapshot["execution_id"],"reviewed_receipt_id":snapshot["latest_receipt"]["receipt_id"],
        "facts":report,"clear_recovery_block":settled});
    let result = run(
        &case.reads,
        SUPERVISOR,
        label,
        "execution.reconcile",
        request,
    )
    .await;
    assert_eq!(result["effects_settled"], settled);
    text(&result["receipt_id"])
}

async fn receipt(db: &Client, key: &str) -> Value {
    let row = db
        .query_one(
            "SELECT payload_json,digest FROM awr_team.execution_receipts WHERE id=$1",
            &[&key],
        )
        .await
        .unwrap();
    let data: Value = row.get(0);
    assert_eq!(request_hash(&data).unwrap(), row.get::<_, String>(1));
    data
}

async fn put_receipt(db: &Client, key: &str, data: &Value) {
    let digest = request_hash(data).unwrap();
    assert_eq!(
        db.execute(
            "UPDATE awr_team.execution_receipts SET digest=$2,payload_json=$3 WHERE id=$1",
            &[&key, &digest, data]
        )
        .await
        .unwrap(),
        1
    );
}

async fn receipt_decision(case: &Fixture, label: &str, key: &str, altered: &Value) -> bool {
    let original = receipt(&case.admin, key).await;
    assert_ne!(original, *altered);
    let header = prepare(&case.reads, SUPERVISOR, "a").await;
    put_receipt(&case.admin, key, altered).await;
    let state = facts(case).await;
    let result = finish_given(case, &header, label).await;
    let completions = count(&case.admin, "completion_receipts").await;
    put_receipt(&case.admin, key, &original).await;
    eprintln!(
        "{label}: digest recomputed, approved={} closable={} finalize={} completions={completions}",
        state["approved"]["status"],
        state["goal_closable"],
        outcome(&result)
    );
    result.is_err()
        && state["approved"]["status"] != "satisfied"
        && state["goal_closable"] == false
        && completions == 0
}

#[tokio::test]
async fn recovery_chain_rechecks_every_version_epoch_and_intermediate_stop_condition() {
    let source = operator_case().await;
    let case = &source.f;
    let root = text(&last_execution(case).await["latest_receipt"]["receipt_id"]);
    let pending = reconcile(case, "in-progress", "succeeded", false).await;
    assert!(finalize(case, "while-active").await.is_err());
    let uncertain = reconcile(case, "needs-inspection", "unknown", true).await;
    assert!(finalize(case, "while-uncertain").await.is_err());
    let settled = reconcile(case, "settled", "succeeded", true).await;
    assert_eq!(case.admin.execute("UPDATE awr_team.execution_receipts SET created_at=clock_timestamp()-(payload_json->>'execution_version')::integer*interval '1 hour'",&[]).await.unwrap(),4);
    assert_eq!(
        last_execution(case).await["latest_receipt"]["receipt_id"],
        settled
    );
    assert_eq!(facts(case).await["goal_closable"], true);
    for (position, key) in [&root, &pending, &uncertain, &settled]
        .into_iter()
        .enumerate()
    {
        let initial = receipt(&case.admin, key).await;
        let version = text(&initial["execution_version"]);
        for (index, bad) in [
            json!("0"),
            json!(format!("0{version}")),
            json!(format!("+{version}")),
            json!(version.parse::<i64>().unwrap()),
            json!("-1"),
            json!("1000000000000000000"),
            json!(format!("{version} ")),
        ]
        .into_iter()
        .enumerate()
        {
            let mut record = initial.clone();
            record["execution_version"] = bad;
            assert!(
                receipt_decision(case, &format!("version-{position}-{index}"), key, &record).await
            );
        }
        let epoch_field = if position == 0 {
            "coordinator_epoch"
        } else {
            "execution_coordinator_epoch"
        };
        for (index, bad) in [
            None,
            Some(json!("")),
            Some(json!("different")),
            Some(json!(false)),
        ]
        .into_iter()
        .enumerate()
        {
            let mut record = initial.clone();
            record.as_object_mut().unwrap().remove(epoch_field);
            if let Some(epoch) = bad {
                record[epoch_field] = epoch;
            }
            assert!(
                receipt_decision(case, &format!("epoch-{position}-{index}"), key, &record).await
            );
        }
    }
    for (index, invalid) in [
        None,
        Some(json!(true)),
        Some(Value::Null),
        Some(json!("false")),
    ]
    .into_iter()
    .enumerate()
    {
        let mut record = receipt(&case.admin, &pending).await;
        record.as_object_mut().unwrap().remove("executor_stopped");
        if let Some(value) = invalid {
            record["executor_stopped"] = value;
        }
        assert!(receipt_decision(case, &format!("stop-{index}"), &pending, &record).await);
    }
    source.try_finalize("intact-after-recovery").await.unwrap();
}

#[tokio::test]
async fn retained_workspace_declaration_still_requires_consistent_settlement() {
    let source = operator_case().await;
    let case = &source.f;
    let caller = text(&last_execution(case).await["latest_receipt"]["receipt_id"]);
    reconcile(case, "keep-working", "succeeded", false).await;
    reconcile(case, "now-stopped", "succeeded", true).await;
    let settled: bool = case
        .admin
        .query_one(
            "SELECT workspace_effects_settled FROM awr_team.executions WHERE work_id='a'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert!(!settled);
    let data = receipt(&case.admin, &caller).await;
    assert_eq!(data["workspace_settlement"]["executor_stopped"], true);
    assert_eq!(facts(case).await["goal_closable"], true);
    let declarations = [
        "resource_proof",
        "settlement_policy",
        "settlement_scope",
        "workspace_settlement",
    ];
    for kept in declarations {
        let mut partial = data.clone();
        for field in declarations {
            if field != kept {
                partial.as_object_mut().unwrap().remove(field);
            }
        }
        partial["effects_settled"] = json!(false);
        if kept == "workspace_settlement" {
            partial[kept]["executor_stopped"] = json!(false);
            partial[kept]["workspace_id"] = json!("different-workspace");
        }
        assert!(partial.get(kept).is_some());
        assert!(
            receipt_decision(case, &format!("retained-{kept}"), &caller, &partial).await,
            "the retained {kept} must be validated"
        );
    }
    source.try_finalize("valid-declaration").await.unwrap();
}

async fn successor(
    source: &SourceFixture,
) -> (SourceStore, String, awr_team::SourceActivationPlan) {
    let case = &source.f;
    let release = json!({"claim_id":case.selection.claim_id,"expected_fence":case.selection.fence,"expected_lease_version":case.selection.lease_version,"session_id":"session-a","expected_session_version":"1"});
    run(
        &case.reads,
        A,
        "release-before-update",
        "claim.release",
        release,
    )
    .await;
    let fixture_path = source.root.0.join("ledger.yaml");
    let old = std::fs::read_to_string(&fixture_path).unwrap();
    let next = old.replace("paths: [src/api]", "paths: [src/api, docs/reports]");
    assert_ne!(old, next);
    std::fs::write(fixture_path, next).unwrap();
    let package = awr_source::prepare_publish_from_server_directory(
        &source.root.0,
        "ledger.yaml",
        PROJECT,
        &Default::default(),
    )
    .unwrap();
    let files = package
        .files
        .into_iter()
        .map(|file| SourceFile {
            path: file.path,
            bytes: file.bytes,
        })
        .collect();
    let store = SourceStore::from_config(case.config.clone());
    let request = IngestRequest {
        tenant_id: TENANT.into(),
        project_id: PROJECT.into(),
        actor_id: "supervisor".into(),
        parser_version: package.parser_version,
        files,
    };
    let (candidate, _) = store.ingest_publish_candidate(request).await.unwrap();
    store
        .approve(
            TENANT,
            PROJECT,
            &candidate.proposal_id,
            "integrator",
            &candidate.manifest_digest,
        )
        .await
        .unwrap();
    let plan = awr_team::SourceActivationPlan {
        approved_candidate_digest: candidate.manifest_digest.clone(),
        candidate_digest: candidate.manifest_digest,
        parser_version: candidate.parser_version,
        expected_authority_epoch: candidate.base_epoch,
    };
    (store, candidate.proposal_id, plan)
}

async fn current_source(db: &Client) -> String {
    db.query_one(
        "SELECT active_snapshot_id FROM awr_team.projects WHERE tenant_id=$1 AND id=$2",
        &[&TENANT, &PROJECT],
    )
    .await
    .unwrap()
    .get(0)
}

#[tokio::test]
async fn activation_requires_current_terminal_epoch_version_and_decodable_receipt() {
    let source = operator_case().await;
    let case = &source.f;
    let key = reconcile(case, "operator-confirmed", "succeeded", true).await;
    let good = receipt(&case.admin, &key).await;
    let version = text(&good["execution_version"]);
    let (store, proposal, plan) = successor(&source).await;
    for (field, bad) in [
        ("execution_version", json!(format!("0{version}"))),
        ("execution_version", json!("0")),
        ("execution_version", json!(version.parse::<i64>().unwrap())),
        ("execution_coordinator_epoch", json!("prior")),
        ("execution_coordinator_epoch", Value::Null),
        ("executor_stopped", json!(false)),
        ("note", Value::Null),
    ] {
        let mut changed = good.clone();
        changed[field] = bad.clone();
        put_receipt(&case.admin, &key, &changed).await;
        if field == "note" {
            change(&case.admin,"UPDATE awr_team.execution_receipts SET payload_json=jsonb_set(payload_json,'{note}','1e410') WHERE receipt_kind='reconcile'").await;
        }
        let result = store
            .activate_workstreams(TENANT, PROJECT, "supervisor", &proposal, &plan)
            .await;
        let label = if field == "note" {
            "1e410".to_string()
        } else {
            bad.to_string()
        };
        eprintln!("activation {field}={label}: {}", outcome(&result));
        assert!(matches!(result, Err(PgError::RecoveryBlocked)));
        assert_eq!(
            current_source(&case.admin).await,
            case.set.source_snapshot_id
        );
    }
    put_receipt(&case.admin, &key, &good).await;
    store
        .activate_workstreams(TENANT, PROJECT, "supervisor", &proposal, &plan)
        .await
        .unwrap();
    assert_ne!(
        current_source(&case.admin).await,
        case.set.source_snapshot_id
    );
}

#[tokio::test]
async fn caller_version_width_matches_sql_ordering_in_activation_and_completion() {
    let mut accepted = Vec::new();
    for (number, expected) in [
        (0_i64, false),
        (999_999_999_999_999_999, true),
        (1_000_000_000_000_000_000, false),
    ] {
        for activate in [false, true] {
            let source = operator_case().await;
            let case = &source.f;
            let key = text(&last_execution(case).await["latest_receipt"]["receipt_id"]);
            let mut stored = receipt(&case.admin, &key).await;
            stored["execution_version"] = json!(number.to_string());
            put_receipt(&case.admin, &key, &stored).await;
            assert_eq!(
                case.admin
                    .execute(
                        "UPDATE awr_team.executions SET execution_version=$1 WHERE work_id='a'",
                        &[&(number + 1)]
                    )
                    .await
                    .unwrap(),
                1
            );
            let state = facts(case).await;
            let fits: bool = case.admin.query_one("SELECT payload_json->>'execution_version' ~ '^[1-9][0-9]{0,17}$' FROM awr_team.execution_receipts WHERE id=$1",&[&key]).await.unwrap().get(0);
            assert_eq!(fits, expected);
            if activate {
                let (store, proposal, plan) = successor(&source).await;
                let result = store
                    .activate_workstreams(TENANT, PROJECT, "supervisor", &proposal, &plan)
                    .await;
                eprintln!(
                    "caller version {number}: ordering_valid={fits} activation={} source_changed={}",
                    outcome(&result),
                    current_source(&case.admin).await != case.set.source_snapshot_id
                );
                if expected {
                    result.unwrap();
                } else if result.is_ok() {
                    accepted.push((number, "activation"));
                }
            } else {
                let result = source.try_finalize("wide-version").await;
                eprintln!(
                    "caller version {number}: ordering_valid={fits} approved={} finalize={} completions={}",
                    state["approved"]["status"],
                    outcome(&result),
                    count(&case.admin, "completion_receipts").await
                );
                if expected {
                    result.unwrap();
                } else if result.is_ok() {
                    accepted.push((number, "completion"));
                }
            }
        }
    }
    assert!(
        accepted.is_empty(),
        "outside the ordering domain: {accepted:?}"
    );
}

#[tokio::test]
async fn operator_observation_needs_a_matching_active_policy_and_work_identity() {
    let case = setup_content_integration().await;
    let DeliveryRecord::IntegrationObservation(mut event) =
        case.observation("operator-notice", IntegrationOutcome::Applied)
    else {
        unreachable!()
    };
    event.request_id = None;
    let key = case
        .ingest_record(
            "target-check",
            DeliveryRecord::IntegrationObservation(event),
        )
        .await;
    let adapter = envelope(&case, &key).await;
    assert_eq!(facts(&case).await["merged"]["status"], "satisfied");
    let mut operator = adapter.clone();
    operator["record"]["data"]["provenance"]["source"] = json!("operator_recorded");
    serde_json::from_value::<DeliveryEnvelope>(operator.clone())
        .unwrap()
        .validate()
        .unwrap();
    replace_envelope(&case, &key, &operator).await;
    assert!(!live_fact(&neutral(&case).await, &key));
    change(
        &case.admin,
        "UPDATE awr_team.delivery_connectors SET fact_source='operator_recorded' WHERE id='git'",
    )
    .await;
    let initial = contract(&case).await;
    assert_eq!(initial.hash().unwrap(), case.set.contract_hash);
    assert_ne!(facts(&case).await["merged"]["status"], "satisfied");
    let mut edited = initial.clone();
    edited.manual_attestation_policy = Some(ManualAttestationPolicy {
        allow_operator_recorded_integration: true,
        ..Default::default()
    });
    for mismatch in ["unpublished-policy", "other-work"] {
        let hash = if mismatch == "unpublished-policy" {
            case.set.contract_hash.clone()
        } else {
            edited.work_id = awr_team::WorkId::new("c").unwrap();
            edited.hash().unwrap()
        };
        write_contract(&case, &edited, &hash).await;
        let projected = facts(&case).await;
        let available = readiness(&case, mismatch).await;
        let observed = neutral(&case).await;
        eprintln!(
            "operator integration {mismatch}: selected={} merged={} prepare={}",
            observed["selected_current"],
            projected["merged"]["status"],
            outcome(&available)
        );
        assert_ne!(projected["merged"]["status"], "satisfied");
        assert_eq!(observed["selected_current"], false);
        assert!(available.is_err());
    }
    write_contract(&case, &initial, &case.set.contract_hash).await;
    change(
        &case.admin,
        "UPDATE awr_team.delivery_connectors SET fact_source='adapter_observation' WHERE id='git'",
    )
    .await;
    replace_envelope(&case, &key, &adapter).await;
    assert_eq!(facts(&case).await["merged"]["status"], "satisfied");
}

#[tokio::test]
async fn changed_inspection_before_confirmation_never_receives_current_credit() {
    for (field, value) in [
        ("ownership_version", "ownership_version+1"),
        ("selection_version", "selection_version+1"),
        ("coordinator_epoch", "'prior'"),
        ("source_snapshot_id", "'prior'"),
        ("binding_digest", "repeat('6',64)"),
        ("inbox", "'superseded'"),
    ] {
        let case = setup_content_integration().await;
        let intent = start_dispatch(&case).await;
        let id = case
            .ingest_record(
                "check-at-confirm",
                case.observation(&intent, IntegrationOutcome::Applied),
            )
            .await;
        if field == "binding_digest" {
            change(&case.admin,"INSERT INTO awr_team.delivery_candidates(tenant_id,project_id,binding_digest,work_id,candidate_id,candidate_version,body_json) SELECT tenant_id,project_id,repeat('6',64),work_id,'older',candidate_version,body_json FROM awr_team.delivery_candidates WHERE work_id='a'").await;
        }
        if field == "inbox" {
            change(&case.admin,"UPDATE awr_team.delivery_inbox SET state='superseded' WHERE event_id='check-at-confirm'").await;
        } else {
            change(&case.admin,&format!("UPDATE awr_team.delivery_inspections SET {field}={value} WHERE id=(SELECT inspection_id FROM awr_team.delivery_inbox WHERE event_id='check-at-confirm')")).await;
        }
        let result = confirm_fact(&case, "recheck-inspection", &intent, &id).await;
        let projection = facts(&case).await;
        eprintln!(
            "changed {field}: confirm={:?}, merged={}",
            result.as_ref().map(|value| &value["current"]),
            projection["merged"]["status"]
        );
        assert!(!result.is_ok_and(|response| response["current"] == true));
        assert_ne!(projection["merged"]["status"], "satisfied");
        assert_eq!(count(&case.admin, "completion_receipts").await, 0);
    }
}

#[tokio::test]
async fn unreadable_inbox_receipt_and_stored_result_do_not_duplicate_the_event() {
    let case = setup_content_integration().await;
    let input = ordered_input(
        &case,
        "same-report",
        vec![observed_check(&case, "supplementary", Running)],
    )
    .await;
    let initial = ingest(&case, input.clone()).await.unwrap();
    assert_eq!(ingest(&case, input.clone()).await.unwrap(), initial);
    let mut lookup = query("delivery.neutral.outcome");
    lookup.work_id = Some("a".into());
    lookup.request_id = Some(input.request_id.clone());
    let control = case
        .reads
        .query(TENANT, PROJECT, WORKER, lookup.clone())
        .await
        .unwrap();
    assert_eq!(control["data"]["outcome"], "committed");
    change(&case.admin,"UPDATE awr_team.delivery_sync_requests SET result_json=jsonb_set(result_json,'{data,observation_receipt,generation}','1e410') WHERE request_id='report-same-report'").await;
    let retry = ingest(&case, input.clone()).await;
    let observed = case.reads.query(TENANT, PROJECT, WORKER, lookup).await;
    assert!(
        matches!(retry, Err(PgError::SourceDivergence))
            && matches!(observed, Err(PgError::SourceDivergence))
    );
    let mut duplicate = input.clone();
    duplicate.request_id = "new-report-request".to_owned();
    assert_eq!(ingest(&case, duplicate.clone()).await.unwrap(), initial);
    change(&case.admin,"UPDATE awr_team.delivery_inbox SET receipt_json=jsonb_set(receipt_json,'{generation}','1e410') WHERE event_id='same-report'").await;
    duplicate.request_id = "another-report-request".to_owned();
    let event_retry = ingest(&case, duplicate).await;
    let display = neutral(&case).await;
    assert!(
        display["history"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["invalid_receipt"] == true)
    );
    assert!(matches!(event_retry, Err(PgError::SourceDivergence)));
    let total: i64 = case
        .admin
        .query_one(
            "SELECT count(*) FROM awr_team.delivery_inbox WHERE event_id='same-report'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    eprintln!(
        "unreadable result: retry={} outcome={} event_replay={} history=invalid_receipt rows={total}",
        outcome(&retry),
        outcome(&observed),
        outcome(&event_retry)
    );
    assert_eq!(total, 1);
}

#[tokio::test]
async fn scheduling_and_detail_decode_each_part_of_a_dispatched_request_fallibly() {
    let case = setup_content_integration().await;
    let intent = start_dispatch(&case).await;
    let fact = case
        .ingest_record(
            "incoming",
            case.observation(&intent, IntegrationOutcome::Applied),
        )
        .await;
    schedule(&case).await.unwrap();
    for (index, (field, path)) in [
        ("request_json", "prepare,read_set,authority_version"),
        ("request_json", "request,request_id"),
        ("dispatch_receipt_json", "lease_id"),
        ("eligibility_json", "selection_version"),
    ]
    .into_iter()
    .enumerate()
    {
        let sql = format!("SELECT {field} FROM awr_team.delivery_integration_intents WHERE id=$1");
        let stored: Value = case.admin.query_one(&sql, &[&intent]).await.unwrap().get(0);
        change(&case.admin,&format!("UPDATE awr_team.delivery_integration_intents SET {field}=jsonb_set({field},'{{{path}}}','1e410') WHERE state='dispatched'")).await;
        let detail = case
            .store
            .inspect_integration(TENANT, PROJECT, SUPERVISOR, "a", &intent)
            .await;
        let listing = schedule(&case).await;
        assert!(matches!(detail, Err(PgError::SourceDivergence)));
        if field == "request_json" {
            assert!(matches!(listing, Err(PgError::SourceDivergence)));
        }
        let result = confirm_fact(&case, &format!("read-record-{index}"), &intent, &fact).await;
        eprintln!(
            "{field}.{path}: detail={} schedule={} confirm={:?} guards={}",
            outcome(&detail),
            outcome(&listing),
            result.as_ref().map(|data| &data["current"]),
            case.guards().await
        );
        store_json(
            &case.admin,
            "delivery_integration_intents",
            field,
            &intent,
            &stored,
        )
        .await;
        assert!(!result.is_ok_and(|response| response["current"] == true));
        assert_eq!(case.guards().await, 1);
    }
    assert_eq!(
        confirm_fact(&case, "read-valid", &intent, &fact)
            .await
            .unwrap()["current"],
        true
    );
}

async fn read_status(case: &Fixture, operation: &'static str) -> String {
    let mut request = query(operation);
    if operation != "work.inbox" {
        request.work_id = Some("a".into());
    }
    let reader = WorkstreamReadStore::from_config(case.config.clone());
    let result =
        tokio::spawn(async move { reader.query(TENANT, PROJECT, SUPERVISOR, request).await }).await;
    match result {
        Ok(response) => outcome(&response),
        Err(error) if error.is_panic() => "panic".into(),
        Err(error) => panic!("{error}"),
    }
}

#[tokio::test]
async fn candidate_json_is_fallible_for_compact_and_neutral_readers_and_writers() {
    let source = confirmed().await;
    let case = &source.f;
    let intent = case.integrate().await;
    let pending = ordered_input(
        case,
        "after-review",
        vec![observed_check(case, "after-review", Passed)],
    )
    .await;
    let operations = [
        "work.prepare",
        "work.observe",
        "work.snapshot",
        "work.inbox",
        "delivery.submission.describe",
        "delivery.neutral.inspect",
    ];
    for operation in operations {
        assert_eq!(read_status(case, operation).await, "ok");
    }
    schedule(case).await.unwrap();
    let before: i64 = case
        .admin
        .query_one(
            "SELECT count(*) FROM awr_team.delivery_facts WHERE tenant_id=$1 AND project_id=$2",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap()
        .get(0);
    change(&case.admin,"UPDATE awr_team.delivery_candidates SET body_json=jsonb_set(body_json,'{manifest,entries,0,byte_length}','1e410') WHERE work_id='a'").await;
    let mut failures = Vec::new();
    for operation in operations {
        let status = read_status(case, operation).await;
        eprintln!("candidate JSON {operation}={status}");
        if status == "panic" {
            failures.push(operation);
        }
    }
    let listing = schedule(case).await;
    let detail = case
        .store
        .inspect_integration(TENANT, PROJECT, SUPERVISOR, "a", &intent)
        .await;
    let later = case
        .store
        .reserve_inspection(TENANT, PROJECT, WORKER, reservation(case, "next"))
        .await;
    let attempt = ingest(case, pending.clone()).await;
    eprintln!(
        "candidate JSON: schedule={} detail={} reserve={} ingest={}",
        outcome(&listing),
        outcome(&detail),
        outcome(&later),
        outcome(&attempt)
    );
    assert!(listing.is_err() && detail.is_err() && later.is_err() && attempt.is_err());
    let after: i64 = case
        .admin
        .query_one(
            "SELECT count(*) FROM awr_team.delivery_facts WHERE tenant_id=$1 AND project_id=$2",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(before, after);
    assert_eq!(
        case.admin
            .execute(
                "UPDATE awr_team.delivery_candidates SET body_json=$1 WHERE work_id='a'",
                &[&json!(case.selection.candidate)]
            )
            .await
            .unwrap(),
        1
    );
    assert_eq!(ingest(case, pending).await.unwrap()["state"], "applied");
    assert!(
        failures.is_empty(),
        "compact readers interrupted: {failures:?}"
    );
}

#[tokio::test]
async fn unreadable_or_absent_contract_checks_do_not_interrupt_submission_or_inspection() {
    let source = confirmed().await;
    let case = &source.f;
    let original = contract(case).await;
    let operations = [
        "delivery.submission.describe",
        "delivery.neutral.inspect",
        "work.observe",
        "work.snapshot",
    ];
    let mut failures = Vec::new();
    for operation in operations {
        assert_eq!(read_status(case, operation).await, "ok");
    }
    for (mode, expression) in [
        ("absent", "contract_json-'verification_requirements'"),
        (
            "outside-decimal-range",
            "jsonb_set(contract_json,'{verification_requirements,0}','1e410')",
        ),
    ] {
        change(&case.admin,&format!("UPDATE awr_team.work_contracts SET contract_json={expression} WHERE work_id='a' AND snapshot_id=(SELECT active_snapshot_id FROM awr_team.projects WHERE tenant_id='reader-tenant')")).await;
        for operation in operations {
            let status = read_status(case, operation).await;
            eprintln!("verification_requirements {mode}: {operation}={status}");
            if status == "panic" {
                failures.push((mode, operation));
            }
        }
        let store = DeliverySyncStore::from_config(case.config.clone());
        let request = case.request.clone();
        let prepared = tokio::spawn(async move {
            store
                .prepare_integration(TENANT, PROJECT, SUPERVISOR, request)
                .await
        })
        .await;
        let status = prepared
            .as_ref()
            .map(outcome)
            .unwrap_or_else(|_| "panic".to_string());
        eprintln!("verification_requirements {mode}: same prepare request={status}");
        if status == "panic" {
            failures.push((mode, "prepare retry"));
        }
        write_contract(case, &original, &case.set.contract_hash).await;
    }
    assert_eq!(neutral(case).await["selected_current"], true);
    assert!(
        failures.is_empty(),
        "contract reads interrupted: {failures:?}"
    );
}

#[tokio::test]
async fn execution_receipt_json_is_fallible_at_both_ends_of_the_chain() {
    let source = operator_case().await;
    let case = &source.f;
    let initial = last_execution(case).await;
    let caller = text(&initial["latest_receipt"]["receipt_id"]);
    let terminal = reconcile(case, "checked-report", "succeeded", true).await;
    for (position, key) in [("caller", caller), ("terminal", terminal)] {
        let data = receipt(&case.admin, &key).await;
        let header = prepare(&case.reads, SUPERVISOR, "a").await;
        assert_eq!(case.admin.execute("UPDATE awr_team.execution_receipts SET payload_json=jsonb_set(payload_json,'{note}','1e410') WHERE id=$1",&[&key]).await.unwrap(),1);
        let mut request = query("execution.inspect");
        request.work_id = Some("a".into());
        request.execution_id = Some(text(&initial["execution_id"]));
        let info = case.reads.query(TENANT, PROJECT, SUPERVISOR, request).await;
        let projection = facts(case).await;
        let finish = finish_given(case, &header, &format!("unreadable-{position}")).await;
        eprintln!(
            "{position} receipt: execution.inspect={} approved={} finalize={}",
            outcome(&info),
            projection["approved"]["status"],
            outcome(&finish)
        );
        assert_eq!(info.is_ok(), position == "caller");
        assert_ne!(projection["approved"]["status"], "satisfied");
        assert!(finish.is_err());
        assert_eq!(count(&case.admin, "completion_receipts").await, 0);
        put_receipt(&case.admin, &key, &data).await;
    }
    source.try_finalize("readable-chain").await.unwrap();
}

#[tokio::test]
async fn superseded_failed_verification_cannot_replace_valid_recovery_even_after_clock_change() {
    let source = SourceFixture::new(false).await;
    let case = &source.f;
    let slow = ordered_input(
        case,
        "late-failure",
        vec![observed_check(case, "first-failure", Failed)],
    )
    .await;
    let recent = case.check("completed-later", Passed).await;
    let late = ingest(case, slow.clone()).await.unwrap();
    assert_eq!(late["state"], "superseded");
    let late_id = text(&late["fact_ids"][0]);
    change(&case.admin,"UPDATE awr_team.delivery_inbox SET recorded_at=recorded_at+interval '1 day' WHERE event_id='late-failure'").await;
    assert_eq!(ingest(case, slow).await.unwrap(), late);
    let inspected = neutral(case).await;
    assert!(live_fact(&inspected, &recent));
    assert!(!live_fact(&inspected, &late_id));
    assert_eq!(facts(case).await["verified"]["status"], "satisfied");
    case.integrate().await;
    source.try_finalize("after-delayed-failure").await.unwrap();
    assert_eq!(count(&case.admin, "completion_receipts").await, 1);
}

#[tokio::test]
async fn stored_eligibility_must_match_before_lease_and_dispatch() {
    let source = SourceFixture::new(false).await;
    let case = &source.f;
    case.check("prior-pass", Passed).await;
    let id = text(&case.prepared().await["integration_id"]);
    let record = case.admin.query_one("SELECT eligibility_json,eligibility_digest FROM awr_team.delivery_integration_intents WHERE id=$1",&[&id]).await.unwrap();
    let mut stored: Value = record.get(0);
    let digest: String = record.get(1);
    assert_eq!(request_hash(&stored).unwrap(), digest);
    stored["connector_version"] = json!("75");
    assert_ne!(request_hash(&stored).unwrap(), digest);
    store_json(
        &case.admin,
        "delivery_integration_intents",
        "eligibility_json",
        &id,
        &stored,
    )
    .await;
    let lease = case
        .store
        .lease_integration(
            TENANT,
            PROJECT,
            WORKER,
            case.lease_request("check-before-lease", &id),
        )
        .await;
    eprintln!(
        "stored connector version 75, original {}: lease={}",
        case.request.connector_version,
        outcome(&lease)
    );
    if let Ok(grant) = &lease {
        let request = case.dispatch_request(
            "check-before-dispatch",
            &id,
            &text(&grant["data"]["lease_id"]),
        );
        let result = case
            .store
            .dispatch_integration(TENANT, PROJECT, WORKER, request)
            .await;
        eprintln!(
            "inconsistent eligibility digest: dispatch={} permit={} (no repository action)",
            outcome(&result),
            result.as_ref().is_ok_and(|item| item.permit.is_some())
        );
        assert!(
            result.is_err(),
            "stored eligibility no longer matches the preparation or the digest"
        );
    }
}

#[tokio::test]
async fn equal_but_modified_authority_versions_are_not_the_confirmed_eligibility() {
    let source = confirmed().await;
    let case = &source.f;
    let row = case.admin.query_one("SELECT eligibility_json,eligibility_digest FROM awr_team.delivery_integration_intents WHERE state='confirmed'",&[]).await.unwrap();
    let mut eligibility: Value = row.get(0);
    let digest: String = row.get(1);
    assert_eq!(request_hash(&eligibility).unwrap(), digest);
    eligibility["read_set"]["authority_version"] = json!("73");
    assert_ne!(request_hash(&eligibility).unwrap(), digest);
    assert_eq!(case.admin.execute("UPDATE awr_team.delivery_integration_intents SET eligibility_json=$1, request_json=jsonb_set(request_json,'{prepare,read_set,authority_version}',to_jsonb('73'::text)) WHERE state='confirmed'",&[&eligibility]).await.unwrap(),1);
    let projected = facts(case).await;
    let finish = source.try_finalize("modified-authority").await;
    let rows = count(&case.admin, "completion_receipts").await;
    eprintln!(
        "authority_version original={} both copies=73 eligibility_digest matches=false merged={} closable={} finalize={} completions={rows}",
        case.set.authority_version,
        projected["merged"]["status"],
        projected["goal_closable"],
        outcome(&finish)
    );
    assert!(finish.is_err() && rows == 0 && projected["merged"]["status"] != "satisfied");
}

#[tokio::test]
async fn unselected_legacy_epoch_fallback_compared_with_missing_origin() {
    for workstream in [false, true] {
        let (_guard, db, name, reads) = setup().await;
        let config = common::with_app_role(&common::test_config(), &name);
        let api = ReviewStore::from_config(config.clone());
        let projected = DeliveryReleaseStore::from_config(config);
        let id = review_data(&db, &reads, &api, true).await;
        if workstream {
            change(
                &db,
                "UPDATE awr_team.workstream_modes SET enabled=true WHERE tenant_id='reader-tenant'",
            )
            .await;
        }
        let initial = json!(
            projected
                .five_fact_projection(TENANT, PROJECT, "a")
                .await
                .unwrap()
        );
        assert_eq!(initial["goal_closable"], true);
        replace_event_epoch(&db, &id, &json!("37")).await;
        let stale = json!(
            projected
                .five_fact_projection(TENANT, PROJECT, "a")
                .await
                .unwrap()
        );
        assert_eq!(stale["goal_closable"], false);
        change(&db,"UPDATE awr_team.events SET payload_json=payload_json-'coordinator_epoch' WHERE event_type='evidence.recorded'").await;
        let absent = json!(
            projected
                .five_fact_projection(TENANT, PROJECT, "a")
                .await
                .unwrap()
        );
        replace_event_epoch(&db, &id, &json!(37)).await;
        let numeric = json!(
            projected
                .five_fact_projection(TENANT, PROJECT, "a")
                .await
                .unwrap()
        );
        let result = if workstream {
            let header = prepare(&reads, A, "a").await;
            let args = json!({"evidence_id":id,"session_id":"session-a","expected_session_version":"1","context_complete":true});
            reads
                .commands()
                .execute(
                    TENANT,
                    PROJECT,
                    A,
                    command(&header, "single-epoch", "work.complete", args),
                )
                .await
                .map(drop)
        } else {
            api.complete(
                TENANT,
                PROJECT,
                "agent",
                "cli-a",
                "single-epoch",
                "a",
                "main",
                &id,
                None,
                true,
            )
            .await
            .map(drop)
        };
        eprintln!(
            "unselected workstream={workstream} live=epoch-a old_string={} absent={} numeric={} complete={} receipts={}",
            stale["goal_closable"],
            absent["goal_closable"],
            numeric["goal_closable"],
            outcome(&result),
            count(&db, "completion_receipts").await
        );
        assert_eq!(numeric["goal_closable"], absent["goal_closable"]);
        assert_eq!(result.is_ok(), numeric["goal_closable"] == true);
    }
}

#[tokio::test]
async fn missing_prepare_and_request_halves_do_not_allow_new_effects() {
    let case = setup_content_integration().await;
    let id = text(&case.prepared().await["integration_id"]);
    let intact: Value = case
        .admin
        .query_one(
            "SELECT request_json FROM awr_team.delivery_integration_intents WHERE id=$1",
            &[&id],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(
        schedule(&case).await.unwrap()["integrations"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    for field in ["prepare", "request"] {
        let mut broken = intact.clone();
        assert!(broken.as_object_mut().unwrap().remove(field).is_some());
        store_json(
            &case.admin,
            "delivery_integration_intents",
            "request_json",
            &id,
            &broken,
        )
        .await;
        let listing = schedule(&case).await;
        let attempt = case
            .store
            .lease_integration(
                TENANT,
                PROJECT,
                WORKER,
                case.lease_request(&format!("partial-{field}"), &id),
            )
            .await;
        let detail = case
            .store
            .inspect_integration(TENANT, PROJECT, SUPERVISOR, "a", &id)
            .await;
        eprintln!(
            "absent {field}: schedule={} items={:?} lease={} inspect={} request_null/current_binding/authorized={:?}",
            outcome(&listing),
            listing
                .as_ref()
                .ok()
                .and_then(|value| value["integrations"].as_array().map(Vec::len)),
            outcome(&attempt),
            outcome(&detail),
            detail.as_ref().ok().map(|value| (
                value["integration_request"].is_null(),
                &value["current_binding"],
                &value["execution_authorized"]
            ))
        );
        assert!(matches!(attempt, Err(PgError::SourceDivergence)));
        if field == "prepare" {
            assert!(matches!(listing, Err(PgError::SourceDivergence)));
            assert!(matches!(detail, Err(PgError::SourceDivergence)));
        } else {
            if let Ok(value) = listing {
                assert!(value["integrations"].as_array().unwrap().is_empty());
                assert_eq!(value["execution_authorized"], false);
            }
            if let Ok(value) = detail {
                assert!(value["integration_request"].is_null());
                assert_eq!(value["execution_authorized"], false);
                assert_eq!(value["acceptance_ready"], false);
            }
        }
        assert_eq!(case.guards().await, 1);
    }
    store_json(
        &case.admin,
        "delivery_integration_intents",
        "request_json",
        &id,
        &intact,
    )
    .await;
    case.leased(&id).await;
}
