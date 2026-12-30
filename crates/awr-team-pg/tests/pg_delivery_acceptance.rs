#![cfg(feature = "pg-tests")]
//! Actual source/command/publication regressions; no native or repository-effect credit.
mod common;
#[path = "fixtures/workstream_access.rs"]
mod fixture;
#[path = "fixtures/delivery_integration.rs"]
mod integration_fixture;

#[path = "fixtures/delivery_acceptance.rs"]
mod acceptance_fixture;
use acceptance_fixture::*;
use awr_team_pg::*;
use fixture::*;
use integration_fixture::*;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

fn baseline_transition() -> Value {
    json!({
        "kind":"caller_asserted_git_baseline_v1",
        "operation":"merge_no_ff",
        "workspace_before_revision":{
            "resource":"local-repository:delivery-regression","format":"git_sha1","value":"1".repeat(40)
        },
        "imported_revision":{
            "resource":"local-repository:delivery-regression","format":"git_sha1","value":"2".repeat(40)
        },
        "workspace_after_revision":{
            "resource":"local-repository:delivery-regression","format":"git_sha1","value":"3".repeat(40)
        },
        "contribution_paths":["src/api/result.json"]
    })
}

async fn put_baseline_transition(
    admin: &tokio_postgres::Client,
    transition: Value,
) -> (String, Value) {
    let row = admin
        .query_one(
            "SELECT id,payload_json FROM awr_team.execution_receipts
             WHERE receipt_kind='caller_asserted' ORDER BY created_at,id LIMIT 1",
            &[],
        )
        .await
        .unwrap();
    let id: String = row.get(0);
    let mut payload: Value = row.get(1);
    payload["baseline_transition"] = transition;
    payload["baseline_transition_provenance"] =
        json!({"origin":"caller_asserted","purpose":"provenance_only"});
    let digest = awr_team::request_hash(&payload).unwrap();
    admin
        .execute(
            "UPDATE awr_team.execution_receipts SET payload_json=$1,digest=$2 WHERE id=$3",
            &[&payload, &digest, &id],
        )
        .await
        .unwrap();
    (id, payload)
}

