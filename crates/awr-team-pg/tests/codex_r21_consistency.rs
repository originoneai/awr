//! Round 21 state transitions and consistency checks on a fresh PostgreSQL schema.
//! Fixture methods create normal records. Selected columns are varied one at a time
//! to compare the stores against their own initial and restored results.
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
use awr_team::{SourceActivationPlan, delivery::*};
use awr_team_pg::*;
use fixture::{A, PROJECT, TENANT, command, prepare, query, setup};
use integration_fixture::{Fixture, SUPERVISOR, WORKER, setup_integration};
use serde_json::{Value, json};
use tokio_postgres::Client;

const LIMIT: i64 = 999_999_999_999_999_999;

fn label<T>(answer: &PgResult<T>) -> String {
    match answer {
        Ok(_) => "accepted".into(),
        Err(e) => format!("{e:?}"),
    }
}
fn id(v: &Value) -> String {
    v.as_str().unwrap().to_owned()
}
async fn change(db: &Client, sql: &str) {
    assert_eq!(
        db.execute(sql, &[]).await.unwrap(),
        1,
        "single row required for {sql}"
    );
}
async fn data(db: &Client, sql: &str) -> Value {
    db.query_one(sql, &[]).await.unwrap().get(0)
}
async fn package() -> SourceFixture {
    let x = SourceFixture::new(false).await;
    x.f.check("package-check", VerificationOutcome::Passed)
        .await;
    x
}
async fn read(f: &Fixture, op: &str) -> PgResult<Value> {
    let mut q = query(op);
    if op != "work.inbox" {
        q.work_id = Some("a".into());
    }
    Ok(f.reads.query(TENANT, PROJECT, SUPERVISOR, q).await?["data"].take())
}
fn matching(v: &Value, key: &str, value: &Value) -> bool {
    match v {
        Value::Array(arr) => arr.iter().any(|c| matching(c, key, value)),
        Value::Object(m) => {
            m.get(key) == Some(value) || m.values().any(|c| matching(c, key, value))
        }
        _ => false,
    }
}
async fn summary_current(f: &Fixture) -> bool {
    let v = read(f, "work.observe").await.unwrap();
    matching(&v, "current_binding", &json!(true))
}
async fn projection(f: &Fixture) -> Value {
    let release = DeliveryReleaseStore::from_config(f.config.clone());
    json!(
        release
            .five_fact_projection(TENANT, PROJECT, "a")
            .await
            .unwrap()
    )
}
async fn merged(f: &Fixture) -> bool {
    projection(f).await["merged"]["status"] == "satisfied"
}
async fn inspect(f: &Fixture, i: &str) -> PgResult<Value> {
    f.store
        .inspect_integration(TENANT, PROJECT, SUPERVISOR, "a", i)
        .await
}
async fn schedule(f: &Fixture) -> PgResult<Value> {
    let q = DeliveryScheduleQuery {
        work_id: "a".into(),
        connector_id: "git".into(),
        limit: 20,
        cursor: None,
    };
    f.store.schedule(TENANT, PROJECT, WORKER, q).await
}
async fn state(f: &Fixture) -> Value {
    data(&f.admin,"SELECT jsonb_build_object('state',state,'fact',confirmation_fact_id,'current',confirmation_current,
      'lease',lease_id,'sent',dispatched_at IS NOT NULL,
      'guards',(SELECT count(*) FROM awr_team.delivery_integration_target_guards),
      'journal',(SELECT count(*) FROM awr_team.delivery_sync_requests),
      'events',(SELECT count(*) FROM awr_team.events)) FROM awr_team.delivery_integration_intents").await
}
async fn leased(f: &Fixture) -> (String, String) {
    let i = id(&f.prepared().await["integration_id"]);
    let lease = id(&f.leased(&i).await["lease_id"]);
    (i, lease)
}
async fn sent(f: &Fixture) -> (String, DeliveryIntegrationPermit) {
    let (i, l) = leased(f).await;
    let permit = f.dispatched(&i, &l).await.permit.expect("first dispatch");
    (i, permit)
}
async fn withdraw(f: &Fixture, i: &str, k: &str) -> PgResult<Value> {
    let args = RejectPreparedDeliveryIntegration {
        request_id: k.into(),
        read_set: f.set.clone(),
        integration_id: i.into(),
        reason: "Use the revised delivery plan.".into(),
    };
    f.store
        .reject_prepared_integration(TENANT, PROJECT, SUPERVISOR, args)
        .await
}
async fn record(f: &Fixture, i: &str, k: &str, outcome: IntegrationOutcome) -> String {
    f.ingest_record(k, f.observation(i, outcome)).await
}
async fn confirm(f: &Fixture, i: &str, fact: &str, k: &str) -> PgResult<Value> {
    f.store
        .confirm_integration(TENANT, PROJECT, WORKER, f.confirm_request(k, i, fact))
        .await
}
async fn event(f: &Fixture, k: &str) -> Value {
    f.admin
        .query_one(
            "SELECT receipt_json FROM awr_team.delivery_inbox WHERE event_id=$1",
            &[&k],
        )
        .await
        .unwrap()
        .get(0)
}
async fn replace_event(f: &Fixture, k: &str, v: &Value) {
    assert_eq!(
        f.admin
            .execute(
                "UPDATE awr_team.delivery_inbox SET receipt_json=$1 WHERE event_id=$2",
                &[v, &k]
            )
            .await
            .unwrap(),
        1
    )
}
async fn unchanged_conflict(f: &Fixture, i: &str, fact: &str, k: &str) {
    let before = state(f).await;
    let answer = confirm(f, i, fact, k).await;
    let after = state(f).await;
    eprintln!(
        "{k} result={} previous={} now={} guards={} unchanged={}",
        label(&answer),
        before["state"],
        after["state"],
        after["guards"],
        before == after
    );
    assert!(matches!(answer, Err(PgError::PreconditionsChanged)));
    assert_eq!(before, after);
    assert_eq!(after["guards"], 1);
}

#[tokio::test]
async fn unresolved_sequence_then_applied_with_intervening_rejection() {
    let f = setup_integration().await;
    let (i, _) = sent(&f).await;
    for (tag, outcome, expected) in [
        ("waiting", Pending, "dispatched"),
        ("undetermined", Unknown, "unknown"),
        ("waiting-again", Pending, "dispatched"),
    ] {
        let fact = record(&f, &i, tag, outcome).await;
        let result = confirm(&f, &i, &fact, &format!("confirm-{tag}"))
            .await
            .unwrap();
        assert_eq!(result["data"]["state"], expected);
        assert_eq!(f.guards().await, 1);
        assert_eq!(inspect(&f, &i).await.unwrap()["state"], expected);
        schedule(&f).await.unwrap();
    }
    let old = record(&f, &i, "applied-first", Applied).await;
    let middle = record(&f, &i, "rejected-next", Rejected).await;
    let recent = record(&f, &i, "applied-last", Applied).await;
    unchanged_conflict(&f, &i, &old, "earlier-matches-latest").await;
    unchanged_conflict(&f, &i, &middle, "rejection-precedes-application").await;
    let committed = confirm(&f, &i, &recent, "commit-latest").await.unwrap();
    assert_eq!(committed["data"]["state"], "confirmed");
    assert_eq!(f.guards().await, 0);
    record(&f, &i, "consistent-follow-up", Applied).await;
    let before = state(&f).await;
    let replay = confirm(&f, &i, &recent, "commit-latest").await.unwrap();
    assert_eq!(committed["data"], replay["data"]);
    assert_eq!(state(&f).await, before);
    assert_eq!(before["fact"], recent);
    assert!(merged(&f).await);
}

#[tokio::test]
async fn later_nonterminal_or_revised_result_prevents_earlier_confirmation() {
    let f = setup_integration().await;
    let (i, _) = sent(&f).await;
    for (idx, outcome) in [Pending, Unknown, Rejected, Applied]
        .into_iter()
        .enumerate()
    {
        let old = record(&f, &i, &format!("original-{idx}"), Applied).await;
        let DeliveryRecord::IntegrationObservation(mut next) = f.observation(&i, outcome) else {
            unreachable!()
        };
        next.external_reference = format!("fixture://report/alternate-{idx}");
        if let Some(r) = next.result_revision.as_mut() {
            r.value = "9".repeat(r.value.len());
        }
        f.ingest_record(
            &format!("later-{idx}"),
            DeliveryRecord::IntegrationObservation(next),
        )
        .await;
        unchanged_conflict(&f, &i, &old, &format!("compare-{idx}")).await;
    }
    let last = record(&f, &i, "final-rejection", Rejected).await;
    assert_eq!(
        confirm(&f, &i, &last, "commit-rejection").await.unwrap()["data"]["state"],
        "rejected"
    );
    assert_eq!(f.guards().await, 0);
}

