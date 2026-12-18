//! Authenticated command regressions on synthetic, isolated Team projects.
#![cfg(feature = "pg-tests")]
mod common;
#[path = "fixtures/workstream_access.rs"]
mod fixture;
use awr_team_pg::{PgError, WorkstreamCommand, WorkstreamReadStore};
use fixture::*;
use serde_json::{Value, json};
use tokio_postgres::Client;

async fn run(store: &WorkstreamReadStore, request: WorkstreamCommand) -> Value {
    store
        .commands()
        .execute(TENANT, PROJECT, A, request)
        .await
        .unwrap()["receipt"]["data"]
        .clone()
}

async fn session(store: &WorkstreamReadStore, work: &str) -> String {
    let start = command(
        &prepare(store, A, work).await,
        &format!("open-{work}"),
        "session.start",
        json!({"conversation_id":format!("conversation-{work}")}),
    );
    run(store, start).await["session_id"]
        .as_str()
        .unwrap()
        .into()
}

fn take(p: &Value, session: &str, op: &str) -> WorkstreamCommand {
    let mut args = json!({"session_id":session,"expected_session_version":"1",
        "expected_work_version":p["data"]["runtime"]["work_version"].as_str().unwrap_or("0"),
        "ttl_seconds":3600});
    if op != "claim.acquire" {
        args["expected_responsibility_version"] = p["data"]["responsibility"]["version"].clone();
    }
    if op == "task.accept_assignment" {
        args["assignment_request_key"] =
            p["data"]["responsibility"]["pending"]["transfer_request_key"].clone();
    }
    command(p, &format!("take-{session}-{op}"), op, args)
}

fn lease_args(lease: &Value) -> Value {
    json!({"session_id":lease["session_id"],"expected_session_version":"1",
        "claim_id":lease["claim_id"],"expected_fence":lease["fence"],
        "expected_lease_version":lease["lease_version"]})
}

fn intent(p: &Value, lease: &Value) -> WorkstreamCommand {
    let mut args = lease_args(lease);
    args["expected_work_version"] = p["data"]["runtime"]["work_version"].clone();
    args["input_digest"] = json!("a".repeat(64));
    args["declared_scope"] = json!(["src/api"]);
    let id = format!("prepare-{}", lease["session_id"].as_str().unwrap());
    command(p, &id, "execution.prepare", args)
}

async fn pending(store: &WorkstreamReadStore, id: &str) -> bool {
    let page = store
        .query(TENANT, PROJECT, A, query("work.next"))
        .await
        .unwrap();
    page["data"]["resume"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["session_id"] == id)
        .unwrap()["prior_work_pending"]
        .as_bool()
        .unwrap()
}

async fn state(admin: &Client) -> Value {
    admin
        .query_one(
            "SELECT jsonb_build_array(
        (SELECT project_revision FROM awr_team.projects WHERE tenant_id=$1 AND id=$2),
        (SELECT count(*) FROM awr_team.operations),
        (SELECT count(*) FROM awr_team.events),
        (SELECT count(*) FROM awr_team.claims),
        (SELECT count(*) FROM awr_team.resource_reservations),
        (SELECT jsonb_agg(to_jsonb(r) ORDER BY work_id) FROM awr_team.work_runtime r),
        (SELECT jsonb_agg(to_jsonb(r) ORDER BY work_id) FROM awr_team.task_responsibilities r),
        (SELECT jsonb_agg(to_jsonb(e) ORDER BY id) FROM awr_team.executions e))",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap()
        .get(0)
}

async fn blocked(store: &WorkstreamReadStore, admin: &Client, request: WorkstreamCommand) {
    let before = state(admin).await;
    let err = store
        .commands()
        .execute(TENANT, PROJECT, A, request)
        .await
        .unwrap_err();
    assert!(matches!(err, PgError::PriorWorkPending), "{err:?}");
    assert!(!err.to_string().contains("b-private"));
    assert_eq!(state(admin).await, before);
}

#[tokio::test]
#[expect(
    clippy::await_holding_lock,
    reason = "Keep the process-owned database fixture exclusive until this test finishes."
)]
async fn one_client_racing_two_tasks_has_one_winner_and_can_switch_after_release() {
    let (_guard, admin, _, store) = setup_with_assigned_tasks().await;
    enable_writes(&admin).await;
    let second = session(&store, "aa-assigned").await;
    let a = take(
        &prepare(&store, A, "a").await,
        "session-a",
        "task.claim_available",
    );
    let other = take(
        &prepare(&store, A, "aa-assigned").await,
        &second,
        "task.claim_available",
    );
    let writer = store.commands();
    let (left, right) = tokio::join!(
        writer.execute(TENANT, PROJECT, A, a.clone()),
        writer.execute(TENANT, PROJECT, A, other.clone())
    );
    let (win, lose, receipt) = match (left, right) {
        (Ok(result), Err(PgError::PriorWorkPending)) => (a, other, result["receipt"].clone()),
        (Err(PgError::PriorWorkPending), Ok(result)) => (other, a, result["receipt"].clone()),
        result => panic!("unexpected race result: {result:?}"),
    };
    assert!(pending(&store, win.args["session_id"].as_str().unwrap()).await);
    assert!(!pending(&store, lose.args["session_id"].as_str().unwrap()).await);
    blocked(&store, &admin, lose.clone()).await;
    let p = prepare(&store, A, &win.work_id).await;
    let release = command(&p, "release", "claim.release", lease_args(&receipt["data"]));
    run(&store, release).await;
    run(&store, lose).await;
    let before = state(&admin).await;
    let replay = writer.execute(TENANT, PROJECT, A, win).await.unwrap();
    assert_eq!(replay["receipt"], receipt);
    assert_eq!(replay["execution_authorized"], false);
    assert_eq!(state(&admin).await, before);
}