async fn reconcile_fixture_execution(f: &SourceFixture, key: &str) -> Value {
    f.f.admin
        .batch_execute(
            "UPDATE awr_team.actors SET kind='human' WHERE id='supervisor';
        UPDATE awr_team.project_memberships SET role='admin',business_roles=NULL
        WHERE actor_id='supervisor';
        UPDATE awr_team.workstream_grants SET can_manage=true,can_reconcile_execution=true
        WHERE client_id='cli-supervisor'",
        )
        .await
        .unwrap();
    let row =
        f.f.admin
            .query_one(
                "SELECT id,execution_version,input_digest,result_digest,
        environment_digest,observed_paths_json FROM awr_team.executions WHERE work_id='a'",
                &[],
            )
            .await
            .unwrap();
    let execution_id: String = row.get(0);
    let execution_version: i64 = row.get(1);
    let input_digest: String = row.get::<_, Option<String>>(2).unwrap();
    let output_digest: String = row.get::<_, Option<String>>(3).unwrap();
    let environment_digest: String = row.get::<_, Option<String>>(4).unwrap();
    let observed_paths: Value = row.get::<_, Option<Value>>(5).unwrap();
    let receipt_id: String =
        f.f.admin
            .query_one(
                "SELECT id FROM awr_team.execution_receipts
        WHERE execution_id=$1 ORDER BY created_at DESC,id DESC LIMIT 1",
                &[&execution_id],
            )
            .await
            .unwrap()
            .get(0);
    let prepared = prepare(&f.f.reads, SUPERVISOR, "a").await;
    f.f.reads
        .commands()
        .execute(
            TENANT,
            PROJECT,
            SUPERVISOR,
            command(
                &prepared,
                key,
                "execution.reconcile",
                json!({
                    "session_id":"session-supervisor",
                    "expected_session_version":"1",
                    "execution_id":execution_id,
                    "expected_execution_version":execution_version.to_string(),
                    "expected_work_version":prepared["data"]["runtime"]["work_version"],
                    "reviewed_receipt_id":receipt_id,
                    "clear_recovery_block":true,
                    "facts":{
                        "outcome":"succeeded",
                        "input_digest":input_digest,
                        "output_digest":output_digest,
                        "environment_digest":environment_digest,
                        "observed_paths":observed_paths,
                        "note":"Authorized reconciliation preserved caller provenance.",
                        "executor_stopped":true
                    }
                }),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone()
}

#[tokio::test]
async fn actual_acceptance_atomically_schedules_receipt_backed_source_sync_without_observers() {
    for simulated in [false, true] {
        let f = SourceFixture::new(simulated).await;
        let before = std::fs::read(f.root.0.join("ledger.yaml")).unwrap();
        // The confirmed integration comes first; its observations are the only inbox rows.
        f.f.integrate().await;
        let observed: i64 =
            f.f.admin
                .query_one("SELECT count(*) FROM awr_team.delivery_inbox", &[])
                .await
                .unwrap()
                .get(0);
        let completed = f.finalize("domain-acceptance").await;
        let queue = f.queue().await;
        let rows = queue["intents"].as_array().unwrap();
        assert_eq!(
            rows.len(),
            2,
            "Actual acceptance must schedule refresh and source without an external event"
        );
        assert!(rows.iter().all(|i| i["origin"] == "domain_acceptance"
            && i["completion_receipt_id"] == completed["receipt_id"]
            && i["binding_current"] == true
            && i["connector_id"].is_null()));
        assert_eq!(std::fs::read(f.root.0.join("ledger.yaml")).unwrap(), before);
        assert_eq!(
            f.f.admin
                .query_one("SELECT count(*) FROM awr_team.delivery_inbox", &[])
                .await
                .unwrap()
                .get::<_, i64>(0),
            observed,
            "Finalization itself records no external event"
        );
    }
}

#[tokio::test]
async fn concurrent_exact_finalization_replays_one_receipt_and_one_domain_queue() {
    let f = SourceFixture::new(true).await;
    f.f.integrate().await;
    let p = prepare(&f.f.reads, SUPERVISOR, "a").await;
    let request = command(
        &p,
        "concurrent-finalize",
        "delivery.finalize",
        json!({"session_id":"session-supervisor","expected_session_version":"1",
            "evidence_id":f.f.evidence["evidence_id"],"context_complete":true}),
    );
    let commands = f.f.reads.commands();
    let (left, right) = tokio::join!(
        commands.execute(TENANT, PROJECT, SUPERVISOR, request.clone()),
        commands.execute(TENANT, PROJECT, SUPERVISOR, request)
    );
    let left = left.unwrap();
    let right = right.unwrap();
    assert_eq!(left["receipt"]["data"], right["receipt"]["data"]);
    assert_eq!(f.queue().await["intents"].as_array().unwrap().len(), 2);
    for (table, count) in [
        ("completion_receipts", 1),
        ("delivery_notifications", 1),
        ("delivery_sync_intents", 2),
    ] {
        // The integration's own observations schedule intents of another origin.
        let scope = if table == "completion_receipts" {
            ""
        } else {
            " WHERE origin='domain_acceptance'"
        };
        assert_eq!(
            f.f.admin
                .query_one(
                    &format!("SELECT count(*) FROM awr_team.{table}{scope}"),
                    &[]
                )
                .await
                .unwrap()
                .get::<_, i64>(0),
            count
        );
    }
}

#[tokio::test]
async fn direct_completion_validates_original_transition_without_upgrading_provenance() {
    let f = SourceFixture::new(false).await;
    let (caller_receipt_id, caller_payload) =
        put_baseline_transition(&f.f.admin, baseline_transition()).await;
    f.f.check(
        "transition-provider-check",
        awr_team::delivery::VerificationOutcome::Passed,
    )
    .await;
    let completed = f.finalize("transition-direct-finalize").await;
    let binding = &completed["caller_execution_binding"];
    assert_eq!(binding["caller_receipt_id"], caller_receipt_id);
    assert_eq!(binding["artifact_verified"], true);
    assert_eq!(
        binding["baseline_transition_provenance"],
        json!({"origin":"caller_asserted","purpose":"provenance_only"})
    );
    assert!(binding.get("baseline_transition").is_none());
    assert!(completed.get("baseline_transition").is_none());
    assert_eq!(completed["approval_basis"], "agent_review");
    assert_eq!(completed["human_approval"], false);
    assert_eq!(
        completed["execution_basis"],
        "caller_asserted_workspace_settled"
    );
    assert_eq!(caller_payload["baseline_transition"], baseline_transition());
    assert_eq!(
        f.f.admin
            .query_one(
                "SELECT trust_basis FROM awr_team.evidence WHERE id=$1",
                &[&f.f.evidence["evidence_id"].as_str().unwrap()],
            )
            .await
            .unwrap()
            .get::<_, String>(0),
        "caller_asserted"
    );
}

#[tokio::test]
async fn reconciled_completion_reads_original_transition_and_keeps_reconcile_receipt_compact() {
    let f = SourceFixture::new(false).await;
    let (caller_receipt_id, _) = put_baseline_transition(&f.f.admin, baseline_transition()).await;
    let reconciled = reconcile_fixture_execution(&f, "transition-reconcile").await;
    assert_eq!(reconciled["receipt_kind"], "reconcile");
    let reconcile_payload: Value =
        f.f.admin
            .query_one(
                "SELECT payload_json FROM awr_team.execution_receipts WHERE id=$1",
                &[&reconciled["receipt_id"].as_str().unwrap()],
            )
            .await
            .unwrap()
            .get(0);
    assert!(reconcile_payload.get("baseline_transition").is_none());
    assert!(
        reconcile_payload
            .get("baseline_transition_provenance")
            .is_none()
    );
    let completed = f.finalize("transition-reconciled-finalize").await;
    let binding = &completed["caller_execution_binding"];
    assert_eq!(binding["caller_receipt_id"], caller_receipt_id);
    assert_eq!(binding["reconcile_receipt_id"], reconciled["receipt_id"]);
    assert_eq!(binding["execution_basis"], "caller_asserted_reconciled");
    assert_eq!(
        binding["baseline_transition_provenance"],
        json!({"origin":"caller_asserted","purpose":"provenance_only"})
    );
    assert!(binding.get("baseline_transition").is_none());
}

#[tokio::test]
async fn completion_rejects_transition_tampering_and_malformed_original_metadata() {
    for case in ["digest-tamper", "malformed-direct", "malformed-reconciled"] {
        let f = SourceFixture::new(false).await;
        let (caller_receipt_id, mut caller_payload) =
            put_baseline_transition(&f.f.admin, baseline_transition()).await;
        if case == "malformed-reconciled" {
            reconcile_fixture_execution(&f, "reconcile-before-malformed").await;
        }
        caller_payload["baseline_transition"]["contribution_paths"] = json!(["src/api/../outside"]);
        if case == "digest-tamper" {
            f.f.admin
                .execute(
                    "UPDATE awr_team.execution_receipts SET payload_json=$1 WHERE id=$2",
                    &[&caller_payload, &caller_receipt_id],
                )
                .await
                .unwrap();
        } else {
            let digest = awr_team::request_hash(&caller_payload).unwrap();
            f.f.admin
                .execute(
                    "UPDATE awr_team.execution_receipts SET payload_json=$1,digest=$2 WHERE id=$3",
                    &[&caller_payload, &digest, &caller_receipt_id],
                )
                .await
                .unwrap();
        }
        assert!(
            matches!(f.try_finalize(case).await, Err(PgError::EvidenceInvalid)),
            "{case}"
        );
        f.assert_no_completion().await;
    }
}

#[tokio::test]
async fn failed_domain_enqueue_rolls_back_actual_acceptance_and_all_queue_records() {
    let f = SourceFixture::new(false).await;
    f.f.integrate().await;
    let before = std::fs::read(f.root.0.join("ledger.yaml")).unwrap();
    f.f.admin
        .batch_execute(
            "CREATE FUNCTION awr_team.reject_domain_queue() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN RAISE EXCEPTION 'Synthetic domain queue transaction failure'; END $$;
        CREATE TRIGGER reject_domain_queue BEFORE INSERT ON awr_team.delivery_sync_intents
        FOR EACH ROW EXECUTE FUNCTION awr_team.reject_domain_queue()",
        )
        .await
        .unwrap();
    assert!(matches!(
        f.try_finalize("failed-queue").await,
        Err(PgError::Db(_))
    ));
    f.assert_no_completion().await;
    assert_eq!(std::fs::read(f.root.0.join("ledger.yaml")).unwrap(), before);
    f.f.admin
        .batch_execute("DROP TRIGGER reject_domain_queue ON awr_team.delivery_sync_intents")
        .await
        .unwrap();
    assert_eq!(
        f.finalize("recovered-queue").await["source_sync"]["state"],
        "queued"
    );
}

#[tokio::test]
async fn original_domain_receipt_reaches_source_after_reconstruction_and_lost_confirmation() {
    let f = SourceFixture::new(true).await;
    let completed = f.finalize("domain-finalize").await;
    let refresh = f.take("refresh", "refresh").await;
    let rebuilt = DeliverySyncStore::from_config(f.f.config.clone());
    let acknowledged = rebuilt
        .process_sync_intent(TENANT, PROJECT, WORKER, &refresh, 60)
        .await
        .unwrap();
    assert_eq!(acknowledged["data"]["refresh_available"], true);
    assert_eq!(acknowledged["data"]["source_synchronized"], false);
    let lease = f.take("source", "source").await;
    let journal = rebuilt
        .prepare_sync_source(TENANT, PROJECT, WORKER, &lease, 60)
        .await
        .unwrap();
    rebuilt
        .write_sync_source(TENANT, PROJECT, WORKER, &lease)
        .await
        .unwrap();
    let written = std::fs::read(f.root.0.join("ledger.yaml")).unwrap();
    f.f.admin.batch_execute("UPDATE awr_team.delivery_sync_intents SET expires_at=clock_timestamp()-interval '1 second' WHERE kind='source';
        UPDATE awr_team.delivery_source_publications SET expires_at=clock_timestamp()-interval '1 second'").await.unwrap();
    let renewed = f.take("source-reconnected", "source").await;
    assert_ne!(renewed.fence(), lease.fence());
    assert!(matches!(
        rebuilt
            .confirm_sync_source(TENANT, PROJECT, WORKER, &lease)
            .await,
        Err(PgError::StaleFence)
    ));
    let confirmed = rebuilt
        .process_sync_intent(TENANT, PROJECT, WORKER, &renewed, 60)
        .await
        .unwrap();
    assert_eq!(confirmed["data"]["phase"], "confirmed");
    assert_eq!(confirmed["data"]["publication_id"], journal.publication_id);
    assert_eq!(
        confirmed["data"]["confirmation"]["completion_reference"]["receipt_id"],
        completed["receipt_id"]
    );
    assert_eq!(
        std::fs::read(f.root.0.join("ledger.yaml")).unwrap(),
        written
    );
    assert_eq!(
        f.f.admin
            .query_one(
                "SELECT count(*) FROM awr_team.delivery_source_publications",
                &[]
            )
            .await
            .unwrap()
            .get::<_, i64>(0),
        1
    );
    assert_eq!(
        f.queue().await["intents"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|i| i["state"] == "succeeded")
            .count(),
        2
    );
}

#[tokio::test]
async fn only_exact_pending_domain_work_continues_across_unrelated_source_activation() {
    for before_acceptance in [false, true] {
        let f = SourceFixture::new(true).await;
        // The candidate is integrated while its binding is current; an unrelated activation
        // later neither redoes nor invalidates that integration.
        f.f.integrate().await;
        let completed = if before_acceptance {
            f.publish_successor(Some("c")).await;
            f.finalize("after-unrelated-source").await
        } else {
            let completed = f.finalize("before-unrelated-source").await;
            f.publish_successor(Some("c")).await;
            completed
        };
        let current = prepare(&f.f.reads, WORKER, "a").await;
        let queue = f.queue().await;
        assert!(
            queue["intents"]
                .as_array()
                .unwrap()
                .iter()
                .all(|i| i["binding_current"] == true
                    && i["read_set"]["source_snapshot_id"] == current["source_snapshot_id"])
        );
        let selection: String =
            f.f.admin
                .query_one(
                    "SELECT source_snapshot_id FROM awr_team.delivery_selections WHERE work_id='a'",
                    &[],
                )
                .await
                .unwrap()
                .get(0);
        assert_eq!(
            selection, f.f.set.source_snapshot_id,
            "Continuity must not rewrite the original reviewed selection"
        );
        let lease = f.take("continued-source", "source").await;
        let confirmed =
            f.f.store
                .process_sync_intent(TENANT, PROJECT, WORKER, &lease, 60)
                .await
                .unwrap();
        assert_eq!(confirmed["data"]["phase"], "confirmed");
        assert_eq!(
            confirmed["data"]["confirmation"]["completion_reference"]["receipt_id"],
            completed["receipt_id"]
        );
        // The publication was written under the current snapshot while the selection stays on
        // the original one: the observation finds it, calls the delivery current and raises no
        // hint that a source confirmation is missing.
        let observed = delivered_flags(&f).await;
        assert_eq!(observed["publication_phase"], "confirmed");
        assert_eq!(observed["candidate_current"], true);
        assert_eq!(observed["source_synchronized"], true);
        let inbox =
            f.f.reads
                .query(TENANT, PROJECT, SUPERVISOR, query("work.inbox"))
                .await
                .unwrap();
        let item = inbox["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["work_id"] == "a")
            .cloned()
            .unwrap_or(Value::Null);
        assert_ne!(item["guidance"]["code"], "source_publication");
    }
}

async fn assert_review_binding(
    f: &SourceFixture,
    contract_matches_current: bool,
    current_candidate: bool,
) {
    for op in ["review.rounds", "review.rounds.list"] {
        let mut q = query(op);
        q.work_id = Some("a".into());
        let response =
            f.f.reads
                .query(TENANT, PROJECT, SUPERVISOR, q)
                .await
                .unwrap();
        let data = &response["data"];
        assert_eq!(data["total"], 1, "{op}");
        let round = &data["items"][0];
        assert_eq!(round["round_id"], f.f.request.review_round_id, "{op}");
        assert_eq!(round["state"], "approved", "{op}");
        assert_eq!(
            round["contract_matches_current"], contract_matches_current,
            "{op}"
        );
        assert_eq!(round["current_candidate"], current_candidate, "{op}");
    }
}

#[tokio::test]
async fn review_history_preserves_the_decision_but_never_confirms_inconsistent_content() {
    for mutation in [
        "UPDATE awr_team.work_contracts SET contract_json='{}' WHERE work_id='a'",
        r#"UPDATE awr_team.delivery_candidates SET body_json=jsonb_set(body_json,'{binding,candidate_version}','"2"')"#,
        "UPDATE awr_team.evidence SET payload_json=payload_json-'delivery_candidate_digest'",
    ] {
        let f = SourceFixture::new(false).await;
        assert_review_binding(&f, true, true).await;
        f.f.admin.batch_execute(mutation).await.unwrap();
        assert_review_binding(&f, true, false).await;
    }
}

/// What an observer reads about work `a`: the currentness flags of the work observation, the
/// recorded verification checks and publication, and the synchronization flag of the source status.
async fn delivered_flags(f: &SourceFixture) -> Value {
    let mut q = query("work.observe");
    q.work_id = Some("a".into());
    let view =
        f.f.reads
            .query(TENANT, PROJECT, SUPERVISOR, q)
            .await
            .unwrap();
    let c = &view["data"]["collaboration"];
    let status =
        f.f.store
            .source_publication_status(TENANT, PROJECT, WORKER, "a")
            .await
            .unwrap();
    let mut n = query("delivery.neutral.inspect");
    n.work_id = Some("a".into());
    let neutral =
        f.f.reads
            .query(TENANT, PROJECT, SUPERVISOR, n)
            .await
            .unwrap();
    let current_facts = neutral["data"]["facts"]
        .as_array()
        .map(|facts| facts.iter().filter(|fact| fact["current"] == true).count());
    json!({
        "neutral_selected_current": neutral["data"]["selected_current"],
        "neutral_current_facts": current_facts,
        "candidate_current": c["candidate"]["current"],
        "review_current_candidate": c["review"]["current_candidate"],
        "integration_current_binding": c["integration"]["current_binding"],
        "integration_state": c["integration"]["state"],
        "verification_checks": c["verification"].as_array().map(Vec::len),
        "publication_phase": c["publication"]["phase"],
        "source_synchronized": c["source_synchronized"],
        "status_source_synchronized": status["source_synchronized"],
    })
}

#[tokio::test]
async fn reopening_an_integrated_candidate_guides_its_developer_to_a_fresh_execution() {
    let f = Box::pin(SourceFixture::new_with_contract(
        false,
        None,
        &["Keep the published package format compatible with existing consumers."],
    ))
    .await;
    let assert_complete = |prepared: &Value| {
        assert_eq!(
            prepared["data"]["context_complete"], true,
            "Incomplete package context: {}",
            prepared["data"]["completeness_reasons"]
        );
    };
    let completed = Box::pin(f.finalize("deliver-package")).await;
    assert_eq!(
        completed["delivery_candidate_digest"],
        f.f.request.candidate_digest
    );
    let lease = f.take("publish-package", "source").await;
    let publication =
        f.f.store
            .process_sync_intent(TENANT, PROJECT, WORKER, &lease, 60)
            .await
            .unwrap();
    assert_eq!(publication["data"]["phase"], "confirmed");
    let before = delivered_flags(&f).await;
    assert_eq!(before["candidate_current"], true);
    assert_eq!(before["integration_current_binding"], true);
    assert_eq!(before["neutral_selected_current"], true);
    assert!(before["neutral_current_facts"].as_u64().unwrap() > 0);

    let reads = &f.f.reads;
    let commands = reads.commands();
    let session_version = |token: &'static str, id: &'static str| async move {
        let mut inspect = query("session.inspect");
        inspect.session_id = Some(id.into());
        let view = reads.query(TENANT, PROJECT, token, inspect).await.unwrap();
        let session = &view["data"]["items"][0];
        assert_eq!(session["session_id"], id);
        session["session_version"].clone()
    };
    // Declare the client in the original developer session before its lease is retired.
    let mut q = query("work.prepare");
    q.work_id = Some("a".into());
    q.session_id = Some("session-a".into());
    let previous = reads.query(TENANT, PROJECT, A, q.clone()).await.unwrap();
    assert_complete(&previous);
    let old_wait = json!({
        "waiting_on":{"kind":"external_party","name":"Receiving team"},
        "what":"Receipt of the original package",
        "since_unix_ms":1_748_736_000_000_i64,
        "release_condition":"The receiving team acknowledges the package.",
    });
    let checkpoint = command(
        &previous,
        "record-package-delivery",
        "session.checkpoint",
        json!({
            "session_id":"session-a",
            "expected_session_version":session_version(A, "session-a").await,
            "context_hash":previous["data"]["context_hash"],
            "next_action":"Check for requested changes to the delivered package.",
            "open_loops":[],
            "progress":{"phase":"waiting_user","summary":"Waiting for confirmation of receipt.",
                "artifacts":[{"label":"Original package","reference":"src/api/result.json"}],
                "blockers":["Receipt not yet confirmed."],"waits":[old_wait]},
            "client_info":{"product":"Package builder"},
        }),
    );
    let saved = Box::pin(commands.execute(TENANT, PROJECT, A, checkpoint))
        .await
        .unwrap();
    let developer = &saved["receipt"]["data"];
    let mut current_view = query("work.observe");
    current_view.work_id = Some("a".into());
    let recorded = reads
        .query(TENANT, PROJECT, A, current_view.clone())
        .await
        .unwrap();
    assert_eq!(
        recorded["data"]["progress"]["checkpoint_id"],
        developer["checkpoint_id"]
    );
    assert_eq!(
        recorded["data"]["structured_waits"]["items"],
        json!([old_wait])
    );

    // This issuer can finalize deliveries, but initially lacks the supervisor duty.
    let prepared = prepare(reads, SUPERVISOR, "a").await;
    let args = json!({
        "session_id": "session-supervisor",
        "expected_session_version": session_version(SUPERVISOR, "session-supervisor").await,
        "expected_work_version": prepared["data"]["runtime"]["work_version"],
        "expected_completion_id": completed["receipt_id"],
        "reason": "Correct the missing unit in the package report.",
    });
    let denied = command(
        &prepared,
        "deliverer-correction",
        "delivery.reopen",
        args.clone(),
    );
    assert!(matches!(
        Box::pin(commands.execute(TENANT, PROJECT, SUPERVISOR, denied)).await,
        Err(PgError::Forbidden)
    ));
    f.f.admin
        .execute(
            "UPDATE awr_team.project_memberships SET business_roles=$3
             WHERE tenant_id=$1 AND project_id=$2 AND actor_id='supervisor'",
            &[&TENANT, &PROJECT, &json!(["supervisor", "deliverer"])],
        )
        .await
        .unwrap();
    let correction = command(
        &prepare(reads, SUPERVISOR, "a").await,
        "supervised-correction",
        "delivery.reopen",
        args,
    );
    let result = Box::pin(commands.execute(TENANT, PROJECT, SUPERVISOR, correction))
        .await
        .unwrap();
    let boundary = result["receipt"]["committed_project_revision"]
        .as_str()
        .unwrap();
    let reopened = &result["receipt"]["data"];
    assert_eq!(reopened["previous_completion_id"], completed["receipt_id"]);
    assert_eq!(reopened["state"], "unclaimed");
    let after = delivered_flags(&f).await;
    assert_eq!(after["neutral_selected_current"], false);
    assert_eq!(after["neutral_current_facts"], 0);
    assert_eq!(after["candidate_current"], false);
    assert_eq!(after["integration_current_binding"], false);
    assert_eq!(after["integration_state"], "confirmed");
    assert_eq!(after["review_current_candidate"], Value::Null);
    assert_review_binding(&f, true, false).await;
    assert!(matches!(
        Box::pin(f.try_finalize("reuse-withdrawn-package")).await,
        Err(PgError::EvidenceInvalid)
    ));

    // The old report is no longer the current next step, even on an unchanged contract.
    let reopened_view = reads
        .query(TENANT, PROJECT, A, current_view.clone())
        .await
        .unwrap();
    let visible = &reopened_view["data"];
    assert_eq!(visible["progress"], Value::Null);
    assert_eq!(visible["checkpoint"], Value::Null);
    assert_eq!(visible["structured_waits"]["status"], "not_provided");
    assert_eq!(visible["structured_waits"]["items"], Value::Null);
    assert_ne!(visible["execution_health"]["state"], "waiting");
    assert_eq!(
        visible["execution_health"]["wait_since_unix_ms"],
        Value::Null
    );
    let page = reads
        .query(TENANT, PROJECT, A, query("work.list"))
        .await
        .unwrap();
    let item = page["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["work_id"] == "a")
        .unwrap();
    for field in ["phase", "next_action", "report", "blocker", "external_wait"] {
        assert_eq!(item["summary"][field]["value"], Value::Null, "{field}");
    }
    assert_ne!(item["execution_health"]["state"], "waiting");

    // Historical actions remain inspectable without guiding a new execution.
    let mut inspect = query("session.inspect");
    inspect.session_id = Some("session-a".into());
    let history = reads
        .query(TENANT, PROJECT, A, inspect.clone())
        .await
        .unwrap();
    assert_eq!(history["data"]["latest_reopen_revision"], boundary);
    let old = &history["data"]["items"][0];
    assert_eq!(old["checkpoint_id"], developer["checkpoint_id"]);
    assert_eq!(old["checkpoint_predates_reopen"], true);
    assert_eq!(
        old["next_action"],
        recorded["data"]["checkpoint"]["next_action"]
    );
    let stored: Value =
        f.f.admin
            .query_one(
                "SELECT progress_json FROM awr_team.checkpoints
         WHERE tenant_id=$1 AND project_id=$2 AND session_id='session-a' AND id=$3",
                &[
                    &TENANT,
                    &PROJECT,
                    &developer["checkpoint_id"].as_str().unwrap(),
                ],
            )
            .await
            .unwrap()
            .get(0);
    assert_eq!(stored["waits"], json!([old_wait]));
    assert_eq!(
        stored["artifacts"],
        recorded["data"]["progress"]["artifacts"]
    );

    // Explicit work reads for the same session must also exclude the old report.
    let mut observe = q.clone();
    observe.op = "work.observe".into();
    let observed = reads.query(TENANT, PROJECT, A, observe).await.unwrap();
    let data = &observed["data"];
    assert_eq!(data["checkpoint"], Value::Null);
    assert_eq!(data["progress"], Value::Null);
    assert_eq!(data["structured_waits"]["status"], "not_provided");
    assert_eq!(data["structured_waits"]["items"], Value::Null);
    assert_ne!(data["execution_health"]["state"], "waiting");
    assert_eq!(data["execution"]["execution_id"], completed["execution_id"]);
    assert_eq!(data["session_execution"], Value::Null);
    assert_eq!(
        data["collaboration"]["candidate"]["retired_by_reopen"],
        true
    );
    assert_eq!(data["guidance"]["action"]["op"], "claim.acquire");
    let current = reads.query(TENANT, PROJECT, A, q.clone()).await.unwrap();
    assert_complete(&current);
    assert_eq!(
        current["data"]["runtime"]["selected_completion_id"],
        Value::Null
    );
    assert_eq!(current["data"]["guidance"]["action"]["op"], "claim.acquire");
    let acquire = command(
        &current,
        "claim-correction",
        "claim.acquire",
        json!({
            "session_id":developer["session_id"],
            "expected_session_version":developer["session_version"],
            "expected_work_version":current["data"]["runtime"]["work_version"],
            "ttl_seconds":600,
        }),
    );
    let acquired = Box::pin(commands.execute(TENANT, PROJECT, A, acquire))
        .await
        .unwrap();
    let claim = &acquired["receipt"]["data"];
    assert_ne!(claim["claim_id"], f.f.selection.claim_id);
    assert_ne!(claim["fence"], f.f.selection.fence);
    let next = reads.query(TENANT, PROJECT, A, q.clone()).await.unwrap();
    assert_complete(&next);
    let action = &next["data"]["guidance"]["action"];
    assert_eq!(action["op"], "execution.prepare");
    let mut base = action["command_base"].clone();
    assert_eq!(
        base["args"]["expected_session_version"],
        developer["session_version"]
    );
    assert_eq!(base["args"]["claim_id"], claim["claim_id"]);
    assert_eq!(base["args"]["expected_fence"], claim["fence"]);
    base["request_id"] = json!("prepare-correction");
    base["args"]["input_digest"] = json!(INPUT);
    base["args"]["declared_scope"] = json!(["src/api"]);
    let result =
        Box::pin(commands.execute(TENANT, PROJECT, A, serde_json::from_value(base).unwrap()))
            .await
            .unwrap();
    assert_eq!(result["execution_authorized"], false);
    let execution = &result["receipt"]["data"];
    assert_eq!(execution["state"], "prepared");
    assert_eq!(execution["session_id"], developer["session_id"]);
    assert_ne!(execution["execution_id"], completed["execution_id"]);

    // A report in this same session after reacquiring the work can raise a new wait.
    let updated = reads.query(TENANT, PROJECT, A, q).await.unwrap();
    assert_complete(&updated);
    let fresh_wait = json!({
        "waiting_on":{"kind":"external_party","name":"Standards office"},
        "what":"Units for the revised report",
        "since_unix_ms":visible["observed_at_unix_ms"],
        "release_condition":"The standards office confirms the reporting unit.",
    });
    let revision = command(
        &updated,
        "report-correction",
        "session.checkpoint",
        json!({
            "session_id":developer["session_id"],
            "expected_session_version":developer["session_version"],
            "context_hash":updated["data"]["context_hash"],
            "next_action":"Apply the confirmed unit to the package report.",
            "open_loops":[],
            "progress":{"phase":"waiting_user","summary":"Checking the unit for the correction.",
                "waits":[fresh_wait]},
        }),
    );
    let report = Box::pin(commands.execute(TENANT, PROJECT, A, revision))
        .await
        .unwrap();
    // The first fresh report advances the checkpoint while preserving the reopen boundary.
    let refreshed = reads.query(TENANT, PROJECT, A, inspect).await.unwrap();
    assert_ne!(refreshed["project_revision"], boundary);
    assert_eq!(refreshed["data"]["latest_reopen_revision"], boundary);
    let item = &refreshed["data"]["items"][0];
    assert_eq!(
        item["checkpoint_id"],
        report["receipt"]["data"]["checkpoint_id"]
    );
    assert_eq!(item["checkpoint_predates_reopen"], false);
    let latest = reads.query(TENANT, PROJECT, A, current_view).await.unwrap();
    let active = &latest["data"];
    assert_eq!(
        active["progress"]["checkpoint_id"],
        report["receipt"]["data"]["checkpoint_id"]
    );
    assert_eq!(active["structured_waits"]["items"], json!([fresh_wait]));
    assert_eq!(active["execution_health"]["reason"], "structured_wait");
    assert_eq!(active["guidance"]["code"], "blocked");
}

/// A work that was integrated, completed and written back stays current when a later source
/// activation leaves its contract alone, and goes stale when the activation changes it. The
/// reads follow the contract of the work, not the project snapshot id. A work still in flight
/// keeps the exact snapshot check, and so do the write paths (see the test above and the one for
/// refreshed bindings).
#[tokio::test]
async fn a_delivered_work_stays_current_across_an_unrelated_activation_and_stale_when_its_contract_changes()
 {
    for (changed_work, still_current) in [("c", true), ("a", false)] {
        let f = SourceFixture::new(false).await;
        f.finalize("delivered").await;
        let lease = f.take("sync-before-activation", "source").await;
        let done =
            f.f.store
                .process_sync_intent(TENANT, PROJECT, WORKER, &lease, 60)
                .await
                .unwrap();
        assert_eq!(done["data"]["phase"], "confirmed");
        let delivered = delivered_flags(&f).await;
        assert_eq!(delivered["candidate_current"], true);
        assert_eq!(delivered["review_current_candidate"], true);
        assert_review_binding(&f, true, true).await;
        assert_eq!(delivered["integration_current_binding"], true);
        assert_eq!(delivered["integration_state"], "confirmed");
        assert_eq!(delivered["publication_phase"], "confirmed");
        assert_eq!(delivered["source_synchronized"], true);
        assert_eq!(delivered["status_source_synchronized"], true);
        assert_eq!(delivered["neutral_selected_current"], true);
        assert!(
            delivered["verification_checks"].as_u64().unwrap() > 0,
            "the delivered work has recorded verification checks"
        );
        assert!(
            delivered["neutral_current_facts"].as_u64().unwrap() > 0,
            "the neutral inspection lists current facts of the delivered work"
        );
        f.publish_successor(Some(changed_work)).await;
        let after = delivered_flags(&f).await;
        assert_review_binding(&f, still_current, still_current).await;
        if still_current {
            assert_eq!(
                after, delivered,
                "an activation that left the contract of work a alone changes nothing a reader sees"
            );
        } else {
            assert_eq!(after["candidate_current"], false);
            // A changed contract leaves no review round of the current contract.
            assert!(after["review_current_candidate"].is_null());
            assert_eq!(after["integration_current_binding"], false);
            assert_eq!(after["integration_state"], "confirmed");
            assert_eq!(after["source_synchronized"], false);
            assert_eq!(after["status_source_synchronized"], false);
            assert_eq!(after["neutral_selected_current"], false);
            assert_eq!(after["neutral_current_facts"], 0);
        }
    }
}

/// The reads stop the carry at completed work. This pins how the reads behave today, not a goal:
/// a work that is approved and integrated but not yet completed shows the labels of a stale
/// selection, while its finalization goes through without a refresh. The integration preparation
/// and the dispatch need the refreshed selection (see the test for refreshed bindings).
#[tokio::test]
async fn a_work_that_is_not_completed_keeps_the_exact_snapshot_check_in_the_reads() {
    let f = SourceFixture::new(false).await;
    f.f.integrate().await;
    let before = delivered_flags(&f).await;
    assert_eq!(before["candidate_current"], true);
    assert_review_binding(&f, true, true).await;
    assert_eq!(before["integration_current_binding"], true);
    f.publish_successor(Some("c")).await;
    let after = delivered_flags(&f).await;
    assert_eq!(after["candidate_current"], false);
    assert_review_binding(&f, true, false).await;
    assert_eq!(after["integration_current_binding"], false);
    assert_eq!(after["integration_state"], "confirmed");
    assert_eq!(after["neutral_selected_current"], false);
    assert_eq!(after["neutral_current_facts"], 0);
}

#[tokio::test]
async fn domain_source_queue_refuses_changed_contracts_and_retains_original_bindings() {
    let f = SourceFixture::new(false).await;
    f.finalize("before-changed-source").await;
    let original = f.queue().await;
    f.publish_successor(Some("a")).await;
    let before = std::fs::read(f.root.0.join("ledger.yaml")).unwrap();
    let queue = f.queue().await;
    assert!(
        queue["intents"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["binding_current"] == false)
    );
    for (old, new) in original["intents"]
        .as_array()
        .unwrap()
        .iter()
        .zip(queue["intents"].as_array().unwrap())
    {
        assert_eq!(old["read_set"], new["read_set"]);
        assert_eq!(old["completion_receipt_id"], new["completion_receipt_id"]);
    }
    assert_eq!(std::fs::read(f.root.0.join("ledger.yaml")).unwrap(), before);
    assert_eq!(
        f.f.admin
            .query_one(
                "SELECT count(*) FROM awr_team.delivery_source_publications",
                &[]
            )
            .await
            .unwrap()
            .get::<_, i64>(0),
        0
    );
}

/// An approved work whose integration was not prepared before an unrelated source activation is
/// not stranded. The selection still names the old source, so nothing can be integrated and
/// nothing completes until the author refreshes the binding by selecting the same candidate
/// again; the integration and the completion then go through on the original approval.
#[tokio::test]
async fn an_approved_work_is_integrated_after_an_unrelated_activation_once_its_binding_is_refreshed()
 {
    for (simulated, author_lets_go) in [(false, false), (true, false), (true, true)] {
        let mut f = SourceFixture::new(simulated).await;
        let approval = f.f.request.review_decision_id.clone();
        let digest = f.f.request.candidate_digest.clone();
        if author_lets_go {
            f.publish_successor(Some("c")).await;
        } else {
            f.activate_successor(Some("c")).await;
        }
        // Nothing was prepared, and the selection names the source before the activation.
        assert_review_binding(&f, true, false).await;
        let stale = prepare(&f.f.reads, SUPERVISOR, "a").await;
        let mut request = f.f.request.clone();
        request.request_id = "stale-prepare".into();
        request.read_set = set(&stale);
        assert!(matches!(
            f.f.store
                .prepare_integration(TENANT, PROJECT, SUPERVISOR, request)
                .await,
            Err(PgError::PreconditionsChanged)
        ));
        assert!(matches!(
            f.try_finalize("stale-finalize").await,
            Err(PgError::IntegrationNotConfirmed {
                reason: "integration_not_prepared"
            })
        ));
        f.assert_no_completion().await;
        // The author takes the work again if they let go of it, then selects the same candidate.
        let mut reselect = f.f.selection.clone();
        if author_lets_go {
            let p = prepare(&f.f.reads, A, "a").await;
            let version: i64 =
                f.f.admin
                    .query_one(
                        "SELECT session_version FROM awr_team.sessions WHERE id='session-a'",
                        &[],
                    )
                    .await
                    .unwrap()
                    .get(0);
            let claim = integration_fixture::run(
                &f.f.reads,
                A,
                "take-again",
                "claim.acquire",
                json!({"session_id":"session-a","expected_session_version":version.to_string(),
                    "expected_work_version":p["data"]["runtime"]["work_version"],"ttl_seconds":3600}),
            )
            .await;
            reselect.claim_id = claim["claim_id"].as_str().unwrap().into();
            reselect.fence = claim["fence"].as_str().unwrap().into();
            reselect.lease_version = claim["lease_version"].as_str().unwrap().into();
        }
        reselect.request_id = "refresh-binding".into();
        reselect.read_set = set(&prepare(&f.f.reads, A, "a").await);
        reselect.expected_selected_digest = Some(digest.clone());
        let selected =
            f.f.store
                .select_candidate(TENANT, PROJECT, A, reselect)
                .await
                .unwrap();
        assert_eq!(selected["data"]["selection_version"], "2");
        assert_eq!(selected["data"]["candidate_digest"], digest);
        assert_review_binding(&f, true, true).await;
        // The connector observes the refreshed selection; the manager then prepares and the
        // worker confirms the integration.
        let current = set(&prepare(&f.f.reads, SUPERVISOR, "a").await);
        f.f.set = current.clone();
        f.f.request.read_set = current;
        f.f.request.selection_version = "2".into();
        f.f.check(
            "refreshed-check",
            awr_team::delivery::VerificationOutcome::Passed,
        )
        .await;
        f.f.integrate().await;
        let completed = f.finalize("after-refresh").await;
        assert_eq!(completed["task_complete"], true);
        assert_eq!(completed["delivery_candidate_digest"], digest);
        let stored: Value =
            f.f.admin
                .query_one(
                    "SELECT approved_by_json FROM awr_team.completion_receipts",
                    &[],
                )
                .await
                .unwrap()
                .get(0);
        assert_eq!(
            stored["review_decision_id"], approval,
            "The original approval completes the work; no new review is needed"
        );
    }
}

#[tokio::test]
async fn existing_domain_publication_is_never_rebound_after_an_unrelated_activation() {
    let f = SourceFixture::new(false).await;
    f.finalize("domain-before-journal").await;
    let lease = f.take("domain-journal", "source").await;
    let journal =
        f.f.store
            .prepare_sync_source(TENANT, PROJECT, WORKER, &lease, 60)
            .await
            .unwrap();
    f.publish_successor(Some("c")).await;
    let current_bytes = std::fs::read(f.root.0.join("ledger.yaml")).unwrap();
    let queue = f.queue().await;
    let source = queue["intents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["kind"] == "source")
        .unwrap();
    assert_eq!(source["binding_current"], false);
    assert_eq!(
        source["read_set"]["source_snapshot_id"],
        f.f.set.source_snapshot_id
    );
    assert_eq!(source["publication_id"], journal.publication_id);
    assert!(matches!(
        f.f.store
            .process_sync_intent(TENANT, PROJECT, WORKER, &lease, 60)
            .await,
        Err(PgError::PreconditionsChanged)
    ));
    assert_eq!(
        std::fs::read(f.root.0.join("ledger.yaml")).unwrap(),
        current_bytes
    );
    assert_eq!(
        f.f.admin
            .query_one(
                "SELECT count(*) FROM awr_team.delivery_source_publications",
                &[]
            )
            .await
            .unwrap()
            .get::<_, i64>(0),
        1
    );
}

#[tokio::test]
async fn domain_source_conflict_retains_the_same_unknown_journal_and_external_bytes() {
    let f = SourceFixture::new(true).await;
    f.finalize("domain-conflict").await;
    let lease = f.take("domain-conflict-source", "source").await;
    let journal =
        f.f.store
            .prepare_sync_source(TENANT, PROJECT, WORKER, &lease, 60)
            .await
            .unwrap();
    f.f.store
        .write_sync_source(TENANT, PROJECT, WORKER, &lease)
        .await
        .unwrap();
    let path = f.root.0.join("ledger.yaml");
    let text = std::fs::read_to_string(&path).unwrap() + "\n# Concurrent external edit.\n";
    std::fs::write(&path, &text).unwrap();
    let conflict =
        f.f.store
            .confirm_sync_source(TENANT, PROJECT, WORKER, &lease)
            .await
            .unwrap();
    assert_eq!(conflict["data"]["phase"], "conflict");
    f.f.store
        .defer_sync_intent(TENANT, PROJECT, WORKER, &lease, "source_conflict", 1)
        .await
        .unwrap();
    let queue = f.queue().await;
    let source = queue["intents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["kind"] == "source")
        .unwrap();
    assert_eq!(source["state"], "blocked");
    assert_eq!(source["publication_id"], journal.publication_id);
    assert_eq!(std::fs::read_to_string(path).unwrap(), text);
    let pending: Option<String> =
        f.f.admin
            .query_one(
                "SELECT pending_publication_id FROM awr_team.delivery_source_cursors",
                &[],
            )
            .await
            .unwrap()
            .get(0);
    assert_eq!(pending.as_deref(), Some(journal.publication_id.as_str()));
}

#[tokio::test]
async fn current_domain_receipt_selection_and_original_contract_are_rechecked_before_effects() {
    for mutation in [
        "UPDATE awr_team.work_runtime SET state='ready',selected_completion_id=NULL WHERE work_id='a'",
        "UPDATE awr_team.delivery_selections SET selection_version=selection_version+1 WHERE work_id='a'",
        "UPDATE awr_team.work_runtime SET last_fence=last_fence+1 WHERE work_id='a'",
        "UPDATE awr_team.work_contracts SET contract_json='{}' WHERE work_id='a'",
    ] {
        let f = SourceFixture::new(false).await;
        f.finalize("domain-recheck").await;
        let lease = f.take("domain-recheck-source", "source").await;
        let before = std::fs::read(f.root.0.join("ledger.yaml")).unwrap();
        f.f.admin.batch_execute(mutation).await.unwrap();
        assert!(
            matches!(
                f.f.store
                    .process_sync_intent(TENANT, PROJECT, WORKER, &lease, 60)
                    .await,
                Err(PgError::PreconditionsChanged | PgError::SourceDivergence)
            ),
            "Changed domain binding or missing original definition cannot authorize an effect"
        );
        assert_eq!(std::fs::read(f.root.0.join("ledger.yaml")).unwrap(), before);
        assert_eq!(
            f.f.admin
                .query_one(
                    "SELECT count(*) FROM awr_team.delivery_source_publications",
                    &[]
                )
                .await
                .unwrap()
                .get::<_, i64>(0),
            0
        );
    }
}

#[tokio::test]
async fn missing_archived_domain_contract_cannot_rebind_a_pending_source_intent() {
    let f = SourceFixture::new(false).await;
    f.finalize("domain-before-missing-history").await;
    f.publish_successor(Some("c")).await;
    f.f.admin
        .execute(
            "DELETE FROM awr_team.workstream_snapshot_ownership
        WHERE snapshot_id=$1 AND work_id='a'",
            &[&f.f.set.source_snapshot_id],
        )
        .await
        .unwrap();
    f.f.admin
        .execute(
            "DELETE FROM awr_team.work_contracts
        WHERE snapshot_id=$1 AND work_id='a'",
            &[&f.f.set.source_snapshot_id],
        )
        .await
        .unwrap();
    let before = std::fs::read(f.root.0.join("ledger.yaml")).unwrap();
    let queue = f.queue().await;
    assert!(
        queue["intents"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["binding_current"] == false
                && i["read_set"]["source_snapshot_id"] == f.f.set.source_snapshot_id)
    );
    assert_eq!(std::fs::read(f.root.0.join("ledger.yaml")).unwrap(), before);
    assert_eq!(
        f.f.admin
            .query_one(
                "SELECT count(*) FROM awr_team.delivery_source_publications",
                &[]
            )
            .await
            .unwrap()
            .get::<_, i64>(0),
        0
    );
}

#[tokio::test]
async fn revoked_domain_source_worker_cannot_write_or_abandon_its_original_journal() {
    let f = SourceFixture::new(false).await;
    f.finalize("domain-before-revocation").await;
    let lease = f.take("domain-revoked-worker", "source").await;
    let journal =
        f.f.store
            .prepare_sync_source(TENANT, PROJECT, WORKER, &lease, 60)
            .await
            .unwrap();
    let before = std::fs::read(f.root.0.join("ledger.yaml")).unwrap();
    f.f.admin.batch_execute("UPDATE awr_team.credentials SET revoked_at=clock_timestamp() WHERE actor_id='integrator'")
        .await.unwrap();
    assert!(matches!(
        f.f.store
            .write_sync_source(TENANT, PROJECT, WORKER, &lease)
            .await,
        Err(PgError::Forbidden)
    ));
    assert_eq!(std::fs::read(f.root.0.join("ledger.yaml")).unwrap(), before);
    let pending: Option<String> =
        f.f.admin
            .query_one(
                "SELECT pending_publication_id FROM awr_team.delivery_source_cursors",
                &[],
            )
            .await
            .unwrap()
            .get(0);
    assert_eq!(pending.as_deref(), Some(journal.publication_id.as_str()));
}

#[tokio::test]
async fn every_manifest_entry_needs_original_candidate_bound_artifact_evidence() {
    let extra = "Supplementary public notes";
    let f = SourceFixture::new_with_extra(false, Some(extra)).await;
    // Opening now requires a complete manifest. Remove the supplementary
    // evidence after approval to retain the independent finalization check.
    f.f.admin
        .execute(
            "DELETE FROM awr_team.evidence WHERE output_digest=$1",
            &[&format!("{:x}", Sha256::digest(extra.as_bytes()))],
        )
        .await
        .unwrap();
    assert!(matches!(
        f.try_finalize("missing-extra").await,
        Err(PgError::EvidenceInvalid)
    ));
    f.assert_no_completion().await;
    let submit = |payload| {
        json!({"session_id":"session-a","expected_session_version":"1",
        "artifact_text":extra,"dirty_tree":false,"payload":payload})
    };
    let unbound = integration_fixture::run(
        &f.f.reads,
        A,
        "unbound-extra",
        "evidence.submit",
        submit(json!({"passed":true})),
    )
    .await;
    assert!(matches!(
        f.try_finalize("unbound-extra-finalize").await,
        Err(PgError::EvidenceInvalid)
    ));
    f.assert_no_completion().await;
    let bound = integration_fixture::run(
        &f.f.reads,
        A,
        "bound-extra",
        "evidence.submit",
        submit(json!({"passed":true,"delivery_candidate_digest":f.f.request.candidate_digest})),
    )
    .await;
    assert_ne!(unbound["artifact_id"], bound["artifact_id"]);
    let completed = f.finalize("complete-manifest").await;
    assert_eq!(completed["evidence_id"], f.f.evidence["evidence_id"]);
    let publication =
        f.f.store
            .prepare_source_publication(
                TENANT,
                PROJECT,
                WORKER,
                f.request(
                    "prepare-manifest",
                    completed["receipt_id"].as_str().unwrap(),
                )
                .await,
            )
            .await
            .unwrap()["data"]
            .clone();
    f.f.store
        .write_source_publication(
            TENANT,
            PROJECT,
            WORKER,
            f.step("write-manifest", &publication),
        )
        .await
        .unwrap();
    assert_eq!(
        f.f.store
            .confirm_source_publication(
                TENANT,
                PROJECT,
                WORKER,
                f.step("confirm-manifest", &publication)
            )
            .await
            .unwrap()["data"]["phase"],
        "confirmed"
    );
}

#[tokio::test]
async fn actual_agent_and_simulated_acceptance_publish_exact_stored_artifact_references() {
    for simulated in [false, true] {
        let f = SourceFixture::new(simulated).await;
        let before = std::fs::read(f.root.0.join("ledger.yaml")).unwrap();
        let completed = f.finalize("finalize").await;
        // The confirmed integration left its fact heads; publishing adds none.
        let heads: i64 =
            f.f.admin
                .query_one("SELECT count(*) FROM awr_team.delivery_fact_heads", &[])
                .await
                .unwrap()
                .get(0);
        assert_eq!(completed["task_complete"], true);
        assert_eq!(completed["human_approval"], false);
        assert_eq!(
            completed["delivery_candidate_digest"],
            f.f.request.candidate_digest
        );
        let receipt = completed["receipt_id"].as_str().unwrap();
        let bound: Option<String> = f
            .f
            .admin
            .query_one(
                "SELECT delivery_candidate_digest FROM awr_team.completion_receipts WHERE id=$1",
                &[&receipt],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(
            bound.as_deref(),
            Some(f.f.request.candidate_digest.as_str()),
            "Actual finalization must bind its new receipt to the reviewed candidate"
        );
        assert_ne!(f.f.evidence["artifact_id"], "package");
        let publication =
            f.f.store
                .prepare_source_publication(
                    TENANT,
                    PROJECT,
                    WORKER,
                    f.request("prepare", receipt).await,
                )
                .await
                .unwrap()["data"]
                .clone();
        assert_eq!(std::fs::read(f.root.0.join("ledger.yaml")).unwrap(), before);
        let rebuilt = DeliverySyncStore::from_config(f.f.config.clone());
        rebuilt
            .write_source_publication(TENANT, PROJECT, WORKER, f.step("write", &publication))
            .await
            .unwrap();
        let written = std::fs::read(f.root.0.join("ledger.yaml")).unwrap();
        let confirmed = rebuilt
            .confirm_source_publication(TENANT, PROJECT, WORKER, f.step("confirm", &publication))
            .await
            .unwrap();
        assert_eq!(confirmed["data"]["phase"], "confirmed");
        assert_eq!(
            std::fs::read(f.root.0.join("ledger.yaml")).unwrap(),
            written
        );
        let note: Value =
            f.f.admin
                .query_one(
                    "SELECT note_json FROM awr_team.delivery_source_publications WHERE id=$1",
                    &[&publication["publication_id"].as_str().unwrap()],
                )
                .await
                .unwrap()
                .get(0);
        assert_eq!(note["completion_reference"]["receipt_id"], receipt);
        assert_eq!(
            note["completion_reference"]["artifact_id"],
            f.f.evidence["artifact_id"]
        );
        let text = String::from_utf8(written).unwrap();
        assert!(text.starts_with("# Preserve this comment"));
        assert_eq!(text.matches("status: planned").count(), 3);
        assert_eq!(
            f.f.admin
                .query_one("SELECT count(*) FROM awr_team.delivery_fact_heads", &[])
                .await
                .unwrap()
                .get::<_, i64>(0),
            heads
        );
        assert_eq!(
            f.f.admin
                .query_one("SELECT count(*) FROM awr_team.completion_receipts", &[])
                .await
                .unwrap()
                .get::<_, i64>(0),
            1
        );
    }
}

#[tokio::test]
async fn changed_candidate_and_unbound_submissions_cannot_bypass_review_or_finalization() {
    for simulated in [false, true] {
        let f = SourceFixture::new(simulated).await;
        let mut changed = f.f.selection.clone();
        changed.request_id = "replacement".into();
        changed.expected_selected_digest = Some(f.f.request.candidate_digest.clone());
        changed.candidate.binding.candidate_version = "2".into();
        f.f.store
            .select_candidate(TENANT, PROJECT, A, changed)
            .await
            .unwrap();
        assert_review_binding(&f, true, false).await;
        assert!(matches!(
            f.try_finalize("replaced").await,
            Err(PgError::EvidenceInvalid)
        ));
        f.assert_no_completion().await;
        drop(f);
        for declaration in [None, Some("d".repeat(64))] {
            let mut f = SourceFixture::new(simulated).await;
            let mut payload = json!({"passed":true});
            if let Some(value) = declaration {
                payload["delivery_candidate_digest"] = json!(value);
            }
            // A valid new evidence hash cannot open review with a missing or
            // wrong original candidate. Finalization still rejects it as well.
            assert!(
                f.resubmit_reviewed_evidence(payload)
                    .await
                    .unwrap_err()
                    .is_review_submission_incomplete()
            );
            let result = f.try_finalize("undeclared").await;
            // The rejected opening created no approval for this new bundle.
            assert!(matches!(result, Err(PgError::ReviewRequired)), "{result:?}");
            f.assert_no_completion().await;
        }
    }
}

#[tokio::test]
async fn real_acceptance_keeps_no_candidate_compatibility_without_reconstructing_history() {
    let mut f = SourceFixture::new(false).await;
    let original_selection: Value =
        f.f.admin
            .query_one(
                "SELECT to_jsonb(s) FROM awr_team.delivery_selections s",
                &[],
            )
            .await
            .unwrap()
            .get(0);
    // Legacy behavior applies only without a selection or configured mapping
    // for this task. A disabled connector would retain the neutral review gate.
    // Detach the synthetic mapping too; execution and review remain unchanged.
    f.f.admin
        .batch_execute("DELETE FROM awr_team.delivery_selections; UPDATE awr_team.delivery_connectors SET work_id='c'")
        .await
        .unwrap();
    f.resubmit_reviewed_evidence(json!({"passed":true}))
        .await
        .unwrap();
    // Nothing is selected or mapped, so no integration is awaited.
    let receipt = f.try_finalize("without-delivery").await.unwrap()["receipt"]["data"].clone();
    assert!(receipt["delivery_candidate_digest"].is_null());
    assert_eq!(receipt["task_complete"], true);
    assert!(receipt.get("source_sync").is_none());
    assert_eq!(
        f.f.admin
            .query_one("SELECT count(*) FROM awr_team.delivery_sync_intents", &[])
            .await
            .unwrap()
            .get::<_, i64>(0),
        0
    );
    assert!(
        f.f.admin
            .query_one(
                "SELECT delivery_candidate_digest FROM awr_team.completion_receipts WHERE id=$1",
                &[&receipt["receipt_id"].as_str().unwrap()],
            )
            .await
            .unwrap()
            .get::<_, Option<String>>(0)
            .is_none()
    );
    // Restoring the original chain cannot retroactively bind this real receipt.
    f.f.admin
        .batch_execute("UPDATE awr_team.delivery_connectors SET work_id='a'")
        .await
        .unwrap();
    f.f.admin
        .execute(
            "INSERT INTO awr_team.delivery_selections SELECT * FROM
        jsonb_populate_record(NULL::awr_team.delivery_selections,$1)",
            &[&original_selection],
        )
        .await
        .unwrap();
    assert!(matches!(
        f.f.store
            .prepare_source_publication(
                TENANT,
                PROJECT,
                WORKER,
                f.request("unbound-history", receipt["receipt_id"].as_str().unwrap())
                    .await
            )
            .await,
        Err(PgError::EvidenceInvalid)
    ));
}

#[tokio::test]
async fn publication_rechecks_actual_receipt_artifact_execution_and_current_binding() {
    let f = SourceFixture::new(false).await;
    let before = std::fs::read(f.root.0.join("ledger.yaml")).unwrap();
    let completed = f.finalize("finalize").await;
    let receipt = completed["receipt_id"].as_str().unwrap();
    let request = f.request("prepare", receipt).await;
    let artifact = f.f.evidence["artifact_id"].as_str().unwrap();
    assert!(
        f.f.admin
            .batch_execute("UPDATE awr_team.completion_receipts SET delivery_candidate_digest=NULL")
            .await
            .is_err(),
        "Queued receipt/candidate binding must also be protected by persistence"
    );
    let mutations = [
        "UPDATE awr_team.artifacts SET byte_length=byte_length+1",
        "UPDATE awr_team.artifacts SET content=convert_to('changed bytes','UTF8')",
        "UPDATE awr_team.executions SET result_digest=repeat('e',64)",
        "UPDATE awr_team.evidence SET payload_json=payload_json-'delivery_candidate_digest'",
        "UPDATE awr_team.work_runtime SET state='ready' WHERE work_id='a'",
        "UPDATE awr_team.delivery_candidates SET body_json=jsonb_set(body_json,'{binding,candidate_version}','\"2\"')",
    ];
    let candidate_body = json!(f.f.selection.candidate);
    let evidence_payload: Value =
        f.f.admin
            .query_one(
                "SELECT payload_json FROM awr_team.evidence WHERE id=$1",
                &[&f.f.evidence["evidence_id"].as_str().unwrap()],
            )
            .await
            .unwrap()
            .get(0);
    for mutation in mutations {
        // Corrupt persisted facts through the fixture administrator, then call
        // the authenticated publisher. No completion record is fabricated.
        f.f.admin.batch_execute(mutation).await.unwrap();
        assert!(
            matches!(
                f.f.store
                    .prepare_source_publication(TENANT, PROJECT, WORKER, request.clone())
                    .await,
                Err(PgError::EvidenceInvalid)
            ),
            "Persisted mismatches must refuse source publication: {mutation}"
        );
        assert_eq!(std::fs::read(f.root.0.join("ledger.yaml")).unwrap(), before);
        assert_eq!(
            f.f.admin
                .query_one(
                    "SELECT count(*) FROM awr_team.delivery_source_publications",
                    &[]
                )
                .await
                .unwrap()
                .get::<_, i64>(0),
            0
        );
        f.f.admin
            .execute(
                "UPDATE awr_team.completion_receipts SET delivery_candidate_digest=$1",
                &[&f.f.request.candidate_digest],
            )
            .await
            .unwrap();
        f.f.admin
            .execute(
                "UPDATE awr_team.artifacts SET byte_length=$1,content=$2 WHERE id=$3",
                &[&(CONTENT.len() as i64), &CONTENT.as_bytes(), &artifact],
            )
            .await
            .unwrap();
        f.f.admin
            .execute(
                "UPDATE awr_team.executions SET result_digest=$1",
                &[&f.f.selection.candidate.manifest.entries[0].sha256],
            )
            .await
            .unwrap();
        f.f.admin
            .execute(
                "UPDATE awr_team.evidence SET payload_json=$1 WHERE id=$2",
                &[
                    &evidence_payload,
                    &f.f.evidence["evidence_id"].as_str().unwrap(),
                ],
            )
            .await
            .unwrap();
        f.f.admin.execute("UPDATE awr_team.work_runtime SET state='completed',selected_completion_id=$1 WHERE work_id='a'",
            &[&receipt]).await.unwrap();
        f.f.admin
            .execute(
                "UPDATE awr_team.delivery_candidates SET body_json=$1",
                &[&candidate_body],
            )
            .await
            .unwrap();
    }
    let publication =
        f.f.store
            .prepare_source_publication(TENANT, PROJECT, WORKER, request)
            .await
            .unwrap()["data"]
            .clone();
    // The actual source write happened. Lose its lease before confirmation,
    // reconstruct the store and recover this exact effect without another write.
    f.f.store
        .write_source_publication(TENANT, PROJECT, WORKER, f.step("write", &publication))
        .await
        .unwrap();
    let written = std::fs::read(f.root.0.join("ledger.yaml")).unwrap();
    f.f.admin.batch_execute("UPDATE awr_team.delivery_source_publications SET expires_at=clock_timestamp()-interval '1 second'")
        .await.unwrap();
    let recovered = DeliverySyncStore::from_config(f.f.config.clone())
        .confirm_source_publication(
            TENANT,
            PROJECT,
            WORKER,
            f.step("expired-confirm", &publication),
        )
        .await;
    assert!(matches!(recovered, Err(PgError::LeaseExpired)));
    assert_eq!(
        std::fs::read(f.root.0.join("ledger.yaml")).unwrap(),
        written
    );
    assert_eq!(
        f.f.admin
            .query_one(
                "SELECT metadata_revision FROM awr_team.delivery_source_cursors",
                &[]
            )
            .await
            .unwrap()
            .get::<_, i64>(0),
        0
    );
    assert_eq!(
        f.f.admin
            .query_one("SELECT count(*) FROM awr_team.completion_receipts", &[])
            .await
            .unwrap()
            .get::<_, i64>(0),
        1
    );
    let rebuilt = DeliverySyncStore::from_config(f.f.config.clone());
    let renewed = rebuilt
        .renew_source_publication(
            TENANT,
            PROJECT,
            WORKER,
            RenewDeliveryPublicationLease {
                step: f.step("renew", &publication),
                lease_seconds: 60,
            },
        )
        .await
        .unwrap()["data"]
        .clone();
    assert_ne!(renewed["fence"], publication["fence"]);
    assert!(matches!(
        rebuilt
            .confirm_source_publication(TENANT, PROJECT, WORKER, f.step("old-fence", &publication))
            .await,
        Err(PgError::StaleFence)
    ));
    let confirmed = rebuilt
        .confirm_source_publication(TENANT, PROJECT, WORKER, f.step("confirm", &renewed))
        .await
        .unwrap();
    assert_eq!(confirmed["data"]["phase"], "confirmed");
    assert_eq!(
        std::fs::read(f.root.0.join("ledger.yaml")).unwrap(),
        written
    );
    assert_eq!(
        f.f.admin
            .query_one(
                "SELECT count(*) FROM awr_team.delivery_source_publications",
                &[]
            )
            .await
            .unwrap()
            .get::<_, i64>(0),
        1
    );
}