#[tokio::test]
async fn conflicting_observation_on_same_slot_with_another_request() {
    let x = package().await;
    let f = &x.f;
    let (i, _) = sent(f).await;
    let first = record(f, &i, "first-application", Applied).await;
    let DeliveryRecord::IntegrationObservation(mut second) = f.observation(&i, Rejected) else {
        unreachable!()
    };
    second.request_id = Some(awr_team::RequestId::new("alternate-record").unwrap());
    f.ingest_record(
        "later-refusal",
        DeliveryRecord::IntegrationObservation(second),
    )
    .await;
    let trail=data(&f.admin,"SELECT jsonb_agg(jsonb_build_array(x.generation,i.state,f.envelope_json#>>'{record,data,outcome}',h.fact_id IS NOT NULL) ORDER BY x.generation)
        FROM awr_team.delivery_inbox i JOIN awr_team.delivery_inspections x ON x.id=i.inspection_id JOIN awr_team.delivery_facts f ON f.inbox_id=i.id
        LEFT JOIN awr_team.delivery_fact_heads h ON h.fact_id=f.id
        WHERE f.slot=(SELECT slot FROM awr_team.delivery_facts WHERE envelope_json#>>'{record,data,outcome}'='applied')").await;
    assert_eq!(trail.as_array().unwrap().len(), 2);
    assert_eq!(trail[1][3], true);
    let answer = confirm(f, &i, &first, "confirm-first-application").await;
    let row = state(f).await;
    let credit = merged(f).await;
    let finish = x.try_finalize("finish-after-conflict").await;
    eprintln!(
        "same slot [generation,inbox,outcome,head]={trail} confirm={} state={} guards={} merged={credit} finalize={}",
        label(&answer),
        row["state"],
        row["guards"],
        label(&finish)
    );
    assert!(
        matches!(answer, Err(PgError::PreconditionsChanged))
            && row["guards"] == 1
            && !credit
            && finish.is_err()
    );
}

#[tokio::test]
async fn later_observation_with_invalid_envelope_blocks_the_prior_result() {
    let f = setup_integration().await;
    let (i, _) = sent(&f).await;
    let a = record(&f, &i, "original", Applied).await;
    record(&f, &i, "repeat", Applied).await;
    change(&f.admin,"UPDATE awr_team.delivery_facts SET envelope_json=envelope_json-'protocol' WHERE inbox_id=(SELECT id FROM awr_team.delivery_inbox WHERE event_id='repeat')").await;
    unchanged_conflict(&f, &i, &a, "invalid-envelope").await;
}

#[tokio::test]
async fn later_observation_with_incomplete_receipt_cannot_resolve_a_guard() {
    let f = setup_integration().await;
    let (i, _) = sent(&f).await;
    let a = record(&f, &i, "prior", Applied).await;
    let b = record(&f, &i, "subsequent", Applied).await;
    change(&f.admin,"UPDATE awr_team.delivery_inbox SET receipt_json=receipt_json-'input_digest' WHERE event_id='subsequent'").await;
    let direct = confirm(&f, &i, &b, "check-subsequent").await;
    eprintln!(
        "newer same-outcome observation with missing input digest, direct result={}",
        label(&direct)
    );
    assert!(matches!(direct, Err(PgError::EvidenceInvalid)));
    unchanged_conflict(&f, &i, &a, "earlier-after-incomplete-receipt").await;
}

async fn blocked_reads(f: &Fixture, i: &str, name: &str) {
    let detail = inspect(f, i).await;
    let jobs = schedule(f).await;
    let live = summary_current(f).await;
    eprintln!(
        "{name} inspect={} schedule={} summary_current={live}",
        label(&detail),
        label(&jobs)
    );
    assert!(matches!(detail, Err(PgError::SourceDivergence)));
    assert!(matches!(jobs, Err(PgError::SourceDivergence)));
    assert!(!live);
}
async fn first_dispatch(
    f: &Fixture,
    i: &str,
    lease: &str,
    key: &str,
) -> PgResult<DeliveryIntegrationDispatch> {
    f.store
        .dispatch_integration(TENANT, PROJECT, WORKER, f.dispatch_request(key, i, lease))
        .await
}

#[tokio::test]
async fn guard_must_still_name_the_original_resource_and_reference() {
    let f = setup_integration().await;
    let (first, lease) = leased(&f).await;
    let mut second = f.request.clone();
    second.request_id = "prepare-again".into();
    let competing = f
        .store
        .prepare_integration(TENANT, PROJECT, SUPERVISOR, second.clone())
        .await;
    assert!(matches!(competing, Err(PgError::RecoveryBlocked)));
    change(
        &f.admin,
        "UPDATE awr_team.delivery_integration_target_guards SET reference=reference||'-archive'",
    )
    .await;
    let other = f
        .store
        .prepare_integration(TENANT, PROJECT, SUPERVISOR, second)
        .await
        .unwrap();
    let other_id = id(&other["data"]["integration_id"]);
    let other_lease = f
        .store
        .lease_integration(
            TENANT,
            PROJECT,
            WORKER,
            f.lease_request("lease-other", &other_id),
        )
        .await
        .unwrap();
    let a = first_dispatch(&f, &first, &lease, "dispatch-previous").await;
    let b = first_dispatch(
        &f,
        &other_id,
        &id(&other_lease["data"]["lease_id"]),
        "dispatch-current",
    )
    .await;
    let mut valid = 0;
    for attempt in [&a, &b] {
        if let Ok(result) = attempt
            && let Some(p) = result.permit.as_ref()
            && f.store
                .recheck_integration(TENANT, PROJECT, WORKER, p)
                .await
                .is_ok()
        {
            valid += 1;
        }
    }
    let summary=data(&f.admin,"SELECT jsonb_build_array(count(DISTINCT request_json#>>'{request,binding,target,reference}'),count(*) FILTER (WHERE dispatched_at IS NOT NULL),count(DISTINCT g.reference)) FROM awr_team.delivery_integration_intents d JOIN awr_team.delivery_integration_target_guards g ON g.intent_id=d.id").await;
    eprintln!(
        "original={} current={} rechecked={valid} [requested references,dispatched intents,guard references]={summary}",
        label(&a),
        label(&b)
    );
    assert!(a.is_err() && b.is_ok() && valid == 1 && summary == json!([1, 1, 2]));
}

#[tokio::test]
async fn missing_guard_blocks_each_pending_transition() {
    let f = setup_integration().await;
    let i = id(&f.prepared().await["integration_id"]);
    let save =
        "CREATE TEMP TABLE guard_snapshot AS TABLE awr_team.delivery_integration_target_guards";
    f.admin.batch_execute(save).await.unwrap();
    let remove = "DELETE FROM awr_team.delivery_integration_target_guards";
    let restore = "INSERT INTO awr_team.delivery_integration_target_guards TABLE guard_snapshot";
    change(&f.admin, remove).await;
    let before = state(&f).await;
    let attempt = f
        .store
        .lease_integration(TENANT, PROJECT, WORKER, f.lease_request("no-guard", &i))
        .await;
    assert!(matches!(attempt, Err(PgError::SourceDivergence)));
    assert!(withdraw(&f, &i, "withdraw-no-guard").await.is_err());
    assert_eq!(before, state(&f).await);
    change(&f.admin, restore).await;
    let l = id(&f.leased(&i).await["lease_id"]);
    change(&f.admin, remove).await;
    let before = state(&f).await;
    assert!(matches!(
        first_dispatch(&f, &i, &l, "without-guard").await,
        Err(PgError::SourceDivergence)
    ));
    assert!(withdraw(&f, &i, "withdraw-lease").await.is_err());
    assert_eq!(before, state(&f).await);
    change(&f.admin, restore).await;
    let p = f.dispatched(&i, &l).await.permit.unwrap();
    let confirmed = record(&f, &i, "completed", Applied).await;
    change(&f.admin, remove).await;
    let before = state(&f).await;
    assert!(matches!(
        f.store
            .recheck_integration(TENANT, PROJECT, WORKER, &p)
            .await,
        Err(PgError::SourceDivergence)
    ));
    assert!(matches!(
        confirm(&f, &i, &confirmed, "waiting-for-guard").await,
        Err(PgError::SourceDivergence)
    ));
    assert_eq!(before, state(&f).await);
    change(&f.admin, restore).await;
    f.store
        .recheck_integration(TENANT, PROJECT, WORKER, &p)
        .await
        .unwrap();
    confirm(&f, &i, &confirmed, "waiting-for-guard")
        .await
        .unwrap();
    assert_eq!(f.guards().await, 0);
}

#[tokio::test]
async fn confirmation_columns_on_pre_dispatch_states_are_not_optional_defaults() {
    let f = setup_integration().await;
    let i = id(&f.prepared().await["integration_id"]);
    let mut l = String::new();
    for stage in ["prepared", "leased", "rejected"] {
        match stage {
            "leased" => l = id(&f.leased(&i).await["lease_id"]),
            "rejected" => {
                withdraw(&f, &i, "withdraw").await.unwrap();
            }
            _ => {}
        }
        assert_eq!(state(&f).await["state"], stage);
        for (n, marker) in [
            "confirmation_current=false",
            "confirmation_current=true",
            "confirmation_fact_id=(SELECT id FROM awr_team.delivery_facts LIMIT 1)",
        ]
        .iter()
        .enumerate()
        {
            change(
                &f.admin,
                &format!("UPDATE awr_team.delivery_integration_intents SET {marker}"),
            )
            .await;
            let before = state(&f).await;
            let key = format!("check-{stage}-{n}");
            blocked_reads(&f, &i, &key).await;
            assert!(withdraw(&f, &i, &key).await.is_err());
            if stage == "leased" {
                assert!(first_dispatch(&f, &i, &l, "early-send").await.is_err());
            }
            if stage == "prepared" {
                assert!(
                    f.store
                        .lease_integration(
                            TENANT,
                            PROJECT,
                            WORKER,
                            f.lease_request("early-lease", &i)
                        )
                        .await
                        .is_err()
                );
            }
            assert_eq!(before, state(&f).await);
            change(&f.admin,"UPDATE awr_team.delivery_integration_intents SET confirmation_current=NULL,confirmation_fact_id=NULL").await;
            inspect(&f, &i).await.unwrap();
        }
    }
}

#[tokio::test]
async fn journal_cardinality_and_each_immutable_field_are_checked() {
    let x = package().await;
    let f = &x.f;
    let i = f.integrate().await;
    assert!(merged(f).await && summary_current(f).await);
    let saved = data(
        &f.admin,
        "SELECT result_json FROM awr_team.delivery_sync_requests WHERE request_id='dispatch'",
    )
    .await;
    for k in [
        "protocol",
        "request_id",
        "op",
        "committed_project_revision",
        "source_snapshot_id",
        "work_id",
        "workstream_id",
        "data",
        "state_basis",
        "acceptance_ready",
        "execution_authorized",
        "source_synchronized",
    ] {
        assert!(saved.get(k).is_some(), "missing control field {k}");
        let mut edited = saved.clone();
        if k == "data" {
            edited[k]["lease_id"] = json!("other-lease");
        } else {
            edited[k] = Value::Null;
        }
        assert_eq!(f.admin.execute("UPDATE awr_team.delivery_sync_requests SET result_json=$1 WHERE request_id='dispatch'",&[&edited]).await.unwrap(),1);
        blocked_reads(f, &i, k).await;
        assert!(!merged(f).await);
        assert_eq!(f.admin.execute("UPDATE awr_team.delivery_sync_requests SET result_json=$1 WHERE request_id='dispatch'",&[&saved]).await.unwrap(),1);
    }
    change(&f.admin,"INSERT INTO awr_team.delivery_sync_requests(tenant_id,project_id,actor_id,client_id,request_id,request_hash,result_json) SELECT tenant_id,project_id,actor_id,client_id,'second-entry',request_hash,result_json FROM awr_team.delivery_sync_requests WHERE request_id='dispatch'").await;
    blocked_reads(f, &i, "two-journal-entries").await;
    assert!(!merged(f).await && x.try_finalize("finish-duplicate").await.is_err());
    change(
        &f.admin,
        "DELETE FROM awr_team.delivery_sync_requests WHERE request_id='second-entry'",
    )
    .await;
    assert!(merged(f).await);
    change(
        &f.admin,
        "DELETE FROM awr_team.delivery_sync_requests WHERE request_id='dispatch'",
    )
    .await;
    blocked_reads(f, &i, "absent-journal-entry").await;
    assert!(!merged(f).await && x.try_finalize("finish-missing").await.is_err());
}

#[tokio::test]
async fn pre_dispatch_journal_entry_prevents_another_permit() {
    let f = setup_integration().await;
    let (i, l) = leased(&f).await;
    f.admin
        .batch_execute(
            "CREATE TEMP TABLE before_dispatch AS TABLE awr_team.delivery_integration_intents",
        )
        .await
        .unwrap();
    let _permit = f.dispatched(&i, &l).await.permit.unwrap();
    change(&f.admin,"UPDATE awr_team.delivery_integration_intents d SET state=b.state,dispatched_at=b.dispatched_at,dispatch_receipt_json=b.dispatch_receipt_json FROM before_dispatch b WHERE d.id=b.id").await;
    let before = state(&f).await;
    blocked_reads(&f, &i, "retained-dispatch").await;
    assert!(first_dispatch(&f, &i, &l, "next-dispatch").await.is_err());
    assert!(withdraw(&f, &i, "withdraw-after-dispatch").await.is_err());
    assert_eq!(before, state(&f).await);
    let historical = first_dispatch(&f, &i, &l, "dispatch").await.unwrap();
    assert!(historical.permit.is_none());
}

#[tokio::test]
async fn dispatch_journal_key_matches_its_receipt_identity() {
    let x = package().await;
    let f = &x.f;
    let i = f.integrate().await;
    assert!(merged(f).await);
    let mut q = query("delivery.neutral.outcome");
    q.work_id = Some("a".into());
    q.request_id = Some("dispatch".into());
    let baseline = f
        .reads
        .query(TENANT, PROJECT, WORKER, q.clone())
        .await
        .unwrap();
    assert_eq!(baseline["data"]["outcome"], "committed");
    change(&f.admin,"UPDATE awr_team.delivery_sync_requests SET request_id='other-request' WHERE request_id='dispatch'").await;
    let after = f.reads.query(TENANT, PROJECT, WORKER, q).await.unwrap();
    eprintln!(
        "original neutral.outcome before={} after={}",
        baseline["data"]["outcome"], after["data"]["outcome"]
    );
    assert_eq!(after["data"]["outcome"], "unknown");
    let detail = inspect(f, &i).await;
    let jobs = schedule(f).await;
    let credit = merged(f).await;
    let accepted = x.try_finalize("finish-renamed-journal").await;
    eprintln!(
        "journal key=other-request both receipts=dispatch inspect={} schedule={} merged={credit} finalize={}",
        label(&detail),
        label(&jobs),
        label(&accepted)
    );
    assert!(detail.is_err() && jobs.is_err() && !credit && accepted.is_err());
}

#[tokio::test]
async fn outer_receipt_identity_is_bound_even_if_copies_agree() {
    let f = setup_integration().await;
    let (i, _) = sent(&f).await;
    let saved = data(
        &f.admin,
        "SELECT dispatch_receipt_json FROM awr_team.delivery_integration_intents",
    )
    .await;
    for field in [
        "protocol",
        "work_id",
        "workstream_id",
        "source_snapshot_id",
        "request_id",
    ] {
        let mut edited = saved.clone();
        edited[field] = json!(if field == "request_id" {
            " "
        } else {
            "alternate"
        });
        for sql in [
            "UPDATE awr_team.delivery_sync_requests SET result_json=$1 WHERE request_id='dispatch'",
            "UPDATE awr_team.delivery_integration_intents SET dispatch_receipt_json=$1",
        ] {
            assert_eq!(f.admin.execute(sql, &[&edited]).await.unwrap(), 1);
        }
        blocked_reads(&f, &i, field).await;
    }
}

#[tokio::test]
async fn pinned_verification_time_boundaries_and_post_dispatch_outcome() {
    let x = package().await;
    let f = &x.f;
    let i = f.integrate().await;
    let db = &f.admin;
    let tables = [
        ("delivery_inspections", "created_at", "generation=1"),
        ("delivery_inbox", "recorded_at", "event_id='package-check'"),
    ];
    for (table, col, filter) in tables {
        for offset in ["+ interval '1 microsecond'", ""] {
            let sql = format!(
                "UPDATE awr_team.{table} SET {col}=(SELECT created_at {offset} FROM awr_team.delivery_integration_intents) WHERE {filter}"
            );
            change(db, &sql).await;
            if offset.is_empty() {
                inspect(f, &i).await.unwrap();
                assert!(merged(f).await);
            } else {
                blocked_reads(f, &i, table).await;
                assert!(!merged(f).await);
            }
        }
    }
    db.batch_execute("CREATE TEMP TABLE times AS SELECT created_at,dispatched_at FROM awr_team.delivery_integration_intents").await.unwrap();
    change(db,"UPDATE awr_team.delivery_integration_intents SET dispatched_at=created_at-interval '1 microsecond'").await;
    blocked_reads(f, &i, "verification-after-dispatch").await;
    change(db,"UPDATE awr_team.delivery_integration_intents SET dispatched_at=(SELECT dispatched_at FROM times)").await;
    for bad in ["dispatched", "unknown", "rejected"] {
        change(
            db,
            &format!("UPDATE awr_team.delivery_integration_intents SET state='{bad}'"),
        )
        .await;
        blocked_reads(f, &i, bad).await;
        assert!(!merged(f).await);
    }
    change(
        db,
        "UPDATE awr_team.delivery_integration_intents SET state='confirmed'",
    )
    .await;
    change(db,"UPDATE awr_team.delivery_inbox SET recorded_at=(SELECT dispatched_at-interval '1 microsecond' FROM times) WHERE event_id<>'package-check'").await;
    blocked_reads(f, &i, "observation-before-dispatch").await;
    assert!(!merged(f).await);
    change(db,"UPDATE awr_team.delivery_inbox SET recorded_at=(SELECT dispatched_at FROM times) WHERE event_id<>'package-check'").await;
    assert!(merged(f).await);
    assert!(x.try_finalize("finish-time-control").await.is_ok());
}

#[tokio::test]
async fn preparation_does_not_commit_an_unreadable_future_verification() {
    let f = setup_integration().await;
    change(&f.admin,"UPDATE awr_team.delivery_inbox SET recorded_at=clock_timestamp()+interval '1 hour' WHERE event_id='initial-check'").await;
    let result = f
        .store
        .prepare_integration(TENANT, PROJECT, SUPERVISOR, f.request.clone())
        .await;
    let jobs = schedule(&f).await;
    let guards = f.guards().await;
    if let Ok(v) = &result {
        let i = id(&v["data"]["integration_id"]);
        let detail = inspect(&f, &i).await;
        let cancel = withdraw(&f, &i, "cancel-future").await;
        eprintln!(
            "future verification prepare={} inspect={} schedule={} withdraw={} guards={guards}",
            label(&result),
            label(&detail),
            label(&jobs),
            label(&cancel)
        );
    }
    assert!(result.is_err() && guards == 0 && jobs.is_ok());
}

#[tokio::test]
async fn confirmation_binding_is_compared_to_the_intent_on_read() {
    let x = package().await;
    let f = &x.f;
    let i = f.integrate().await;
    assert!(summary_current(f).await && merged(f).await);
    let header = prepare(&f.reads, SUPERVISOR, "a").await;
    change(&f.admin,"UPDATE awr_team.delivery_facts SET envelope_json=jsonb_set(envelope_json,'{record,data,binding,candidate_version}',to_jsonb('2'::text)) WHERE id=(SELECT confirmation_fact_id FROM awr_team.delivery_integration_intents)").await;
    let observed:DeliveryEnvelope=serde_json::from_value(data(&f.admin,"SELECT envelope_json FROM awr_team.delivery_facts WHERE id=(SELECT confirmation_fact_id FROM awr_team.delivery_integration_intents)").await).unwrap();
    observed.validate().unwrap();
    assert!(
        observed
            .record
            .validate_against(&f.selection.candidate.binding)
            .is_err()
    );
    let a = inspect(f, &i).await;
    let b = schedule(f).await;
    let work = read(f, "work.observe").await;
    let c = work
        .as_ref()
        .is_ok_and(|v| matching(v, "current_binding", &json!(true)));
    eprintln!(
        "work.observe={} detail current_binding={}",
        label(&work),
        a.as_ref()
            .ok()
            .map(|v| v["current_binding"].clone())
            .unwrap_or_default()
    );
    let credit = merged(f).await;
    let cmd = command(
        &header,
        "complete-changed-binding",
        "delivery.finalize",
        json!({"session_id":"session-supervisor","expected_session_version":"1","evidence_id":f.evidence["evidence_id"],"context_complete":true}),
    );
    let result = f
        .reads
        .commands()
        .execute(TENANT, PROJECT, SUPERVISOR, cmd)
        .await;
    eprintln!(
        "confirmation candidate version differs inspect={} schedule={} summary_current={c} merged={credit} finalize={}",
        label(&a),
        label(&b),
        label(&result)
    );
    assert!(a.is_err() && b.is_err() && !c && !credit && result.is_err());
}

#[tokio::test]
async fn recorded_confirmation_source_agrees_across_reads() {
    let x = package().await;
    let f = &x.f;
    let i = f.integrate().await;
    assert!(summary_current(f).await && merged(f).await);
    change(&f.admin,"UPDATE awr_team.delivery_inbox SET receipt_json=receipt_json-'fact_source' WHERE event_id<>'package-check'").await;
    let a = inspect(f, &i).await;
    let b = schedule(f).await;
    let c = summary_current(f).await;
    let credit = merged(f).await;
    let result = x.try_finalize("complete-missing-source").await;
    eprintln!(
        "confirmation has no fact_source inspect={} schedule={} summary_current={c} merged={credit} finalize={}",
        label(&a),
        label(&b),
        label(&result)
    );
    assert!(a.is_err() && b.is_err() && !c && !credit && result.is_err());
}

async fn neutral_has(f: &Fixture, fid: &str) -> bool {
    let view = read(f, "delivery.neutral.inspect").await.unwrap();
    view["facts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["current"] == true && r["fact_id"] == fid)
}
async fn in_work_reads(f: &Fixture, run: &str) -> Vec<String> {
    let mut found = vec![];
    for op in [
        "work.prepare",
        "work.observe",
        "work.snapshot",
        "work.inbox",
    ] {
        let v = read(f, op).await.unwrap();
        let portion = match op {
            "work.inbox" => &v,
            "work.snapshot" => &v["observation"]["collaboration"],
            _ => &v["collaboration"],
        };
        if matching(portion, "run_id", &json!(run)) {
            found.push(op.into())
        }
    }
    found
}

#[tokio::test]
async fn real_inbox_receipt_matrix_and_restored_control() {
    let x = package().await;
    let f = &x.f;
    let raw = event(f, "package-check").await;
    let fid = id(&raw["fact_ids"][0]);
    assert!(neutral_has(f, &fid).await && !in_work_reads(f, "package-check").await.is_empty());
    for (key, bad) in [
        ("event_id", json!("different-event")),
        ("input_digest", json!("7".repeat(64))),
        ("fact_source", json!("caller_declared")),
        ("recorded_at_unix_ms", json!(-5)),
        ("recorded_at_unix_ms", json!(0)),
        ("recorded_at_unix_ms", json!(0.25)),
        ("recorded_at_unix_ms", Value::Null),
        ("fact_ids", json!([fid, fid])),
        ("fact_ids", json!([fid, "  "])),
        ("fact_ids", json!([false, fid])),
        ("fact_ids", json!(["other"])),
        ("fact_ids", json!({"id":fid})),
    ]
    .into_iter()
    {
        let mut v = raw.clone();
        v[key] = bad.clone();
        replace_event(f, "package-check", &v).await;
        let seen = in_work_reads(f, "package-check").await;
        let neutral = neutral_has(f, &fid).await;
        let attempt = f
            .store
            .prepare_integration(TENANT, PROJECT, SUPERVISOR, f.request.clone())
            .await;
        let p = projection(f).await;
        let from_observation = matching(&p["verified"], "run_id", &json!("package-check"));
        eprintln!(
            "receipt {key}={bad} work={seen:?} neutral={neutral} projected_run={from_observation} prepare={}",
            label(&attempt)
        );
        assert!(
            !neutral
                && seen.is_empty()
                && !from_observation
                && attempt.is_err()
                && f.guards().await == 0
        );
    }
    replace_event(f, "package-check", &raw).await;
    assert!(neutral_has(f, &fid).await);
    f.prepared().await;
}

fn outside(f: &Fixture) -> DeliveryRecord {
    let DeliveryRecord::IntegrationObservation(mut item) = f.observation("outside", Applied) else {
        unreachable!()
    };
    item.request_id = None;
    DeliveryRecord::IntegrationObservation(item)
}

#[tokio::test]
async fn real_and_pre_notification_observations_keep_distinct_receipt_rules() {
    let x = package().await;
    let f = &x.f;
    let fid = f.ingest_record("external-result", outside(f)).await;
    assert!(neutral_has(f, &fid).await && merged(f).await);
    for flag in ["pending", "delivered", "failed", "superseded"] {
        change(&f.admin,&format!("UPDATE awr_team.delivery_notifications SET state='{flag}' WHERE inbox_id=(SELECT id FROM awr_team.delivery_inbox WHERE event_id='external-result')")).await;
        replace_event(f, "external-result", &json!({})).await;
        assert!(!merged(f).await && !neutral_has(f, &fid).await);
    }
    change(&f.admin,"UPDATE awr_team.delivery_facts SET slot='legacy-slot' WHERE inbox_id=(SELECT id FROM awr_team.delivery_inbox WHERE event_id='external-result')").await;
    change(&f.admin,"UPDATE awr_team.delivery_fact_heads SET slot='legacy-slot' WHERE fact_id=(SELECT id FROM awr_team.delivery_facts WHERE slot='legacy-slot')").await;
    assert!(!merged(f).await);
    // A separate fixture observation has no ingestion event or notification history.
    let envelope = json!(DeliveryEnvelope {
        protocol: DELIVERY_PROTOCOL.into(),
        protocol_version: DELIVERY_PROTOCOL_VERSION,
        record: outside(f)
    });
    change(&f.admin,"INSERT INTO awr_team.delivery_inbox(tenant_id,project_id,id,connector_id,event_id,inspection_id,input_digest,state,receipt_json) SELECT tenant_id,project_id,'historical-inbox',connector_id,'historical-event',inspection_id,input_digest,'applied','{}' FROM awr_team.delivery_inbox WHERE event_id='external-result'").await;
    assert_eq!(f.admin.execute("INSERT INTO awr_team.delivery_facts(tenant_id,project_id,id,inbox_id,slot,envelope_json) VALUES($1,$2,'historical-fact','historical-inbox','pre-notification-slot',$3)",&[&TENANT,&PROJECT,&envelope]).await.unwrap(),1);
    change(&f.admin,"INSERT INTO awr_team.delivery_fact_heads(tenant_id,project_id,connector_id,work_id,slot,generation,fact_id) SELECT tenant_id,project_id,connector_id,work_id,'pre-notification-slot',generation,'historical-fact' FROM awr_team.delivery_fact_heads WHERE slot='legacy-slot'").await;
    assert!(merged(f).await);
    replace_event(
        f,
        "historical-event",
        &json!({"event_id":"historical-event"}),
    )
    .await;
    assert!(!merged(f).await);
}

#[tokio::test]
async fn connector_workstream_agrees_for_external_merge_and_source_note() {
    let x = package().await;
    let f = &x.f;
    let fid = f.ingest_record("another-outcome", outside(f)).await;
    assert!(merged(f).await && neutral_has(f, &fid).await);
    let mut req = x.request("record-observations", "unused").await;
    req.completion_receipt_id = None;
    change(&f.admin,"UPDATE awr_team.delivery_connectors SET workstream_id='00000000000000000000000002' WHERE id='git'").await;
    let current = neutral_has(f, &fid).await;
    let seen = in_work_reads(f, "package-check").await;
    let p = projection(f).await;
    let note = f
        .store
        .prepare_source_publication(TENANT, PROJECT, WORKER, req)
        .await;
    let included:bool=f.admin.query_one("SELECT EXISTS(SELECT 1 FROM awr_team.delivery_source_publications WHERE note_json->'fact_ids' ? $1)",&[&fid]).await.unwrap().get(0);
    eprintln!(
        "external observation other workstream neutral={current} work={seen:?} verified_run={} merged={} automatic={} publication={} included={included}",
        matching(&p["verified"], "run_id", &json!("package-check")),
        p["merged"]["status"],
        p["merged"]["automatically_verified"],
        label(&note)
    );
    assert!(!current && seen.is_empty() && !included && p["merged"]["status"] != "satisfied");
}

#[tokio::test]
async fn connector_ownership_for_confirmed_delivery() {
    let x = package().await;
    let f = &x.f;
    let i = f.integrate().await;
    let fact = id(&state(f).await["fact"]);
    assert!(merged(f).await && neutral_has(f, &fact).await);
    change(&f.admin,"UPDATE awr_team.delivery_connectors SET workstream_id='00000000000000000000000002' WHERE id='git'").await;
    let current = neutral_has(f, &fact).await;
    let detail = inspect(f, &i).await;
    let credit = merged(f).await;
    let result = x.try_finalize("other-stream").await;
    eprintln!(
        "confirmed observation other workstream neutral={current} inspect={} merged={credit} finalize={}",
        label(&detail),
        label(&result)
    );
    assert!(!current && !credit && result.is_err());
}

#[tokio::test]
async fn selected_candidate_columns_and_typed_body_are_one_record() {
    let x = package().await;
    let f = &x.f;
    let i = f.integrate().await;
    assert!(merged(f).await);
    for (n,set) in ["candidate_id='other-candidate'","candidate_version='next'","work_id='c'","body_json=jsonb_set(body_json,'{binding,target,reference}',to_jsonb('another-target'::text))"].into_iter().enumerate(){
        change(&f.admin,&format!("UPDATE awr_team.delivery_candidates SET {set}")).await;
        let detail=inspect(f,&i).await;
        let scheduled=schedule(f).await;
        let inbox=read(f,"work.inbox").await;
        let neutral=read(f,"delivery.neutral.inspect").await;
        let p=DeliveryReleaseStore::from_config(f.config.clone()).five_fact_projection(TENANT,PROJECT,"a").await;
        let credited=p.as_ref().is_ok_and(|v|json!(v)["merged"]["status"]=="satisfied");
        let reserve=ReserveDeliveryInspection{request_id:format!("candidate-reserve-{n}"),read_set:f.set.clone(),connector_id:"git".into(),connector_version:"1".into(),candidate_digest:f.request.candidate_digest.clone(),lease_seconds:30};
        let inspection=f.store.reserve_inspection(TENANT,PROJECT,WORKER,reserve).await;
        let mut selection=f.selection.clone();
        selection.request_id=format!("candidate-back-{n}");
        selection.expected_selected_digest=Some(f.request.candidate_digest.clone());
        let reselect=f.store.select_candidate(TENANT,PROJECT,A,selection).await;
        eprintln!("candidate case={n} detail={} schedule={} inbox={} neutral={} merge_credit={credited} reserve={} reselect={}",label(&detail),label(&scheduled),label(&inbox),label(&neutral),label(&inspection),label(&reselect));
        assert!(detail.is_err() && scheduled.is_err() && inbox.is_err() && neutral.is_err() && !credited && inspection.is_err() && reselect.is_err());
        let original=json!(f.selection.candidate);
        assert_eq!(f.admin.execute("UPDATE awr_team.delivery_candidates SET body_json=$1,work_id='a',candidate_version=$1::jsonb#>>'{binding,candidate_version}',candidate_id=$1::jsonb#>>'{binding,candidate_id}'",&[&original]).await.unwrap(),1);
        assert!(merged(f).await);
    }
}

#[tokio::test]
async fn retained_candidate_with_displaced_work_column_still_owns_its_version() {
    let x = package().await;
    let f = &x.f;
    let mut next = f.selection.clone();
    next.request_id = "select-follow-up".into();
    next.expected_selected_digest = Some(f.request.candidate_digest.clone());
    next.candidate.binding.candidate_version = "2".into();
    let v2 = f
        .store
        .select_candidate(TENANT, PROJECT, A, next)
        .await
        .unwrap();
    let mut previous = f.selection.clone();
    previous.expected_selected_digest = Some(id(&v2["data"]["candidate_digest"]));
    previous.request_id = "retained-control".into();
    previous
        .candidate
        .binding
        .source_revision
        .as_mut()
        .unwrap()
        .value = "5".repeat(64);
    assert!(matches!(
        f.store
            .select_candidate(TENANT, PROJECT, A, previous.clone())
            .await,
        Err(PgError::IdempotencyConflict)
    ));
    change(
        &f.admin,
        "UPDATE awr_team.delivery_candidates SET work_id='c' WHERE candidate_version='1'",
    )
    .await;
    previous.request_id = "retained-after-work-change".into();
    let result = f.store.select_candidate(TENANT, PROJECT, A, previous).await;
    let count=data(&f.admin,"SELECT jsonb_build_array(count(*),count(DISTINCT binding_digest),count(DISTINCT (body_json#>>'{binding,work_id}',body_json#>>'{binding,candidate_id}',body_json#>>'{binding,candidate_version}'))) FROM awr_team.delivery_candidates WHERE body_json#>>'{binding,candidate_version}'='1'").await;
    eprintln!(
        "prior version after work column moved select={} [rows,digests,body identities]={count}",
        label(&result)
    );
    assert!(result.is_err() && count == json!([1, 1, 1]));
}

#[tokio::test]
async fn displaced_connector_does_not_remove_an_unresolved_delivery_requirement() {
    let x = package().await;
    let f = &x.f;
    let (i, _) = sent(f).await;
    let before = x.try_finalize("finish-outstanding").await;
    assert!(matches!(
        before,
        Err(PgError::IntegrationNotConfirmed { .. })
    ));
    x.assert_no_completion().await;
    change(
        &f.admin,
        "UPDATE awr_team.delivery_connectors SET work_id='c' WHERE id='git'",
    )
    .await;
    let detail = inspect(f, &i).await;
    let credit = merged(f).await;
    let result = x.try_finalize("finish-after-work-change").await;
    let snapshot = state(f).await;
    let count = data(
        &f.admin,
        "SELECT to_jsonb(count(*)) FROM awr_team.completion_receipts",
    )
    .await;
    eprintln!(
        "displaced sole connector baseline={} inspect={} merged={credit} finalize={} completions={count} state={} guards={}",
        label(&before),
        label(&detail),
        label(&result),
        snapshot["state"],
        snapshot["guards"]
    );
    assert!(result.is_err() && count == 0);
}

#[tokio::test]
async fn confirmed_connector_work_disagreement_with_a_second_route() {
    let x = package().await;
    let f = &x.f;
    f.integrate().await;
    let route = ConfigureDeliveryConnector {
        request_id: "configure-additional".into(),
        read_set: f.set.clone(),
        expected_connector_version: "0".into(),
        mapping: DeliveryConnectorMapping {
            connector_id: "additional".into(),
            provider: "local_git".into(),
            resource: f.selection.candidate.binding.target.resource.clone(),
            principal_actor_id: "integrator".into(),
            principal_client_id: "cli-worker".into(),
            fact_source: FactSource::AdapterObservation,
            enabled: true,
            source_locator: None,
        },
    };
    f.store
        .configure_connector(TENANT, PROJECT, WORKER, route)
        .await
        .unwrap();
    assert!(merged(f).await);
    change(
        &f.admin,
        "UPDATE awr_team.delivery_connectors SET work_id='c' WHERE id='git'",
    )
    .await;
    let rejected = x.try_finalize("complete-with-other-route").await;
    eprintln!(
        "other route retained, origin work differs finalize={}",
        label(&rejected)
    );
    assert!(!merged(f).await && matches!(rejected, Err(PgError::IntegrationNotConfirmed { .. })));
    x.assert_no_completion().await;
}

#[tokio::test]
async fn refresh_only_carries_completion_from_a_valid_inclusion_receipt() {
    for variant in ["intact", "timestamp", "membership", "workstream"] {
        let x = package().await;
        let f = &x.f;
        let i = f.integrate().await;
        let done = x.try_finalize("complete").await.unwrap();
        let inclusion = record(f, &i, "refresh-target", Applied).await;
        let queue = f
            .store
            .sync_intents(TENANT, PROJECT, WORKER, f.set.workstream_id, 64, None)
            .await
            .unwrap();
        let job = queue["intents"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|j| j["kind"] == "source" && j["origin"] == "adapter_observation")
            .max_by_key(|j| id(&j["generation"]).parse::<u64>().unwrap())
            .unwrap();
        let claim = ClaimDeliverySyncIntent {
            intent_id: id(&job["intent_id"]),
            expected_fence: id(&job["fence"]),
            read_set: serde_json::from_value(job["read_set"].clone()).unwrap(),
            worker_id: "metadata".into(),
            lease_seconds: 60,
            request_id: "reserve-refresh".into(),
        };
        let lease = f
            .store
            .claim_sync_intent(TENANT, PROJECT, WORKER, claim)
            .await
            .unwrap()
            .unwrap();
        let mut v = event(f, "refresh-target").await;
        match variant {
            "timestamp"=>v["recorded_at_unix_ms"]=json!(0),
            "membership"=>v["fact_ids"]=json!([inclusion,inclusion]),
            "workstream"=>change(&f.admin,"UPDATE awr_team.delivery_connectors SET workstream_id='00000000000000000000000002' WHERE id='git'").await,
            _=>{}
        }
        replace_event(f, "refresh-target", &v).await;
        let result = f
            .store
            .prepare_sync_source(TENANT, PROJECT, WORKER, &lease, 45)
            .await;
        let note=data(&f.admin,"SELECT COALESCE((SELECT note_json FROM awr_team.delivery_source_publications LIMIT 1),'{}'::jsonb)").await;
        let linked =
            note["completion_reference"]["receipt_id"] == done["receipt"]["data"]["receipt_id"];
        let used = note["fact_ids"]
            .as_array()
            .is_some_and(|items| items.contains(&json!(inclusion)));
        eprintln!(
            "refresh {variant} result={} completion_link={linked} included={used}",
            label(&result)
        );
        assert_eq!((linked, used), (variant == "intact", variant == "intact"));
    }
}

// All commands use headers refreshed by the fixture's work.prepare operation.
async fn submit(f: &Fixture, op: &str, key: &str, mut args: Value) -> PgResult<Value> {
    let supervisor = op == "execution.reconcile";
    let who = if supervisor { SUPERVISOR } else { A };
    let mut q = query("work.prepare");
    q.work_id = Some("a".into());
    let header = f.reads.query(TENANT, PROJECT, who, q).await?;
    if matches!(
        op,
        "execution.start" | "execution.prepare" | "execution.reconcile" | "claim.acquire"
    ) {
        args["expected_work_version"] = header["data"]["runtime"]["work_version"].clone();
    }
    args["session_id"] = json!(if supervisor {
        "session-supervisor"
    } else {
        "session-a"
    });
    if args.get("expected_session_version").is_none() {
        args["expected_session_version"] = json!("1");
    }
    let answer = f
        .reads
        .commands()
        .execute(TENANT, PROJECT, who, command(&header, key, op, args))
        .await?;
    Ok(answer["receipt"]["data"].clone())
}
fn claim(f: &Fixture) -> Value {
    let sel = &f.selection;
    json!({"claim_id":sel.claim_id,"expected_fence":sel.fence,"expected_lease_version":sel.lease_version})
}
async fn running(f: &Fixture) -> String {
    let mut request = claim(f);
    request["declared_scope"] = json!(["src/api"]);
    request["input_digest"] = json!(integration_fixture::INPUT);
    let plan = submit(f, "execution.prepare", "reserve-work", request)
        .await
        .unwrap();
    let mut start = claim(f);
    start["execution_id"] = plan["execution_id"].clone();
    start["expected_execution_version"] = plan["execution_version"].clone();
    start["execution_mode"] = json!("caller_managed");
    let ack = submit(f, "execution.start", "start-work", start)
        .await
        .unwrap();
    assert_eq!(ack["state"], "running");
    id(&plan["execution_id"])
}
async fn authorize_reconciliation(f: &Fixture) {
    change(
        &f.admin,
        "UPDATE awr_team.actors SET kind='human' WHERE id='supervisor'",
    )
    .await;
    change(&f.admin,"UPDATE awr_team.project_memberships SET role='admin',business_roles=NULL WHERE actor_id='supervisor'").await;
    change(&f.admin,"UPDATE awr_team.workstream_grants SET can_manage=true,can_reconcile_execution=true WHERE client_id='cli-supervisor'").await;
}
async fn reconcile(f: &Fixture, exec: &str, stop: bool, key: &str) -> PgResult<Value> {
    let prior=f.admin.query_one("SELECT execution_version::text,(SELECT id FROM awr_team.execution_receipts WHERE execution_id=$1 ORDER BY created_at DESC,id DESC LIMIT 1) FROM awr_team.executions WHERE id=$1",&[&exec]).await.unwrap();
    let args = json!({"execution_id":exec,"expected_execution_version":prior.get::<_,String>(0),"reviewed_receipt_id":prior.get::<_,Option<String>>(1),"clear_recovery_block":stop,
        "facts":{"outcome":"succeeded","input_digest":integration_fixture::INPUT,"output_digest":f.evidence["artifact_digest"],"environment_digest":"c".repeat(64),
        "observed_paths":["src/api/result.json"],"executor_stopped":stop,"note":"Reviewed the execution record against the saved artifact."}});
    submit(f, "execution.reconcile", key, args).await
}
async fn original(f: &Fixture) -> (String, Value) {
    let r=f.admin.query_one("SELECT id,payload_json FROM awr_team.execution_receipts WHERE receipt_kind='caller_asserted'",&[]).await.unwrap();
    (r.get(0), r.get(1))
}
async fn receipt(db: &Client, key: &str, v: &Value) {
    let digest = awr_team::request_hash(v).unwrap();
    assert_eq!(
        db.execute(
            "UPDATE awr_team.execution_receipts SET payload_json=$2,digest=$3 WHERE id=$1",
            &[&key, v, &digest]
        )
        .await
        .unwrap(),
        1
    );
}
async fn chain(x: &SourceFixture, unresolved: usize) {
    let f = &x.f;
    let exec = id(&original(f).await.1["execution_id"]);
    authorize_reconciliation(f).await;
    for n in 0..unresolved {
        let r = reconcile(f, &exec, false, &format!("review-{n}"))
            .await
            .unwrap();
        assert_eq!(r["state"], "unknown");
    }
    let end = reconcile(f, &exec, true, "conclude").await.unwrap();
    assert_eq!(end["state"], "succeeded");
    assert_eq!(projection(f).await["approved"]["status"], "satisfied");
}

#[tokio::test]
async fn every_reconciliation_step_requires_its_own_note() {
    let x = package().await;
    let f = &x.f;
    f.integrate().await;
    chain(&x, 2).await;
    let items=f.admin.query("SELECT id,payload_json FROM awr_team.execution_receipts WHERE receipt_kind='reconcile' ORDER BY created_at,id",&[]).await.unwrap();
    assert_eq!(items.len(), 3);
    for (k, row) in items.iter().enumerate() {
        let key: String = row.get(0);
        let payload: Value = row.get(1);
        for (n, note) in [
            json!(" \n\t"),
            Value::Null,
            json!(false),
            json!("x".repeat(4097)),
            json!("x".repeat(4096)),
        ]
        .into_iter()
        .enumerate()
        {
            let mut edited = payload.clone();
            edited["note"] = note;
            receipt(&f.admin, &key, &edited).await;
            let approved = projection(f).await["approved"]["status"] == "satisfied";
            eprintln!("link={k} note_case={n} approved={approved}");
            assert_eq!(approved, n == 4);
        }
        let mut missing = payload.clone();
        missing.as_object_mut().unwrap().remove("note").unwrap();
        receipt(&f.admin, &key, &missing).await;
        assert!(
            x.try_finalize(&format!("missing-link-note-{k}"))
                .await
                .is_err()
        );
        x.assert_no_completion().await;
        receipt(&f.admin, &key, &payload).await;
    }
    x.try_finalize("complete-after-notes").await.unwrap();
}

fn minimal_caller(body: &Value) -> Value {
    let mut out = json!({"effects_settled":false});
    for field in [
        "workstream_id",
        "ownership_version",
        "client_id",
        "contract_hash",
        "execution_version",
        "outcome",
        "session_id",
        "scope_violation",
        "output_digest",
        "observed_paths",
        "note",
        "coordinator_epoch",
        "terminal_reported",
        "artifact_verified",
    ] {
        out[field] = body[field].clone();
    }
    out
}
#[tokio::test]
async fn original_contract_survives_two_missing_policy_markers() {
    let x = package().await;
    let f = &x.f;
    f.integrate().await;
    chain(&x, 1).await;
    let (key, root) = original(f).await;
    let stored = data(
        &f.admin,
        "SELECT settlement_policy_json FROM awr_team.executions WHERE work_id='a'",
    )
    .await;
    assert_eq!(stored, root["settlement_policy"]);
    let actual=data(&f.admin,"SELECT c.contract_json->'execution_settlement' FROM awr_team.work_contracts c JOIN awr_team.projects p ON p.active_snapshot_id=c.snapshot_id AND c.project_id=p.id WHERE c.work_id='a'").await;
    assert_eq!(actual, stored);
    let reduced = minimal_caller(&root);
    assert!(reduced.get("workspace_settlement").is_none());
    receipt(&f.admin, &key, &reduced).await;
    change(&f.admin,"UPDATE awr_team.executions SET settlement_policy_json=NULL WHERE work_id='a' AND workspace_effects_settled=false").await;
    let p = projection(f).await;
    let denied = x.try_finalize("check-absent-markers").await;
    eprintln!(
        "contract mode={} approval={} finalize={}",
        actual["mode"],
        p["approved"]["status"],
        label(&denied)
    );
    assert!(denied.is_err() && p["approved"]["status"] != "satisfied");
    x.assert_no_completion().await;
    assert_eq!(
        f.admin
            .execute(
                "UPDATE awr_team.executions SET settlement_policy_json=$1 WHERE work_id='a'",
                &[&stored]
            )
            .await
            .unwrap(),
        1
    );
    receipt(&f.admin, &key, &root).await;
    x.try_finalize("restored-policy").await.unwrap();
}

struct Successor {
    store: SourceStore,
    proposal: String,
    plan: SourceActivationPlan,
}
async fn stage_source(x: &SourceFixture, release: Value) -> Successor {
    submit(&x.f, "claim.release", "release-package", release)
        .await
        .unwrap();
    let path = x.root.0.join("ledger.yaml");
    let original = std::fs::read_to_string(&path).unwrap();
    let adjusted = original.replace("paths: [src/api]", "paths: [src/api, src/validation]");
    assert_ne!(original, adjusted);
    std::fs::write(&path, adjusted).unwrap();
    let prepared = awr_source::prepare_publish_from_server_directory(
        &x.root.0,
        "ledger.yaml",
        PROJECT,
        &Default::default(),
    )
    .unwrap();
    let source = SourceStore::from_config(x.f.config.clone());
    let mut files = vec![];
    for file in prepared.files {
        files.push(SourceFile {
            path: file.path,
            bytes: file.bytes,
        });
    }
    let input = IngestRequest {
        tenant_id: TENANT.into(),
        project_id: PROJECT.into(),
        actor_id: "supervisor".into(),
        parser_version: prepared.parser_version,
        files,
    };
    let (item, _) = source.ingest_publish_candidate(input).await.unwrap();
    source
        .approve(
            TENANT,
            PROJECT,
            &item.proposal_id,
            "integrator",
            &item.manifest_digest,
        )
        .await
        .unwrap();
    let plan = SourceActivationPlan {
        approved_candidate_digest: item.manifest_digest.clone(),
        candidate_digest: item.manifest_digest,
        expected_authority_epoch: item.base_epoch,
        parser_version: item.parser_version,
    };
    Successor {
        store: source,
        proposal: item.proposal_id,
        plan,
    }
}
impl Successor {
    async fn apply(&self, f: &Fixture, case: &str) -> bool {
        let snapshot = "SELECT to_jsonb(active_snapshot_id) FROM awr_team.projects WHERE tenant_id='reader-tenant' AND id='reader-project'";
        let old = data(&f.admin, snapshot).await;
        let result = self
            .store
            .activate_workstreams(TENANT, PROJECT, "supervisor", &self.proposal, &self.plan)
            .await;
        let changed = old != data(&f.admin, snapshot).await;
        eprintln!(
            "source {case} activation={} snapshot_changed={changed}",
            label(&result)
        );
        assert_eq!(changed, result.is_ok());
        assert!(matches!(result, Ok(_) | Err(PgError::RecoveryBlocked)));
        changed
    }
}
#[tokio::test]
async fn activation_requires_the_contract_policy_after_reconciliation() {
    for depth in 0..=1 {
        let x = package().await;
        let f = &x.f;
        chain(&x, depth).await;
        let (key, root) = original(f).await;
        let stage = stage_source(&x, claim(f)).await;
        let mut drift = root.clone();
        drift["settlement_policy"]["workspace_id"] = json!("alternate-workspace");
        receipt(&f.admin, &key, &drift).await;
        let alternate = &drift["settlement_policy"];
        assert_eq!(
            f.admin
                .execute(
                    "UPDATE awr_team.executions SET settlement_policy_json=$1 WHERE work_id='a'",
                    &[alternate]
                )
                .await
                .unwrap(),
            1
        );
        assert!(
            !stage
                .apply(f, &format!("contract-disagreement-depth-{depth}"))
                .await
        );
        let original = &root["settlement_policy"];
        assert_eq!(
            f.admin
                .execute(
                    "UPDATE awr_team.executions SET settlement_policy_json=$1 WHERE work_id='a'",
                    &[original]
                )
                .await
                .unwrap(),
            1
        );
        if depth == 0 {
            assert!(!stage.apply(f, "caller-disagreement").await);
        }
        receipt(&f.admin, &key, &root).await;
        assert!(stage.apply(f, &format!("control-depth-{depth}")).await);
    }
}
#[tokio::test]
async fn activation_checks_the_caller_policy_after_an_unresolved_link() {
    let x = package().await;
    let f = &x.f;
    chain(&x, 1).await;
    let (key, mut root) = original(f).await;
    let row=data(&f.admin,"SELECT jsonb_build_array(workspace_effects_settled,settlement_policy_json IS NOT NULL) FROM awr_team.executions WHERE work_id='a'").await;
    assert_eq!(row, json!([false, true]));
    let stage = stage_source(&x, claim(f)).await;
    assert_eq!(projection(f).await["approved"]["status"], "satisfied");
    root["settlement_policy"]["workspace_id"] = json!("other-workspace");
    receipt(&f.admin, &key, &root).await;
    let approved = projection(f).await["approved"]["status"].clone();
    eprintln!(
        "after unresolved link [workspace settled,stored policy]={row} other caller workspace approval={approved}"
    );
    assert_ne!(approved, "satisfied");
    assert!(
        !stage
            .apply(f, "caller-policy-only-after-unresolved-link")
            .await
    );
}
#[tokio::test]
async fn activation_requires_original_policy_on_a_settled_caller_receipt() {
    let x = package().await;
    let f = &x.f;
    chain(&x, 0).await;
    let (key, mut root) = original(f).await;
    assert_eq!(
        data(
            &f.admin,
            "SELECT to_jsonb(workspace_effects_settled) FROM awr_team.executions WHERE work_id='a'"
        )
        .await,
        true
    );
    let stage = stage_source(&x, claim(f)).await;
    assert_eq!(projection(f).await["approved"]["status"], "satisfied");
    root.as_object_mut()
        .unwrap()
        .remove("settlement_policy")
        .unwrap();
    receipt(&f.admin, &key, &root).await;
    let approved = projection(f).await["approved"]["status"].clone();
    eprintln!("workspace settled, original policy missing approval={approved}");
    assert_ne!(approved, "satisfied");
    assert!(!stage.apply(f, "missing-original-policy").await);
}

async fn run_snapshot(f: &Fixture, exec: &str) -> Value {
    f.admin.query_one("SELECT jsonb_build_object('version',e.execution_version::text,'state',e.state,
    'client',e.executor_client_id,'workstream',e.workstream_id,'blocked',w.recovery_blocked,
    'cancel',e.cancel_requested,'claim',c.state,'lease',c.lease_version::text,'receipts',
    (SELECT count(*) FROM awr_team.execution_receipts WHERE execution_id=e.id),'resources',
    (SELECT jsonb_agg(state ORDER BY id) FROM awr_team.resource_reservations WHERE execution_id=e.id))
    FROM awr_team.executions e JOIN awr_team.work_runtime w ON w.work_id=e.work_id JOIN awr_team.claims c ON c.id=e.claim_id WHERE e.id=$1",&[&exec]).await.unwrap().get(0)
}

async fn bind_versions(
    f: &Fixture,
    exec: &str,
    session: i64,
    version: i64,
    fence: i64,
    lease: i64,
) {
    let db = &f.admin;
    assert_eq!(
        db.execute(
            "UPDATE awr_team.sessions SET session_version=$1 WHERE id='session-a'",
            &[&session]
        )
        .await
        .unwrap(),
        1
    );
    assert_eq!(db.execute("UPDATE awr_team.executions SET execution_version=$2,fence=$3,admission_lease_version=$4 WHERE id=$1",&[&exec,&version,&fence,&lease]).await.unwrap(),1);
    assert_eq!(
        db.execute(
            "UPDATE awr_team.work_runtime SET last_fence=$1 WHERE work_id='a'",
            &[&fence]
        )
        .await
        .unwrap(),
        1
    );
    assert_eq!(
        db.execute(
            "UPDATE awr_team.claims SET fence=$1,lease_version=$2 WHERE id=$3",
            &[&fence, &lease, &f.selection.claim_id]
        )
        .await
        .unwrap(),
        1
    );
    assert_eq!(db.execute("UPDATE awr_team.resource_reservations SET fence=$2,lease_generation=$3 WHERE execution_id=$1",&[&exec,&fence,&lease]).await.unwrap(),1);
}
#[tokio::test]
async fn report_version_matrix_and_largest_valid_settlement() {
    let x = package().await;
    let f = &x.f;
    let example = original(f).await.1;
    let exec = running(f).await;
    let mut request = json!({"execution_id":exec,"expected_session_version":"1","expected_execution_version":"2","outcome":"succeeded","output_digest":example["output_digest"],"workspace_settlement":example["workspace_settlement"],"observed_paths":example["observed_paths"],"note":"Verified the output against its workspace."});
    let paths = [
        "/expected_session_version",
        "/expected_execution_version",
        "/workspace_settlement/expected_fence",
        "/workspace_settlement/expected_lease_version",
    ];
    let baseline = run_snapshot(f, &exec).await;
    for pointer in paths {
        for wrong in ["0", "01", "+1", "1 ", "1.0", ""] {
            let mut invalid = request.clone();
            *invalid.pointer_mut(pointer).unwrap() = json!(wrong);
            let response = submit(f, "execution.report", "terminal-result", invalid).await;
            assert!(response.is_err(), "{pointer} accepted {wrong:?}");
            assert_eq!(run_snapshot(f, &exec).await, baseline);
        }
    }
    for k in 0..=4 {
        let mut stored = [LIMIT; 4];
        if k < 4 {
            stored[k] += 1;
        }
        bind_versions(f, &exec, stored[0], stored[1], stored[2], stored[3]).await;
        for (p, n) in paths.iter().zip(stored) {
            *request.pointer_mut(p).unwrap() = json!(n.to_string());
        }
        let before = run_snapshot(f, &exec).await;
        let result = submit(f, "execution.report", "terminal-result", request.clone()).await;
        let after = run_snapshot(f, &exec).await;
        eprintln!(
            "report [session,execution,fence,lease]={stored:?} result={} changed={}",
            label(&result),
            before != after
        );
        if k < 4 {
            assert!(result.is_err());
            assert_eq!(before, after);
        } else {
            assert_eq!(result.unwrap()["effects_settled"], true);
            assert_eq!(after["version"], (LIMIT + 1).to_string());
            assert_eq!(after["receipts"], 1);
        }
    }
    let saved: Value = f
        .admin
        .query_one(
            "SELECT payload_json FROM awr_team.execution_receipts WHERE execution_id=$1",
            &[&exec],
        )
        .await
        .unwrap()
        .get(0);
    for field in [
        "session_version",
        "execution_version",
        "fence",
        "admission_lease_version",
    ] {
        assert_eq!(saved[field], LIMIT.to_string());
    }
    let release = json!({"claim_id":f.selection.claim_id,"expected_lease_version":LIMIT.to_string(),"expected_fence":LIMIT.to_string(),"expected_session_version":LIMIT.to_string()});
    let stage = stage_source(&x, release).await;
    assert!(stage.apply(f, "maximum-receipt-coordinates").await);
}

#[tokio::test]
async fn settled_and_reconciled_reads_reject_noncanonical_version_coordinates() {
    for depth in [None, Some(1)] {
        let x = package().await;
        let f = &x.f;
        if let Some(d) = depth {
            chain(&x, d).await;
        }
        let (key, root) = original(f).await;
        assert_eq!(projection(f).await["approved"]["status"], "satisfied");
        for path in [
            "/session_version",
            "/execution_version",
            "/fence",
            "/admission_lease_version",
            "/workspace_settlement/expected_lease_version",
            "/workspace_settlement/expected_fence",
        ] {
            for wrong in ["0", "01", "1000000000000000000"] {
                let mut changed = root.clone();
                *changed.pointer_mut(path).unwrap() = json!(wrong);
                receipt(&f.admin, &key, &changed).await;
                assert_ne!(
                    projection(f).await["approved"]["status"],
                    "satisfied",
                    "{depth:?} {path}={wrong}"
                );
            }
        }
        receipt(&f.admin, &key, &root).await;
        assert_eq!(projection(f).await["approved"]["status"], "satisfied");
        eprintln!(
            "receipt domain reconciliation depth={depth:?} rejected 18 invalid values and restored approval"
        );
    }
}

async fn legacy(f: &Fixture, version: i64) -> String {
    authorize_reconciliation(f).await;
    let exec = running(f).await;
    assert_eq!(f.admin.execute("UPDATE awr_team.executions SET executor_client_id=NULL,ownership_version=NULL,workstream_id=NULL,execution_version=$2 WHERE id=$1",&[&exec,&version]).await.unwrap(),1);
    exec
}
async fn attribute(f: &mut Fixture, exec: &str) -> PgResult<Value> {
    let entry = ExecutionAttributionEntry {
        execution_id: exec.into(),
        executor_client_id: "cli-a".into(),
    };
    let proposed = ExecutionAttributionPlan {
        tenant_id: TENANT.into(),
        project_id: PROJECT.into(),
        protocol_version: 1,
        attributions: vec![entry],
    };
    let preview = OperatorExecutionAttribution::preview(&mut f.admin, &proposed).await?;
    assert_eq!(preview["actionable"][0]["id"], exec);
    OperatorExecutionAttribution::apply(
        &mut f.admin,
        &proposed,
        "attribute-legacy",
        &id(&preview["state_digest"]),
        &id(&preview["plan_digest"]),
    )
    .await
}
async fn hold(f: &mut Fixture) -> PgResult<Value> {
    let before = OperatorQuarantine::preview(&mut f.admin, TENANT, PROJECT, "release").await?;
    OperatorQuarantine::apply(
        &mut f.admin,
        TENANT,
        PROJECT,
        "record-hold",
        &id(&before["state_digest"]),
        &id(&before["plan_digest"]),
        "release",
    )
    .await
}

#[tokio::test]
async fn operator_refusals_at_limit_preserve_all_state() {
    for version in [LIMIT, LIMIT + 1] {
        let mut x = package().await;
        let f = &mut x.f;
        let exec = legacy(f, version).await;
        let before = run_snapshot(f, &exec).await;
        let a = attribute(f, &exec).await;
        assert_eq!(before, run_snapshot(f, &exec).await);
        let h = hold(f).await;
        assert_eq!(before, run_snapshot(f, &exec).await);
        eprintln!(
            "nonterminal version={version} attribute={} quarantine={} unchanged=true",
            label(&a),
            label(&h)
        );
        assert!(a.is_err() && h.is_err());
    }
}
#[tokio::test]
async fn legacy_paths_that_leave_one_final_receipt() {
    for with_hold in [false, true] {
        let mut x = package().await;
        let f = &mut x.f;
        let exec = legacy(f, if with_hold { LIMIT - 2 } else { LIMIT - 1 }).await;
        if with_hold {
            hold(f).await.unwrap();
        }
        attribute(f, &exec).await.unwrap();
        let before = run_snapshot(f, &exec).await;
        assert_eq!(before["version"], LIMIT.to_string());
        assert!(reconcile(f, &exec, false, "retain-pending").await.is_err());
        assert_eq!(before, run_snapshot(f, &exec).await);
        let done = reconcile(f, &exec, true, "settle-at-limit").await.unwrap();
        assert_eq!(done["state"], "succeeded");
        let saved = run_snapshot(f, &exec).await;
        assert_eq!(saved["version"], (LIMIT + 1).to_string());
        assert_eq!(saved["blocked"], false);
        eprintln!(
            "quarantine={with_hold} successful final receipt at {LIMIT} state={}",
            saved["state"]
        );
    }
}
#[tokio::test]
async fn quarantine_must_leave_room_for_required_attribution_then_reconciliation() {
    let mut x = package().await;
    let f = &mut x.f;
    let exec = legacy(f, LIMIT - 1).await;
    let before = run_snapshot(f, &exec).await;
    let outcome = hold(f).await;
    let after = run_snapshot(f, &exec).await;
    if outcome.is_err() {
        assert_eq!(before, after);
        return;
    }
    let set = attribute(f, &exec).await;
    let settle = reconcile(f, &exec, true, "try-final-reconciliation").await;
    let last = run_snapshot(f, &exec).await;
    eprintln!(
        "before={} quarantine={} held={after} attribute={} reconcile={} final={last}",
        before["version"],
        label(&outcome),
        label(&set),
        label(&settle)
    );
    assert!(settle.is_ok() && last["state"] == "succeeded" && last["blocked"] == false);
}

#[tokio::test]
async fn contradictory_outcomes_in_one_inspection_have_no_order() {
    let x = package().await;
    let f = &x.f;
    let (i, _) = sent(f).await;
    let DeliveryRecord::IntegrationObservation(mut rejected) = f.observation(&i, Rejected) else {
        unreachable!()
    };
    rejected.external_reference = "fixture://different-observer/second".into();
    let facts = f
        .ingest_records(
            "two-outcomes",
            vec![
                f.observation(&i, Applied),
                DeliveryRecord::IntegrationObservation(rejected),
            ],
        )
        .await;
    assert_eq!(facts.len(), 2);
    let event = event(f, "two-outcomes").await;
    assert_eq!(event["state"], "applied");
    let result = confirm(f, &i, &facts[0], "record-one-outcome").await;
    let guards = f.guards().await;
    let credit = merged(f).await;
    let finish = x.try_finalize("finalize-conflicting-batch").await;
    eprintln!(
        "one request one applied generation={} outcomes=[applied,rejected] confirm={} guards={guards} merged={credit} finalize={}",
        event["generation"],
        label(&result),
        label(&finish)
    );
    assert!(result.is_err() && guards == 1 && !credit && finish.is_err());
}

#[tokio::test]
async fn caller_admission_and_terminal_declaration_share_version_domain() {
    let mut mismatches = Vec::new();
    for field in ["session", "fence", "lease"] {
        let x = package().await;
        let f = &x.f;
        let example = original(f).await.1;
        let mut input = claim(f);
        input["expected_session_version"] = json!("1");
        // Seed the last in-domain value, then use an ordinary command to advance it.
        let advanced = match field {
            "session" => {
                change(&f.admin,"UPDATE awr_team.sessions SET session_version=999999999999999999 WHERE id='session-a'").await;
                let context = prepare(&f.reads, A, "a").await;
                submit(f,"session.checkpoint","checkpoint-boundary",json!({"expected_session_version":LIMIT.to_string(),"context_hash":context["data"]["context_hash"],"next_action":"Record the workspace result.","open_loops":[]})).await
            }
            "fence" => {
                submit(f, "claim.release", "release-at-boundary", claim(f))
                    .await
                    .unwrap();
                change(&f.admin,"UPDATE awr_team.work_runtime SET last_fence=999999999999999999 WHERE work_id='a'").await;
                submit(
                    f,
                    "claim.acquire",
                    "acquire-boundary",
                    json!({"ttl_seconds":600}),
                )
                .await
            }
            _ => {
                change(&f.admin,"UPDATE awr_team.claims SET lease_version=999999999999999999 WHERE work_id='a' AND state='active'").await;
                let mut renewal = claim(f);
                renewal["ttl_seconds"] = json!(600);
                renewal["expected_lease_version"] = json!(LIMIT.to_string());
                submit(f, "claim.renew", "renew-boundary", renewal).await
            }
        };
        let Ok(next) = advanced else {
            eprintln!("coordinate={field} advance={}", label(&advanced));
            continue;
        };
        if field == "session" {
            input["expected_session_version"] = next["session_version"].clone();
        } else {
            input["claim_id"] = next["claim_id"].clone();
            input["expected_fence"] = next["fence"].clone();
            input["expected_lease_version"] = next["lease_version"].clone();
        }
        let sess = id(&input["expected_session_version"]);
        let lease = id(&input["expected_lease_version"]);
        let fence = id(&input["expected_fence"]);
        assert_eq!(
            match field {
                "session" => &sess,
                "fence" => &fence,
                _ => &lease,
            },
            &(LIMIT + 1).to_string()
        );
        let new_claim = input["claim_id"].clone();
        let mut prep = input.clone();
        prep["input_digest"] = json!(integration_fixture::INPUT);
        prep["declared_scope"] = json!(["src/api"]);
        let ready = submit(f, "execution.prepare", "prepare-boundary", prep).await;
        if ready.is_err() {
            eprintln!("coordinate={field} preparation={}", label(&ready));
            continue;
        }
        let ready = ready.unwrap();
        let exec = id(&ready["execution_id"]);
        let mut start = input;
        start["execution_id"] = json!(exec);
        start["execution_mode"] = json!("caller_managed");
        start["expected_execution_version"] = ready["execution_version"].clone();
        let admitted = submit(f, "execution.start", "start-boundary", start).await;
        if admitted.is_err() {
            eprintln!("coordinate={field} start={}", label(&admitted));
            continue;
        }
        let started = admitted.unwrap();
        assert_eq!(started["state"], "running");
        let mut end = json!({"expected_session_version":sess.to_string(),"execution_id":exec,
            "expected_execution_version":started["execution_version"],"outcome":"succeeded",
            "output_digest":example["output_digest"],"observed_paths":example["observed_paths"],
            "workspace_settlement":example["workspace_settlement"],"note":"Completed the workspace check."});
        end["workspace_settlement"]["claim_id"] = new_claim;
        end["workspace_settlement"]["expected_fence"] = json!(fence.to_string());
        end["workspace_settlement"]["expected_lease_version"] = json!(lease.to_string());
        let outcome = submit(f, "execution.report", "report-boundary", end).await;
        let held = run_snapshot(f, &exec).await;
        eprintln!(
            "coordinate={field} value={} prepare=accepted start=running report={} state={} receipts={} resources={}",
            LIMIT + 1,
            label(&outcome),
            held["state"],
            held["receipts"],
            held["resources"]
        );
        if outcome.is_err() && held["state"] == "running" && held["receipts"] == 0 {
            mismatches.push(field);
        }
    }
    assert!(
        mismatches.is_empty(),
        "admitted coordinates incompatible with the required terminal report {mismatches:?}"
    );
}

#[tokio::test]
async fn slot_only_conflict_and_unrelated_reference_control() {
    for shared_slot in [true, false] {
        let f = setup_integration().await;
        let (i, _) = sent(&f).await;
        let prior = record(&f, &i, "prior-result", Applied).await;
        let DeliveryRecord::IntegrationObservation(mut newer) = f.observation(&i, Rejected) else {
            unreachable!()
        };
        newer.request_id = None;
        if !shared_slot {
            newer.external_reference = "fixture://separate-observation".into();
        }
        f.ingest_record("more-recent", DeliveryRecord::IntegrationObservation(newer))
            .await;
        if shared_slot {
            unchanged_conflict(&f, &i, &prior, "shared-no-id").await;
        } else {
            confirm(&f, &i, &prior, "unrelated-no-id").await.unwrap();
            assert!(merged(&f).await && f.guards().await == 0);
        }
    }
}

#[tokio::test]
async fn paired_dispatch_records_require_complete_metadata() {
    let x = package().await;
    let f = &x.f;
    let i = f.integrate().await;
    let mut missing = vec![];
    let original = data(
        &f.admin,
        "SELECT dispatch_receipt_json FROM awr_team.delivery_integration_intents",
    )
    .await;
    for field in [
        "committed_project_revision",
        "state_basis",
        "execution_authorized",
        "source_synchronized",
        "acceptance_ready",
    ] {
        let mut v = original.clone();
        v.as_object_mut().unwrap().remove(field).unwrap();
        for sql in [
            "UPDATE awr_team.delivery_sync_requests SET result_json=$1 WHERE request_id='dispatch'",
            "UPDATE awr_team.delivery_integration_intents SET dispatch_receipt_json=$1",
        ] {
            assert_eq!(f.admin.execute(sql, &[&v]).await.unwrap(), 1);
        }
        let a = inspect(f, &i).await;
        let b = schedule(f).await;
        let credit = merged(f).await;
        eprintln!(
            "both dispatch records lack {field} inspect={} schedule={} merged={credit}",
            label(&a),
            label(&b)
        );
        if a.is_ok() || b.is_ok() || credit {
            missing.push(field);
        }
    }
    let result = x.try_finalize("finish-incomplete-pair").await;
    eprintln!(
        "completion without acceptance_ready in either copy={}",
        label(&result)
    );
    assert!(
        missing.is_empty() && result.is_err(),
        "missing required fields accepted {missing:?}"
    );
}

#[tokio::test]
async fn replay_by_event_cannot_journal_a_different_receipt() {
    let f = setup_integration().await;
    let reservation = ReserveDeliveryInspection {
        request_id: "reserve-delivery".into(),
        read_set: f.set.clone(),
        connector_id: "git".into(),
        connector_version: "1".into(),
        candidate_digest: f.request.candidate_digest.clone(),
        lease_seconds: 60,
    };
    let ticket = f
        .store
        .reserve_inspection(TENANT, PROJECT, WORKER, reservation)
        .await
        .unwrap();
    let mut request = IngestDeliveryFacts {
        request_id: "record-delivery".into(),
        read_set: f.set.clone(),
        connector_id: "git".into(),
        inspection_id: id(&ticket["data"]["inspection_id"]),
        event_id: "package-arrived".into(),
        records: vec![DeliveryEnvelope {
            protocol: DELIVERY_PROTOCOL.into(),
            protocol_version: DELIVERY_PROTOCOL_VERSION,
            record: outside(&f),
        }],
    };
    let first = f
        .store
        .ingest_facts(TENANT, PROJECT, WORKER, request.clone())
        .await
        .unwrap();
    let saved = &first["data"]["observation_receipt"];
    request.request_id = "same-event".into();
    let ok = f
        .store
        .ingest_facts(TENANT, PROJECT, WORKER, request.clone())
        .await
        .unwrap();
    assert_eq!(&ok["data"]["observation_receipt"], saved);
    let mut propagated = Vec::new();
    for (field, value) in [
        ("event_id", json!("different-event")),
        ("input_digest", json!("0".repeat(64))),
        ("fact_ids", json!([])),
        ("recorded_at_unix_ms", json!(0)),
        ("fact_source", json!("operator_recorded")),
    ] {
        let mut incomplete = saved.clone();
        incomplete[field] = value;
        replace_event(&f, "package-arrived", &incomplete).await;
        assert!(!neutral_has(&f, &id(&saved["fact_ids"][0])).await);
        request.request_id = format!("repeat-{field}");
        let repeated = f
            .store
            .ingest_facts(TENANT, PROJECT, WORKER, request.clone())
            .await;
        let row=f.admin.query_opt("SELECT result_json#>'{data,observation_receipt}' FROM awr_team.delivery_sync_requests WHERE request_id=$1",&[&request.request_id]).await.unwrap();
        let journal = row.map(|r| r.get::<_, Value>(0));
        let copied = journal.as_ref() == Some(&incomplete);
        eprintln!(
            "event replay field={field} neutral_current=false returned={} copied_invalid_value={copied}",
            label(&repeated)
        );
        if copied || (repeated.is_ok() && journal.as_ref() != Some(saved)) {
            propagated.push(field);
        }
    }
    assert!(
        propagated.is_empty(),
        "new receipts carried inconsistent fields {propagated:?}"
    );
}

#[tokio::test]
async fn each_persisted_confirmation_outcome_has_one_matching_state() {
    let states = ["dispatched", "unknown", "rejected", "confirmed"];
    for (k, outcome) in [Pending, Unknown, Rejected, Applied]
        .into_iter()
        .enumerate()
    {
        let f = setup_integration().await;
        let (i, _) = sent(&f).await;
        let fact = record(&f, &i, "observed", outcome).await;
        let r = confirm(&f, &i, &fact, "record-outcome").await.unwrap();
        let control = states[k];
        assert_eq!(r["data"]["state"], control);
        assert_eq!(f.guards().await, if k < 2 { 1 } else { 0 });
        for variant in states {
            change(
                &f.admin,
                &format!("UPDATE awr_team.delivery_integration_intents SET state='{variant}'"),
            )
            .await;
            let detail = inspect(&f, &i).await;
            let queue = schedule(&f).await;
            let valid = variant == control;
            assert_eq!(
                (detail.is_ok(), queue.is_ok()),
                (valid, valid),
                "{control} stored as {variant}"
            );
            assert_eq!(merged(&f).await, valid && control == "confirmed");
        }
        eprintln!("outcome={k} matched {control} and rejected all three alternatives");
    }
}

#[tokio::test]
async fn rewritten_result_keeps_the_real_batch_receipt_requirement() {
    let f = integration_fixture::setup_content_integration().await;
    let (i, _) = sent(&f).await;
    let facts = f.ingest_records("rewrite", f.rewritten_records(&i)).await;
    let receipt = event(&f, "rewrite").await;
    assert_eq!(facts.len(), 2);
    let mut single = receipt.clone();
    single["fact_ids"] = json!([facts[0]]);
    replace_event(&f, "rewrite", &single).await;
    let prior = state(&f).await;
    assert!(confirm(&f, &i, &facts[0], "verify-rewrite").await.is_err());
    assert_eq!(prior, state(&f).await);
    replace_event(&f, "rewrite", &receipt).await;
    confirm(&f, &i, &facts[0], "verify-rewrite").await.unwrap();
    assert!(merged(&f).await);
    replace_event(&f, "rewrite", &json!({})).await;
    assert!(!merged(&f).await);
    replace_event(&f, "rewrite", &receipt).await;
    assert!(merged(&f).await);
}

#[tokio::test]
async fn older_refusal_cannot_open_a_new_dispatch_after_a_shared_slot_application() {
    let f = setup_integration().await;
    let (intent, _) = sent(&f).await;
    let prior = record(&f, &intent, "first-refusal", Rejected).await;
    let DeliveryRecord::IntegrationObservation(mut update) =
        f.observation("next-application", Applied)
    else {
        unreachable!()
    };
    update.external_reference = match f.observation(&intent, Rejected) {
        DeliveryRecord::IntegrationObservation(item) => item.external_reference,
        _ => unreachable!(),
    };
    let head = f
        .ingest_record(
            "application-on-existing-slot",
            DeliveryRecord::IntegrationObservation(update),
        )
        .await;
    let comparison = f.admin.query_one(
        "SELECT a.slot=b.slot, i.generation < h.generation, a.envelope_json#>>'{record,data,request_id}' <> b.envelope_json#>>'{record,data,request_id}'
         FROM awr_team.delivery_facts a
         JOIN awr_team.delivery_inbox e ON e.id=a.inbox_id
         JOIN awr_team.delivery_inspections i ON i.id=e.inspection_id
         JOIN awr_team.delivery_fact_heads h ON h.connector_id=i.connector_id AND h.slot=a.slot
         JOIN awr_team.delivery_facts b ON b.id=h.fact_id
         WHERE a.id=$1 AND b.id=$2", &[&prior,&head]).await.unwrap();
    assert!((0..3).all(|k| comparison.get::<_, bool>(k)));
    let decision = confirm(&f, &intent, &prior, "record-earlier-refusal").await;
    let after = state(&f).await;
    let mut renewed = f.request.clone();
    renewed.request_id = "prepare-following-effect".into();
    let reservation = f
        .store
        .prepare_integration(TENANT, PROJECT, SUPERVISOR, renewed)
        .await;
    let mut permitted = false;
    if let Ok(new_intent) = &reservation {
        let key = id(&new_intent["data"]["integration_id"]);
        let claim = f
            .store
            .lease_integration(
                TENANT,
                PROJECT,
                WORKER,
                f.lease_request("following-worker", &key),
            )
            .await
            .unwrap();
        let dispatch = first_dispatch(
            &f,
            &key,
            &id(&claim["data"]["lease_id"]),
            "send-following-effect",
        )
        .await
        .unwrap();
        if let Some(permit) = &dispatch.permit {
            permitted = f
                .store
                .recheck_integration(TENANT, PROJECT, WORKER, permit)
                .await
                .is_ok();
        }
    }
    eprintln!(
        "same slot, different requests, rejected then applied decision={} state={} guards={} next_prepare={} next_permit_rechecked={permitted}",
        label(&decision),
        after["state"],
        after["guards"],
        label(&reservation)
    );
    assert!(
        matches!(decision, Err(PgError::PreconditionsChanged))
            && after["guards"] == 1
            && !permitted
    );
}

#[tokio::test]
async fn consistent_newer_application_and_late_superseded_event_preserve_confirmation() {
    let x = package().await;
    let f = &x.f;
    let (intent, _) = sent(f).await;
    let first = record(f, &intent, "first-success", Applied).await;
    let ticket = f
        .store
        .reserve_inspection(
            TENANT,
            PROJECT,
            WORKER,
            ReserveDeliveryInspection {
                request_id: "inspect-retry".into(),
                read_set: f.set.clone(),
                connector_id: "git".into(),
                connector_version: "1".into(),
                candidate_digest: f.request.candidate_digest.clone(),
                lease_seconds: 60,
            },
        )
        .await
        .unwrap();
    let latest = record(f, &intent, "same-success", Applied).await;
    let late = f
        .store
        .ingest_facts(
            TENANT,
            PROJECT,
            WORKER,
            IngestDeliveryFacts {
                request_id: "late-inspection-result".into(),
                read_set: f.set.clone(),
                connector_id: "git".into(),
                inspection_id: id(&ticket["data"]["inspection_id"]),
                event_id: "late-event".into(),
                records: vec![DeliveryEnvelope {
                    protocol: DELIVERY_PROTOCOL.into(),
                    protocol_version: DELIVERY_PROTOCOL_VERSION,
                    record: f.observation(&intent, Rejected),
                }],
            },
        )
        .await
        .unwrap();
    assert_eq!(late["data"]["observation_receipt"]["state"], "superseded");
    assert!(neutral_has(f, &latest).await);
    let accepted = confirm(f, &intent, &first, "complete-original")
        .await
        .unwrap();
    let after = state(f).await;
    assert_eq!(accepted["data"]["state"], "confirmed");
    assert_eq!(after["fact"], first);
    assert_eq!(after["guards"], 0);
    assert!(merged(f).await);
    x.try_finalize("finish-after-late-event").await.unwrap();
    eprintln!(
        "applied, superseded rejection, applied again, original confirmed with one completion"
    );
    assert_eq!(
        data(
            &f.admin,
            "SELECT to_jsonb(count(*)) FROM awr_team.completion_receipts"
        )
        .await,
        1
    );
}