#[tokio::test]
#[expect(
    clippy::await_holding_lock,
    reason = "Keep the process-owned database fixture exclusive until this test finishes."
)]
async fn open_decision_parks_a_lease_but_a_resolved_wait_requires_a_fresh_switch_check() {
    let (_guard, admin, _, store) = setup_with_assigned_tasks().await;
    enable_writes(&admin).await;
    admin
        .batch_execute(
            "UPDATE awr_team.project_memberships SET assignment_grant=true WHERE actor_id='agent'",
        )
        .await
        .unwrap();
    let first = take(&prepare(&store, A, "a").await, "session-a", "claim.acquire");
    let lease = run(&store, first).await;
    // Inspection and dispatch are still available while another lease is live.
    let sid = session(&store, "aa-assigned").await;
    let p = prepare(&store, A, "aa-assigned").await;
    blocked(&store, &admin, take(&p, &sid, "claim.acquire")).await;
    let assign = command(
        &p,
        "reserve",
        "task.assign",
        json!({"assignee_person_id":"agent",
        "expected_responsibility_version":p["data"]["responsibility"]["version"]}),
    );
    run(&store, assign).await;
    let accept = take(
        &prepare(&store, A, "aa-assigned").await,
        &sid,
        "task.accept_assignment",
    );
    blocked(&store, &admin, accept.clone()).await;
    let mut args = lease_args(&lease);
    args["request_key"] = json!("scope");
    args["question"] = json!("Which markets should the pilot cover?");
    args["impact"] = json!("The pilot report needs a confirmed list of regions.");
    args["allowed_responder_person_ids"] = json!(["agent"]);
    let request = command(
        &prepare(&store, A, "a").await,
        "open-question",
        "decision.request",
        args,
    );
    let decision = run(&store, request).await;
    assert!(!pending(&store, "session-a").await);
    let next = run(&store, accept).await;
    let p = prepare(&store, A, "aa-assigned").await;
    let execution = run(&store, intent(&p, &next)).await;
    let answer = command(
        &prepare(&store, A, "a").await,
        "answer",
        "decision.respond",
        json!({"session_id":"session-a","expected_session_version":"1","decision_id":decision["decision_id"],
            "expected_decision_version":"1","reply":"Cover all current regions."}),
    );
    run(&store, answer).await;
    assert!(pending(&store, "session-a").await);
    let p = prepare(&store, A, "aa-assigned").await;
    let mut args = lease_args(&next);
    args["execution_id"] = execution["execution_id"].clone();
    args["expected_execution_version"] = execution["execution_version"].clone();
    args["expected_work_version"] = execution["work_version"].clone();
    args["execution_mode"] = json!("caller_managed");
    let start = command(&p, "start", "execution.start", args);
    blocked(&store, &admin, start.clone()).await;
    let p = prepare(&store, A, "a").await;
    blocked(&store, &admin, intent(&p, &lease)).await;
    run(
        &store,
        command(&p, "release", "claim.release", lease_args(&lease)),
    )
    .await;
    let running = run(&store, start).await;
    assert_eq!(running["state"], "running");

    // Losing a lease or reporting an unknown outcome cannot make it safe
    // to move back to the original task.
    admin
        .batch_execute(
            "UPDATE awr_team.claims SET expires_at=clock_timestamp()-interval '1 second'
        WHERE state='active'",
        )
        .await
        .unwrap();
    let mut resume = take(&prepare(&store, A, "a").await, "session-a", "claim.acquire");
    resume.request_id = "resume-original".into();
    blocked(&store, &admin, resume.clone()).await;
    let report = command(
        &prepare(&store, A, "aa-assigned").await,
        "report",
        "execution.report",
        json!({"session_id":sid,"expected_session_version":"1","execution_id":running["execution_id"],
            "expected_execution_version":running["execution_version"],"outcome":"unknown",
            "observed_paths":[],"note":"Connection dropped before the output was confirmed."}),
    );
    assert_eq!(run(&store, report).await["state"], "unknown");
    blocked(&store, &admin, resume).await;
}

#[tokio::test]
#[expect(
    clippy::await_holding_lock,
    reason = "Keep the process-owned database fixture exclusive until this test finishes."
)]
async fn unsettled_intent_survives_expiry_and_loss_of_read_scope_without_disclosing_prior_work() {
    let (_guard, admin, _, store) = setup().await;
    enable_writes(&admin).await;
    admin.execute("INSERT INTO awr_team.workstream_grants(tenant_id,project_id,actor_id,client_id,workstream_id,
        authority_version,can_read,can_write) VALUES ($1,$2,'agent','cli-a',$3,1,true,true)",
        &[&TENANT,&PROJECT,&awr_core::Id::from(2).to_string()]).await.unwrap();
    let private = session(&store, "b-private").await;
    let first = take(
        &prepare(&store, A, "b-private").await,
        &private,
        "claim.acquire",
    );
    let lease = run(&store, first).await;
    let second = take(&prepare(&store, A, "a").await, "session-a", "claim.acquire");
    blocked(&store, &admin, second.clone()).await;
    let p = prepare(&store, A, "b-private").await;
    let execution = run(&store, intent(&p, &lease)).await;
    admin
        .batch_execute(
            "UPDATE awr_team.claims SET expires_at=clock_timestamp()-interval '1 second'",
        )
        .await
        .unwrap();
    assert!(pending(&store, &private).await);
    let change = "UPDATE awr_team.workstream_grants SET active=$1,grant_version=grant_version+1
        WHERE client_id='cli-a' AND workstream_id=$2";
    let stream = awr_core::Id::from(2).to_string();
    admin.execute(change, &[&false, &stream]).await.unwrap();
    let page = store
        .query(TENANT, PROJECT, A, query("work.next"))
        .await
        .unwrap();
    for secret in [&private[..], "b-private", "private-beta"] {
        assert!(!page.to_string().contains(secret));
    }
    blocked(&store, &admin, second.clone()).await;
    admin.execute(change, &[&true, &stream]).await.unwrap();
    let cancel = command(
        &p,
        "cancel",
        "execution.cancel",
        json!({"session_id":private,
        "expected_session_version":"1","execution_id":execution["execution_id"],
        "expected_execution_version":execution["execution_version"]}),
    );
    assert_eq!(run(&store, cancel).await["stop_confirmed"], true);
    assert!(!pending(&store, &private).await);
    run(&store, second).await;
}

#[tokio::test]
#[expect(
    clippy::await_holding_lock,
    reason = "Keep the process-owned database fixture exclusive until this test finishes."
)]
async fn same_actor_distinct_clients_claim_in_parallel_without_weakening_dependencies() {
    let (_guard, admin, _, store) = setup().await;
    admin
        .batch_execute(
            "UPDATE awr_team.workstream_grants SET can_write=true,grant_version=grant_version+1",
        )
        .await
        .unwrap();
    // Give work items "a" and "b-private" disjoint write scopes so distinct clients
    // can legitimately hold parallel claims without triggering write-scope overlap.
    for (work_id, scope) in [("a", "src/alpha"), ("b-private", "src/beta")] {
        let row = admin
            .query_one(
                "SELECT snapshot_id, contract_json FROM awr_team.work_contracts
                 WHERE tenant_id=$1 AND project_id=$2 AND scope_id='main' AND work_id=$3",
                &[&TENANT, &PROJECT, &work_id],
            )
            .await
            .unwrap();
        let snapshot_id: String = row.get(0);
        let mut contract: awr_team::WorkContract = serde_json::from_value(row.get(1)).unwrap();
        contract.scope_paths = vec![scope.into()];
        let hash = contract.hash().unwrap();
        let json = serde_json::to_value(&contract).unwrap();
        admin
            .execute(
                "UPDATE awr_team.work_contracts SET contract_json=$1, contract_hash=$2
                 WHERE tenant_id=$3 AND project_id=$4 AND snapshot_id=$5 AND scope_id='main' AND work_id=$6",
                &[&json, &hash, &TENANT, &PROJECT, &snapshot_id, &work_id],
            )
            .await
            .unwrap();
    }
    let a = take(&prepare(&store, A, "a").await, "session-a", "claim.acquire");
    let b = take(
        &prepare(&store, B, "b-private").await,
        "session-b",
        "claim.acquire",
    );
    let writer = store.commands();
    let (left, right) = tokio::join!(
        writer.execute(TENANT, PROJECT, A, a),
        writer.execute(TENANT, PROJECT, B, b)
    );
    let first = left.unwrap();
    right.unwrap();
    let p = prepare(&store, A, "a").await;
    run(
        &store,
        command(
            &p,
            "release",
            "claim.release",
            lease_args(&first["receipt"]["data"]),
        ),
    )
    .await;
    let sid = session(&store, "c").await;
    let blocked = take(&prepare(&store, A, "c").await, &sid, "task.claim_available");
    assert!(matches!(
        writer.execute(TENANT, PROJECT, A, blocked).await,
        Err(PgError::MissingDependency)
    ));
}
