#![cfg(feature = "pg-tests")]
//! Batch 3B integration tests: first-class evidence revocation, default 2-round
//! rework cap with structured escalation, file-level re-review delta scope, and
//! simulated vs independent review distinction on real PostgreSQL.
mod common;
#[path = "fixtures/workstream_access.rs"]
mod fixture;
#[path = "fixtures/governance.rs"]
mod governed;

use awr_core::{
    AgentAuthorization, AuthorizationScope, AuthorizationStatus, AuthorizedAction,
    ExecutionSubjectKind, IssueAuthorizationRequest, PersonId,
};
use awr_team::{WorkContract, WorkstreamBundle};
use awr_team_pg::{
    AuthorizationStore, DEFAULT_REWORK_ROUND_LIMIT, PgError, WorkstreamReadStore,
    workstream_credential_hash,
};
use fixture::*;
use governed::*;
use serde_json::{Value, json};
use sha2::Digest;
use std::collections::BTreeSet;
use tokio_postgres::Client;

const RUNNER: &str =
    "awr1.runner-sys.dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
const REVIEWER_TOKEN: &str =
    "awr1.reviewer-h.eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
const READER_TOKEN: &str =
    "awr1.reader-ro.ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff";
const AGENT_TOKEN: &str =
    "awr1.agent-bot.1111111111111111111111111111111111111111111111111111111111111111";
const INPUT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const RESULT: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

async fn seed_actors(admin: &Client) {
    admin
        .batch_execute(
            "INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status) VALUES
                ('reader-tenant','runner','system','Runner','active'),
                ('reader-tenant','readonly-user','human','Readonly','active'),
                ('reader-tenant','agent-bot','agent','Agent Bot','active')
             ON CONFLICT DO NOTHING;
             INSERT INTO awr_team.project_memberships(tenant_id,project_id,actor_id,role) VALUES
                ('reader-tenant','reader-project','runner','worker'),
                ('reader-tenant','reader-project','readonly-user','reader'),
                ('reader-tenant','reader-project','agent-bot','admin')
             ON CONFLICT DO NOTHING;
             INSERT INTO awr_team.persons(tenant_id,project_id,id,display_name,status) VALUES
                ('reader-tenant','reader-project','person-author','Author','active'),
                ('reader-tenant','reader-project','reviewer','Reviewer','active')
             ON CONFLICT DO NOTHING;
             INSERT INTO awr_team.person_agent_bindings(tenant_id,project_id,id,person_id,agent_id,status) VALUES
                ('reader-tenant','reader-project','bind-agent','person-author','agent','active')
             ON CONFLICT DO NOTHING;",
        )
        .await
        .unwrap();
    for (id, actor, client, token) in [
        ("runner-sys", "runner", "cli-runner", RUNNER),
        ("reviewer-h", "reviewer", "cli-reviewer", REVIEWER_TOKEN),
        ("reader-ro", "readonly-user", "cli-readonly", READER_TOKEN),
        ("agent-bot", "agent-bot", "cli-agent-bot", AGENT_TOKEN),
    ] {
        let hash = workstream_credential_hash(token).unwrap();
        admin
            .execute(
                "INSERT INTO awr_team.credentials(tenant_id,id,actor_id,client_id,secret_hash)
                 VALUES($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING",
                &[&TENANT, &id, &actor, &client, &hash],
            )
            .await
            .unwrap();
    }
    let stream: String = admin
        .query_one(
            "SELECT workstream_id FROM awr_team.sessions WHERE id='session-a'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    for (client, actor, can_write) in [
        ("cli-runner", "runner", true),
        ("cli-reviewer", "reviewer", true),
        ("cli-readonly", "readonly-user", false),
        ("cli-agent-bot", "agent-bot", true),
    ] {
        admin
            .execute(
                "INSERT INTO awr_team.workstream_grants(
                    tenant_id,project_id,actor_id,client_id,workstream_id,
                    authority_version,can_read,can_write)
                 VALUES($1,$2,$3,$4,$5,1,true,$6)
                 ON CONFLICT DO NOTHING",
                &[&TENANT, &PROJECT, &actor, &client, &stream, &can_write],
            )
            .await
            .unwrap();
    }
    for (session, actor, client) in [
        ("session-runner", "runner", "cli-runner"),
        ("session-reviewer", "reviewer", "cli-reviewer"),
    ] {
        admin
            .execute(
                "INSERT INTO awr_team.sessions(
                    tenant_id,project_id,id,scope_id,work_id,actor_id,client_id,
                    conversation_id,state,workstream_id,ownership_version)
                 VALUES($1,$2,$3,'main','a',$4,$5,$3,'active',$6,1)
                 ON CONFLICT DO NOTHING",
                &[&TENANT, &PROJECT, &session, &actor, &client, &stream],
            )
            .await
            .unwrap();
    }
    enable_writes(admin).await;
    admin
        .batch_execute(
            "UPDATE awr_team.project_memberships
             SET role='developer', independent_review=true,
                 membership_version=membership_version+1
             WHERE tenant_id='reader-tenant' AND project_id='reader-project'
               AND actor_id='reviewer';
             UPDATE awr_team.workstream_grants
             SET can_write=true, grant_version=grant_version+1
             WHERE client_id IN ('cli-runner','cli-reviewer')",
        )
        .await
        .unwrap();
}

async fn insert_execution(
    admin: &Client,
    id: &str,
    contract_hash: &str,
    fence: i64,
    observed_paths: Option<Value>,
) {
    admin
        .execute(
            "INSERT INTO awr_team.executions(
                tenant_id,project_id,id,work_id,fence,contract_hash,input_digest,
                executor_actor_id,state,result_digest,scope_id,observed_paths_json)
             VALUES($1,$2,$3,'a',$4,$5,$6,'runner','succeeded',$7,'main',$8)",
            &[
                &TENANT,
                &PROJECT,
                &id,
                &fence,
                &contract_hash,
                &INPUT,
                &RESULT,
                &observed_paths,
            ],
        )
        .await
        .unwrap();
}

async fn run(
    store: &WorkstreamReadStore,
    token: &str,
    request: &str,
    op: &str,
    args: Value,
) -> Value {
    let prepared = prepare(store, token, "a").await;
    store
        .commands()
        .execute(
            TENANT,
            PROJECT,
            token,
            command(&prepared, request, op, args),
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone()
}

async fn run_err(
    store: &WorkstreamReadStore,
    token: &str,
    request: &str,
    op: &str,
    args: Value,
) -> PgError {
    let prepared = prepare(store, token, "a").await;
    store
        .commands()
        .execute(
            TENANT,
            PROJECT,
            token,
            command(&prepared, request, op, args),
        )
        .await
        .unwrap_err()
}

async fn submit_evidence(
    admin: &Client,
    store: &WorkstreamReadStore,
    exec_id: &str,
    fence: i64,
    request: &str,
    artifact: &[u8],
    observed_paths: Option<Value>,
    extra_payload: Option<Value>,
) -> String {
    let contract_hash = prepare(store, A, "a").await["data"]["contract_hash"]
        .as_str()
        .unwrap()
        .to_string();
    if admin
        .query_opt("SELECT 1 FROM awr_team.executions WHERE id=$1", &[&exec_id])
        .await
        .unwrap()
        .is_none()
    {
        insert_execution(admin, exec_id, &contract_hash, fence, observed_paths).await;
    }
    let mut payload = json!({"passed": true, "output_digest": RESULT});
    if let Some(extra) = extra_payload {
        for (k, v) in extra.as_object().unwrap() {
            payload[k] = v.clone();
        }
    }
    run(
        store,
        RUNNER,
        request,
        "evidence.submit",
        json!({
            "session_id": "session-runner",
            "expected_session_version": "1",
            "payload": payload,
            "artifact_hex": hex_encode(artifact),
            "input_digest": INPUT,
            "dirty_tree": false,
            "execution_id": exec_id
        }),
    )
    .await["evidence_id"]
        .as_str()
        .unwrap()
        .to_string()
}

fn blocking_finding(key: &str, summary: &str) -> Value {
    json!({
        "finding_key": key,
        "summary": summary,
        "criterion": "verified",
        "counterexample": {
            "given": "retry limit is configured",
            "when": "the operation fails twice",
            "then": "the draft is lost"
        }
    })
}

fn decision_args(round_id: &Value, extra: Value) -> Value {
    let mut args = json!({
        "session_id": "session-reviewer",
        "expected_session_version": "1",
        "round_id": round_id,
        "reason": "reviewed"
    });
    for (k, v) in extra.as_object().unwrap() {
        args[k] = v.clone();
    }
    args
}

#[tokio::test]
async fn evidence_revocation_invalidates_approvals_blocks_reuse_and_flags_completed_work_with_risk()
{
    let governed = candidate("governed_enforce", complete());
    let (_g, admin, _, store) = setup_with_specs(files(&governed)).await;
    seed_actors(&admin).await;

    // 1. Pre-completion revocation: approved round transitions to invalidated,
    // decisions and evidence rows are preserved, and revoked evidence cannot be reused.
    let ev1 = submit_evidence(
        &admin,
        &store,
        "exec-rev-1",
        1,
        "ev-rev-1",
        b"artifact-v1",
        None,
        None,
    )
    .await;
    let round1 = run(
        &store,
        A,
        "open-rev-1",
        "review.open",
        json!({"session_id":"session-a","expected_session_version":"1","evidence_id": ev1}),
    )
    .await;
    let r1_id = round1["round_id"].as_str().unwrap().to_string();
    let approved1 = run(
        &store,
        REVIEWER_TOKEN,
        "acc-rev-1",
        "review.accept",
        decision_args(&round1["round_id"], json!({})),
    )
    .await;
    assert_eq!(approved1["state"], "approved");

    // Unauthorized reader cannot revoke evidence.
    let denied = store
        .commands()
        .revoke_evidence(TENANT, PROJECT, READER_TOKEN, &ev1, "unauthorized attempt")
        .await
        .unwrap_err();
    assert!(matches!(denied, PgError::Forbidden), "{denied:?}");

    // Authorized reviewer revokes ev1.
    let receipt1 = store
        .commands()
        .revoke_evidence(
            TENANT,
            PROJECT,
            REVIEWER_TOKEN,
            &ev1,
            "benchmark harness had stale fixture",
        )
        .await
        .unwrap();
    assert_eq!(receipt1.evidence_id, ev1);
    assert_eq!(receipt1.status, "revoked");
    assert!(!receipt1.already_revoked);
    assert_eq!(receipt1.revoked_by_actor_id, "reviewer");
    assert_eq!(receipt1.invalidated_round_ids, vec![r1_id.clone()]);
    assert!(receipt1.affected_completion_ids.is_empty());
    assert!(!receipt1.selected_completion_affected);
    assert!(!receipt1.downstream_risk);

    // Evidence row is preserved (never deleted) with revocation metadata.
    let ev_row = admin
        .query_one(
            "SELECT status, revoked_at IS NOT NULL, revoked_by_actor_id, revoked_reason
             FROM awr_team.evidence WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
            &[&TENANT, &PROJECT, &ev1],
        )
        .await
        .unwrap();
    assert_eq!(ev_row.get::<_, String>(0), "revoked");
    assert!(ev_row.get::<_, bool>(1));
    assert_eq!(
        ev_row.get::<_, Option<String>>(2).as_deref(),
        Some("reviewer")
    );
    assert_eq!(
        ev_row.get::<_, Option<String>>(3).as_deref(),
        Some("benchmark harness had stale fixture")
    );

    // evidence.inspect surfaces the revoked status and provenance.
    let mut ev_q = query("evidence.inspect");
    ev_q.work_id = Some("a".into());
    ev_q.evidence_id = Some(ev1.clone());
    let inspected_ev = store.query(TENANT, PROJECT, A, ev_q).await.unwrap();
    assert_eq!(inspected_ev["data"]["evidence"]["status"], "revoked");
    assert_eq!(
        inspected_ev["data"]["evidence"]["revoked_by_actor_id"],
        "reviewer"
    );

    // Review round transitioned to invalidated while preserving review_decisions history.
    let round_state: String = admin
        .query_one(
            "SELECT state FROM awr_team.review_rounds WHERE id=$1",
            &[&r1_id],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(round_state, "invalidated");
    let preserved_decisions: i64 = admin
        .query_one(
            "SELECT count(*) FROM awr_team.review_decisions WHERE review_round_id=$1",
            &[&r1_id],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(preserved_decisions, 1);

    // Idempotent second revocation preserves original actor/reason.
    let receipt1_again = store
        .commands()
        .revoke_evidence(TENANT, PROJECT, A, &ev1, "second reason ignored")
        .await
        .unwrap();
    assert!(receipt1_again.already_revoked);
    assert_eq!(receipt1_again.revoked_by_actor_id, "reviewer");
    assert_eq!(
        receipt1_again.revoked_reason,
        "benchmark harness had stale fixture"
    );

    // Revoked evidence cannot open a new review round or complete work.
    let reopen_err = run_err(
        &store,
        A,
        "reopen-revoked",
        "review.open",
        json!({"session_id":"session-a","expected_session_version":"1","evidence_id": ev1}),
    )
    .await;
    assert!(
        matches!(reopen_err, PgError::EvidenceInvalid),
        "{reopen_err:?}"
    );
    let complete_err = run_err(
        &store,
        A,
        "complete-revoked",
        "work.complete",
        json!({"session_id":"session-a","expected_session_version":"1","evidence_id": ev1,"context_complete": true}),
    )
    .await;
    assert!(
        matches!(complete_err, PgError::EvidenceInvalid),
        "{complete_err:?}"
    );

    // 2. Post-completion revocation: historical completion_receipts stays intact,
    // bound review round transitions to invalidated, and work_runtime.recovery_blocked = true.
    let ev2 = submit_evidence(
        &admin,
        &store,
        "exec-rev-2",
        2,
        "ev-rev-2",
        b"artifact-v2",
        None,
        None,
    )
    .await;
    let round2 = run(
        &store,
        A,
        "open-rev-2",
        "review.open",
        json!({"session_id":"session-a","expected_session_version":"1","evidence_id": ev2}),
    )
    .await;
    let r2_id = round2["round_id"].as_str().unwrap().to_string();
    run(
        &store,
        REVIEWER_TOKEN,
        "acc-rev-2",
        "review.accept",
        decision_args(&round2["round_id"], json!({})),
    )
    .await;
    let completed = run(
        &store,
        A,
        "done-rev-2",
        "work.complete",
        json!({"session_id":"session-a","expected_session_version":"1","evidence_id": ev2,"context_complete": true}),
    )
    .await;
    assert_eq!(completed["task_complete"], true);
    let completion_id = completed["receipt_id"].as_str().unwrap().to_string();

    let receipt2 = store
        .commands()
        .revoke_evidence(
            TENANT,
            PROJECT,
            A,
            &ev2,
            "critical vulnerability found in accepted artifact",
        )
        .await
        .unwrap();
    assert_eq!(receipt2.status, "revoked");
    assert_eq!(receipt2.invalidated_round_ids, vec![r2_id.clone()]);
    assert_eq!(
        receipt2.affected_completion_ids,
        vec![completion_id.clone()]
    );
    assert!(receipt2.selected_completion_affected);
    assert!(receipt2.recovery_blocked);
    assert!(receipt2.downstream_risk);

    // Historical completion_receipts row is preserved untouched, and recovery_blocked is flagged.
    let receipt_kept: i64 = admin
        .query_one(
            "SELECT count(*) FROM awr_team.completion_receipts WHERE id=$1",
            &[&completion_id],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(receipt_kept, 1);
    let runtime_row = admin
        .query_one(
            "SELECT selected_completion_id, recovery_blocked FROM awr_team.work_runtime
             WHERE tenant_id=$1 AND project_id=$2 AND scope_id='main' AND work_id='a'",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap();
    assert_eq!(
        runtime_row.get::<_, Option<String>>(0).as_deref(),
        Some(completion_id.as_str())
    );
    assert!(runtime_row.get::<_, bool>(1));

    // Also verify review.decide refuses an open round whose bound evidence was revoked.
    let ev3 = submit_evidence(
        &admin,
        &store,
        "exec-rev-3",
        3,
        "ev-rev-3",
        b"artifact-v3",
        None,
        None,
    )
    .await;
    let round3 = run(
        &store,
        A,
        "open-rev-3",
        "review.open",
        json!({"session_id":"session-a","expected_session_version":"1","evidence_id": ev3}),
    )
    .await;
    store
        .commands()
        .revoke_evidence(TENANT, PROJECT, A, &ev3, "retracted before decision")
        .await
        .unwrap();
    let decide_revoked = run_err(
        &store,
        REVIEWER_TOKEN,
        "decide-revoked-3",
        "review.accept",
        decision_args(&round3["round_id"], json!({})),
    )
    .await;
    assert!(
        matches!(
            decide_revoked,
            PgError::ReviewRequired | PgError::EvidenceInvalid
        ),
        "{decide_revoked:?}"
    );
}

#[tokio::test]
async fn default_two_round_rework_cap_blocks_third_round_opens_escalation_and_requires_authorized_resolution()
 {
    // Governed work with NO explicit budget.rework_cycles uses DEFAULT_REWORK_ROUND_LIMIT = 2.
    assert_eq!(DEFAULT_REWORK_ROUND_LIMIT, 2);
    let governed = candidate("governed_enforce", complete());
    let (_g, admin, _, store) = setup_with_specs(files(&governed)).await;
    seed_actors(&admin).await;

    // Round 1: submit -> open -> reject with blocking finding F1.
    let ev1 = submit_evidence(
        &admin,
        &store,
        "exec-cap-1",
        1,
        "ev-cap-1",
        b"attempt-1",
        None,
        None,
    )
    .await;
    let r1 = run(
        &store,
        A,
        "open-cap-1",
        "review.open",
        json!({"session_id":"session-a","expected_session_version":"1","evidence_id": ev1}),
    )
    .await;
    let rej1 = run(
        &store,
        REVIEWER_TOKEN,
        "ret-cap-1",
        "review.return",
        decision_args(
            &r1["round_id"],
            json!({"findings": [blocking_finding("F1", "Retry path drops pending draft")]}),
        ),
    )
    .await;
    assert_eq!(rej1["state"], "rejected");
    assert!(rej1.get("rework_escalation").is_none());

    // Round 1 -> Rework 1 allowed (1 < 2).
    run(
        &store,
        A,
        "rework-cap-1",
        "work.rework",
        json!({"session_id":"session-a","expected_session_version":"1","round_id": r1["round_id"],"note":"retrying fix"}),
    )
    .await;

    // Round 2: submit -> open -> reject with in-scope blocking finding F2.
    let ev2 = submit_evidence(
        &admin,
        &store,
        "exec-cap-2",
        2,
        "ev-cap-2",
        b"attempt-2",
        None,
        None,
    )
    .await;
    let r2 = run(
        &store,
        A,
        "open-cap-2",
        "review.open",
        json!({"session_id":"session-a","expected_session_version":"1","evidence_id": ev2}),
    )
    .await;
    let mut f2 = blocking_finding("F2", "Still loses draft on disk full");
    f2["scope"] = json!({"kind": "unresolved", "finding_key": "F1"});
    let rej2 = run(
        &store,
        REVIEWER_TOKEN,
        "ret-cap-2",
        "review.return",
        decision_args(&r2["round_id"], json!({"findings": [f2]})),
    )
    .await;
    assert_eq!(rej2["state"], "rejected");

    // 2nd rejection automatically opened a structured rework_escalations row.
    let esc_json = &rej2["rework_escalation"];
    assert_eq!(esc_json["status"], "open");
    assert_eq!(esc_json["rejected_rounds"], 2);
    assert_eq!(esc_json["rework_limit"], 2);
    assert_eq!(
        esc_json["choices"],
        json!(["reduce_scope", "increase_budget", "pause_or_cancel"])
    );
    let summary = esc_json["dispute_summary"].as_str().unwrap();
    assert!(
        summary.contains("F1") && summary.contains("F2"),
        "{summary}"
    );
    let escalation_id = esc_json["escalation_id"].as_str().unwrap().to_string();

    // Round 3 blind rework AND review.open are BOTH blocked, and work NEVER auto-passes.
    let rework_blocked = run_err(
        &store,
        A,
        "rework-cap-2",
        "work.rework",
        json!({"session_id":"session-a","expected_session_version":"1","round_id": r2["round_id"],"note":"blind retry 3"}),
    )
    .await;
    assert!(
        matches!(
            rework_blocked,
            PgError::AdmissionRequired {
                code: "rework_budget_exceeded",
                ..
            }
        ),
        "{rework_blocked:?}"
    );
    let ev3 = submit_evidence(
        &admin,
        &store,
        "exec-cap-3",
        3,
        "ev-cap-3",
        b"attempt-3",
        None,
        None,
    )
    .await;
    let open_blocked = run_err(
        &store,
        A,
        "open-cap-3",
        "review.open",
        json!({"session_id":"session-a","expected_session_version":"1","evidence_id": ev3}),
    )
    .await;
    assert!(
        matches!(
            open_blocked,
            PgError::AdmissionRequired {
                code: "rework_budget_exceeded",
                ..
            }
        ),
        "{open_blocked:?}"
    );
    let complete_blocked = run_err(
        &store,
        A,
        "complete-cap-blocked",
        "work.complete",
        json!({"session_id":"session-a","expected_session_version":"1","evidence_id": ev3,"context_complete": true}),
    )
    .await;
    assert!(
        matches!(
            complete_blocked,
            PgError::FindingsBlock { .. } | PgError::ReviewRequired
        ),
        "{complete_blocked:?}"
    );

    // work.admission exposes the exhausted rework budget and open escalation.
    let admission = admission_read(&store, A, "a").await.unwrap();
    assert_eq!(admission["rework"]["returns"], 2);
    assert_eq!(admission["rework"]["allowed"], 2);
    assert_eq!(admission["rework"]["reassessment_required"], true);
    assert_eq!(
        admission["rework_escalation"]["escalation_id"],
        escalation_id
    );

    // Unauthorized actors (developer/reviewer, system worker, agent bot) CANNOT resolve escalation.
    for (token, label) in [
        (REVIEWER_TOKEN, "developer-reviewer"),
        (RUNNER, "system-worker"),
        (AGENT_TOKEN, "agent-actor"),
    ] {
        let err = store
            .commands()
            .resolve_rework_escalation(
                TENANT,
                PROJECT,
                token,
                &escalation_id,
                "increase_budget",
                "unauthorized override",
            )
            .await
            .unwrap_err();
        assert!(
            matches!(err, PgError::Forbidden),
            "{label} should be forbidden, got {err:?}"
        );
    }

    // Invalid option is rejected even for authorized supervisor.
    let bad_opt = store
        .commands()
        .resolve_rework_escalation(
            TENANT,
            PROJECT,
            A,
            &escalation_id,
            "auto_pass",
            "invalid choice",
        )
        .await
        .unwrap_err();
    assert!(bad_opt.is_invalid_command_fields(), "{bad_opt:?}");

    // Authorized human supervisor resolves with increase_budget -> unlocks round 3 cleanly.
    let resolved = store
        .commands()
        .resolve_rework_escalation(
            TENANT,
            PROJECT,
            A,
            &escalation_id,
            "increase_budget",
            "Granting one more rework round after root cause review",
        )
        .await
        .unwrap();
    assert_eq!(resolved.status, "resolved");
    assert_eq!(resolved.chosen_option.as_deref(), Some("increase_budget"));
    assert_eq!(resolved.decided_by_actor_id.as_deref(), Some("agent"));

    // Double resolution is refused.
    let double_err = store
        .commands()
        .resolve_rework_escalation(
            TENANT,
            PROJECT,
            A,
            &escalation_id,
            "increase_budget",
            "duplicate resolve",
        )
        .await
        .unwrap_err();
    assert!(
        matches!(double_err, PgError::PreconditionsChanged),
        "{double_err:?}"
    );

    // Round 3 rework and review.open now succeed (effective limit = 3).
    run(
        &store,
        A,
        "rework-cap-2-unlocked",
        "work.rework",
        json!({"session_id":"session-a","expected_session_version":"1","round_id": r2["round_id"],"note":"rework after budget increase"}),
    )
    .await;
    let r3 = run(
        &store,
        A,
        "open-cap-3-unlocked",
        "review.open",
        json!({"session_id":"session-a","expected_session_version":"1","evidence_id": ev3}),
    )
    .await;
    assert_eq!(r3["round_index"], 3);

    // Resolving open findings in round 3 approves and allows real completion (no auto-pass).
    let approved3 = run(
        &store,
        REVIEWER_TOKEN,
        "acc-cap-3",
        "review.accept",
        decision_args(
            &r3["round_id"],
            json!({
                "resolutions": [
                    {"finding_key": "F1", "resolution": "Draft persisted atomically"},
                    {"finding_key": "F2", "resolution": "Disk-full path verified with fallback"}
                ]
            }),
        ),
    )
    .await;
    assert_eq!(approved3["state"], "approved");
}

async fn return_revision(admin: &Client, store: &WorkstreamReadStore, index: i64) -> Value {
    let evidence = submit_evidence(
        admin,
        store,
        &format!("revision-{index}"),
        index,
        &format!("evidence-{index}"),
        format!("draft revision {index}").as_bytes(),
        None,
        None,
    )
    .await;
    let opened = run(
        store,
        A,
        &format!("review-{index}"),
        "review.open",
        json!({"session_id":"session-a","expected_session_version":"1","evidence_id":evidence}),
    )
    .await;
    assert_eq!(opened["round_index"], index);
    assert_eq!(opened["state"], "open");
    if index == 3 {
        // The supervisor granted another revision. Only a reviewer can accept its evidence.
        let err = run_err(
            store,
            A,
            "finish-without-review",
            "work.complete",
            json!({"session_id":"session-a","expected_session_version":"1",
                "evidence_id":evidence,"context_complete":true}),
        )
        .await;
        assert!(
            matches!(err, PgError::FindingsBlock { .. } | PgError::ReviewRequired),
            "{err:?}"
        );
    }
    let mut finding = blocking_finding(
        &format!("draft-{index}"),
        "The pending draft disappears after retry",
    );
    if index > 1 {
        finding["scope"] = json!({"kind":"unresolved","finding_key":format!("draft-{}", index-1)});
    }
    let returned = run(
        store,
        REVIEWER_TOKEN,
        &format!("return-{index}"),
        "review.return",
        decision_args(&opened["round_id"], json!({"findings":[finding]})),
    )
    .await;
    assert_eq!(returned["state"], "rejected");
    assert_eq!(returned["reviewer_actor_id"], "reviewer");
    assert_ne!(returned["reviewer_actor_id"], returned["author_actor_id"]);
    returned
}

#[tokio::test]
async fn scoped_rework_resolution_extends_one_round_and_replays_without_another_grant() {
    const OP: &str = "work.rework.resolve";
    for governed in [false, true] {
        let (_guard, admin, _, store) = if governed {
            setup_with_specs(files(&candidate("governed_enforce", complete()))).await
        } else {
            setup().await
        };
        seed_actors(&admin).await;
        let first = return_revision(&admin, &store, 1).await;
        assert!(first["rework_escalation"].is_null());
        let second = return_revision(&admin, &store, 2).await;
        let admission = admission_read(&store, A, "a").await.unwrap();
        let open = &admission["rework_escalation"];
        assert_eq!(open["status"], "open");
        assert_eq!(
            open["escalation_id"],
            second["rework_escalation"]["escalation_id"]
        );
        assert_eq!(admission["can_resolve_rework"], true);
        assert_eq!(admission["rework"]["allowed"], 2);
        assert_eq!(admission["rework"]["reassessment_required"], true);
        assert_eq!(
            admission_read(&store, REVIEWER_TOKEN, "a").await.unwrap()["can_resolve_rework"],
            false
        );

        let args = json!({"escalation_id":open["escalation_id"],"decision":"increase_budget",
            "note":"Allow one revision to persist drafts before retrying."});
        let commands = store.commands();
        let request = command(
            &prepare(&store, A, "a").await,
            "allow-one",
            OP,
            args.clone(),
        );
        for token in [REVIEWER_TOKEN, AGENT_TOKEN, RUNNER, READER_TOKEN] {
            let result = commands
                .execute(TENANT, PROJECT, token, request.clone())
                .await;
            assert!(matches!(result, Err(PgError::Forbidden)), "{result:?}");
        }
        let other = command(
            &prepare(&store, A, "c").await,
            "wrong-work",
            OP,
            args.clone(),
        );
        assert!(matches!(
            commands.execute(TENANT, PROJECT, A, other).await,
            Err(PgError::PreconditionsChanged)
        ));

        let granted = commands
            .execute(TENANT, PROJECT, A, request.clone())
            .await
            .unwrap();
        assert_eq!(granted["replayed"], false);
        let data = &granted["receipt"]["data"];
        let resolution = &data["rework_escalation"];
        assert_eq!(resolution["escalation_id"], open["escalation_id"]);
        assert_eq!(resolution["status"], "resolved");
        assert_eq!(resolution["chosen_option"], "increase_budget");
        assert_eq!(resolution["decision_note"], args["note"]);
        // The workstream fixture names its human project admin "agent".
        assert_eq!(resolution["decided_by_actor_id"], "agent");
        assert_eq!(data["task_complete"], false);
        assert_eq!(data["rework"]["allowed"], 3);
        let replay = commands
            .execute(TENANT, PROJECT, A, request.clone())
            .await
            .unwrap();
        assert_eq!(replay["replayed"], true);
        assert_eq!(replay["receipt"], granted["receipt"]);
        let audit = admin
            .query_one(
                "SELECT target_kind, target_id, actor_id, summary_json
                 FROM awr_team.ops_audit_records
                 WHERE action='work.rework.resolve' AND request_id=$1",
                &[&request.request_id],
            )
            .await
            .unwrap();
        assert_eq!(audit.get::<_, String>(0), "work");
        assert_eq!(audit.get::<_, String>(1), request.work_id);
        assert_eq!(audit.get::<_, String>(2), "agent");
        let summary: Value = audit.get(3);
        assert_eq!(summary["escalation_id"], open["escalation_id"]);
        assert_eq!(summary["decision"], "increase_budget");
        assert!(!summary.to_string().contains(args["note"].as_str().unwrap()));
        let mut changed = request.clone();
        changed.args["decision"] = json!("pause_or_cancel");
        assert!(matches!(
            commands.execute(TENANT, PROJECT, A, changed).await,
            Err(PgError::IdempotencyConflict)
        ));
        let after = admission_read(&store, A, "a").await.unwrap();
        assert_eq!(after["rework"]["returns"], 2);
        assert_eq!(after["rework"]["allowed"], 3);
        assert_eq!(after["rework"]["reassessment_required"], false);
        assert!(after["rework_escalation"].is_null());

        run(
            &store,
            A,
            "revise-draft",
            "work.rework",
            json!({"session_id":"session-a","expected_session_version":"1",
                "round_id":second["round_id"],"note":"Persisting drafts before retry"}),
        )
        .await;
        let third = return_revision(&admin, &store, 3).await;
        let pending = &third["rework_escalation"];
        assert_eq!(pending["status"], "open");
        assert_ne!(pending["escalation_id"], open["escalation_id"]);
        // An exact retry still returns its historical receipt while the new decision is pending.
        let historical = commands.execute(TENANT, PROJECT, A, request).await.unwrap();
        assert_eq!(historical["replayed"], true);
        assert_eq!(historical["receipt"], granted["receipt"]);
        let stale = run_err(&store, A, "reuse-old-grant", OP, args).await;
        assert!(matches!(stale, PgError::PreconditionsChanged), "{stale:?}");
        let latest = admission_read(&store, A, "a").await.unwrap();
        assert_eq!(
            latest["rework_escalation"]["escalation_id"],
            pending["escalation_id"]
        );
        assert_eq!(latest["rework"]["returns"], 3);
        assert_eq!(latest["rework"]["allowed"], 3);
        assert_eq!(latest["rework"]["reassessment_required"], true);
        let fourth = run_err(
            &store,
            A,
            "revise-again",
            "work.rework",
            json!({"session_id":"session-a","expected_session_version":"1",
                "round_id":third["round_id"],"note":"Retrying the revised draft"}),
        )
        .await;
        assert!(
            matches!(
                fourth,
                PgError::AdmissionRequired {
                    code: "rework_budget_exceeded",
                    ..
                }
            ),
            "{fourth:?}"
        );

        // Recreate an older task with three actual returns but no stored
        // escalation history. One decision must allow exactly round four.
        let removed = admin
            .execute(
                "DELETE FROM awr_team.rework_escalations
                 WHERE tenant_id=$1 AND project_id=$2 AND work_id='a'",
                &[&TENANT, &PROJECT],
            )
            .await
            .unwrap();
        assert_eq!(removed, 2);
        let overdue = admission_read(&store, A, "a").await.unwrap();
        assert_eq!(overdue["rework"]["returns"], 3);
        assert_eq!(overdue["rework"]["allowed"], 2);
        assert_eq!(overdue["rework_escalation_basis"], "recorded_rejections");
        let extended = run(
            &store,
            A,
            "allow-after-old-returns",
            OP,
            json!({"escalation_id":overdue["rework_escalation"]["escalation_id"],
                "decision":"increase_budget","note":"Check draft recovery once more."}),
        )
        .await;
        assert_eq!(extended["rework"]["allowed"], 4);
        assert_eq!(extended["rework"]["reassessment_required"], false);
        let returned = return_revision(&admin, &store, 4).await;
        assert_eq!(returned["rework_escalation"]["rejected_rounds"], 4);
        assert_eq!(returned["rework_escalation"]["rework_limit"], 4);
    }
}

#[tokio::test]
async fn rework_resolution_refuses_an_open_escalation_from_a_replaced_scope() {
    let mut governed = candidate("governed_enforce", complete());
    let (_guard, admin, db, store) = setup_with_specs(files(&governed)).await;
    seed_actors(&admin).await;
    return_revision(&admin, &store, 1).await;
    return_revision(&admin, &store, 2).await;
    let original = admission_read(&store, A, "a").await.unwrap();
    let id = original["rework_escalation"]["escalation_id"]
        .as_str()
        .unwrap();
    governed.works[0].definition.as_mut().unwrap().budget =
        Some(serde_json::from_value(json!({"rework_cycles":4})).unwrap());
    publish(&db, Some(&governed)).await.unwrap();
    let current = admission_read(&store, A, "a").await.unwrap();
    assert_ne!(
        current["binding_fingerprint"],
        original["binding_fingerprint"]
    );
    let stale = run_err(
        &store,
        A,
        "outdated-scope",
        "work.rework.resolve",
        json!({"escalation_id":id,"decision":"increase_budget","note":"Retry persistence checks"}),
    )
    .await;
    assert!(matches!(stale, PgError::PreconditionsChanged), "{stale:?}");
    let saved = store
        .commands()
        .list_rework_escalations(TENANT, PROJECT, A, "a")
        .await
        .unwrap();
    assert_eq!(saved[0].escalation_id, id);
    assert_eq!(saved[0].status, "open");
}

#[tokio::test]
async fn escalation_resolved_with_pause_or_reduce_scope_never_unlocks_old_scope_or_auto_passes() {
    let governed = candidate("governed_enforce", complete());
    let (_g, admin, _, store) = setup_with_specs(files(&governed)).await;
    seed_actors(&admin).await;

    let ev1 = submit_evidence(&admin, &store, "exec-p-1", 1, "ev-p-1", b"p1", None, None).await;
    let r1 = run(
        &store,
        A,
        "open-p-1",
        "review.open",
        json!({"session_id":"session-a","expected_session_version":"1","evidence_id": ev1}),
    )
    .await;
    run(
        &store,
        REVIEWER_TOKEN,
        "ret-p-1",
        "review.return",
        decision_args(
            &r1["round_id"],
            json!({"findings": [blocking_finding("P1", "Fails criterion")]}),
        ),
    )
    .await;
    let ev2 = submit_evidence(&admin, &store, "exec-p-2", 2, "ev-p-2", b"p2", None, None).await;
    let r2 = run(
        &store,
        A,
        "open-p-2",
        "review.open",
        json!({"session_id":"session-a","expected_session_version":"1","evidence_id": ev2}),
    )
    .await;
    let mut p2 = blocking_finding("P2", "Still fails criterion");
    p2["scope"] = json!({"kind": "unresolved", "finding_key": "P1"});
    let rej2 = run(
        &store,
        REVIEWER_TOKEN,
        "ret-p-2",
        "review.return",
        decision_args(&r2["round_id"], json!({"findings": [p2]})),
    )
    .await;
    let esc_id = rej2["rework_escalation"]["escalation_id"]
        .as_str()
        .unwrap()
        .to_string();

    let resolved = store
        .commands()
        .resolve_rework_escalation(
            TENANT,
            PROJECT,
            A,
            &esc_id,
            "pause_or_cancel",
            "Pausing work pending product re-scoping",
        )
        .await
        .unwrap();
    assert_eq!(resolved.chosen_option.as_deref(), Some("pause_or_cancel"));

    // Blind review.open remains blocked under the old scope (never auto-passed).
    let still_blocked = run_err(
        &store,
        A,
        "open-p-3",
        "review.open",
        json!({"session_id":"session-a","expected_session_version":"1","evidence_id": ev2}),
    )
    .await;
    assert!(
        matches!(
            still_blocked,
            PgError::AdmissionRequired {
                code: "rework_budget_exceeded",
                ..
            }
        ),
        "{still_blocked:?}"
    );
}

#[tokio::test]
async fn file_level_rereview_scope_defers_untouched_non_security_and_keeps_changed_and_security_blocking()
 {
    // Allow enough rework rounds to test all file-level delta scope cases in one flow.
    let mut governed = candidate("governed_enforce", complete());
    governed.works[0].definition.as_mut().unwrap().budget =
        Some(serde_json::from_value(json!({"rework_cycles": 5})).unwrap());
    let (_g, admin, _, store) = setup_with_specs(files(&governed)).await;
    seed_actors(&admin).await;

    // Round 1 touches src/retry.rs and src/unrelated.rs.
    let ev1 = submit_evidence(
        &admin,
        &store,
        "exec-delta-1",
        1,
        "ev-delta-1",
        b"round-1",
        Some(json!(["src/retry.rs", "src/unrelated.rs"])),
        None,
    )
    .await;
    let r1 = run(
        &store,
        A,
        "open-delta-1",
        "review.open",
        json!({"session_id":"session-a","expected_session_version":"1","evidence_id": ev1}),
    )
    .await;
    run(
        &store,
        REVIEWER_TOKEN,
        "ret-delta-1",
        "review.return",
        decision_args(
            &r1["round_id"],
            json!({"findings": [blocking_finding("F1", "Retry backoff bug")]}),
        ),
    )
    .await;
    run(
        &store,
        A,
        "rework-delta-1",
        "work.rework",
        json!({"session_id":"session-a","expected_session_version":"1","round_id": r1["round_id"],"note":"fix src/retry.rs"}),
    )
    .await;

    // Round 2 only changes src/retry.rs (observed_paths on exec-delta-2).
    let ev2 = submit_evidence(
        &admin,
        &store,
        "exec-delta-2",
        2,
        "ev-delta-2",
        b"round-2-retry-only",
        Some(json!(["src/retry.rs"])),
        None,
    )
    .await;
    let r2 = run(
        &store,
        A,
        "open-delta-2",
        "review.open",
        json!({"session_id":"session-a","expected_session_version":"1","evidence_id": ev2}),
    )
    .await;
    assert_eq!(r2["re_review"]["changed_files"], json!(["src/retry.rs"]));
    let stored_changed: Option<Value> = admin
        .query_one(
            "SELECT changed_files_json FROM awr_team.review_rounds WHERE id=$1",
            &[&r2["round_id"].as_str().unwrap()],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(stored_changed, Some(json!(["src/retry.rs"])));

    // 1. A non-security Delta finding on untouched src/unrelated.rs is downgraded to deferred
    //    and therefore cannot return the work by itself.
    let mut untouched_delta = blocking_finding("D-UNTOUCHED", "Refactor helper in untouched file");
    untouched_delta["scope"] = json!({"kind": "delta", "path": "src/unrelated.rs"});
    let refused_untouched = run_err(
        &store,
        REVIEWER_TOKEN,
        "ret-untouched",
        "review.return",
        decision_args(
            &r2["round_id"],
            json!({"findings": [untouched_delta.clone()]}),
        ),
    )
    .await;
    assert!(
        matches!(refused_untouched, PgError::FindingsBlock { .. }),
        "{refused_untouched:?}"
    );

    // 2. A Delta finding on changed src/retry.rs STAYS blocking and returns the work,
    //    while the untouched-file Delta finding beside it is recorded as non_blocking/deferred.
    let mut changed_delta = blocking_finding("D-CHANGED", "Regression in src/retry.rs");
    changed_delta["scope"] = json!({"kind": "delta", "path": "src/retry.rs"});
    let returned2 = run(
        &store,
        REVIEWER_TOKEN,
        "ret-delta-2",
        "review.return",
        decision_args(
            &r2["round_id"],
            json!({"findings": [changed_delta, untouched_delta]}),
        ),
    )
    .await;
    assert_eq!(returned2["state"], "rejected");
    assert_eq!(
        returned2["findings"]["recorded"][0]["finding_key"],
        "D-CHANGED"
    );
    assert_eq!(returned2["findings"]["recorded"][0]["severity"], "blocking");
    assert_eq!(
        returned2["findings"]["recorded"][0]["disposition"],
        "returns_work"
    );
    assert_eq!(
        returned2["findings"]["recorded"][1]["finding_key"],
        "D-UNTOUCHED"
    );
    assert_eq!(
        returned2["findings"]["recorded"][1]["severity"],
        "non_blocking"
    );
    assert_eq!(
        returned2["findings"]["recorded"][1]["disposition"],
        "deferred"
    );
    assert!(
        returned2["findings"]["recorded"][1]["basis"]
            .as_str()
            .unwrap()
            .contains("src/unrelated.rs")
    );

    // 3. Round 3: execution observes ["src/retry.rs", "src/helper.rs"];
    //    declared changed_files ["src/retry.rs", "src/not_observed.rs"] is intersected
    //    with evidence observed paths -> ["src/retry.rs"].
    let ev3 = submit_evidence(
        &admin,
        &store,
        "exec-delta-3",
        3,
        "ev-delta-3",
        b"round-3-security-check",
        Some(json!(["src/retry.rs", "src/helper.rs"])),
        None,
    )
    .await;
    let r3 = run(
        &store,
        A,
        "open-delta-3",
        "review.open",
        json!({
            "session_id": "session-a",
            "expected_session_version": "1",
            "evidence_id": ev3,
            "changed_files": ["src/retry.rs", "src/not_observed.rs"]
        }),
    )
    .await;
    assert_eq!(r3["re_review"]["changed_files"], json!(["src/retry.rs"]));

    // 4. Security and DataLoss findings on untouched src/unrelated.rs ALWAYS stay blocking!
    let sec_finding = json!({
        "finding_key": "SEC-UNTOUCHED",
        "summary": "SQL injection in untouched file",
        "risk": {"kind": "security", "reasoning": "Unsanitized query interpolation"},
        "scope": {"kind": "delta", "path": "src/unrelated.rs"}
    });
    let dl_finding = json!({
        "finding_key": "DL-UNTOUCHED",
        "summary": "Unflushed write causes data loss in untouched file",
        "risk": {"kind": "data_loss", "reasoning": "Crash truncates WAL file"},
        "scope": {"kind": "delta", "path": "src/unrelated.rs"}
    });
    let returned3 = run(
        &store,
        REVIEWER_TOKEN,
        "ret-delta-3",
        "review.return",
        decision_args(
            &r3["round_id"],
            json!({"findings": [sec_finding, dl_finding]}),
        ),
    )
    .await;
    assert_eq!(returned3["state"], "rejected");
    assert_eq!(returned3["findings"]["recorded"][0]["severity"], "blocking");
    assert_eq!(returned3["findings"]["recorded"][1]["severity"], "blocking");
}

#[tokio::test]
async fn independent_vs_simulated_review_distinction_remains_strictly_enforced() {
    // 1. Under independent policy, author == reviewer is rejected with AuthorCannotReview.
    let governed = candidate("governed_enforce", complete());
    let (_g, admin, db, store) = setup_with_specs(files(&governed)).await;
    seed_actors(&admin).await;
    admin
        .batch_execute(
            "UPDATE awr_team.project_memberships
             SET independent_review=true, membership_version=membership_version+1
             WHERE actor_id='agent'",
        )
        .await
        .unwrap();
    let ev = submit_evidence(
        &admin,
        &store,
        "exec-ind-1",
        1,
        "ev-ind-1",
        b"ind-artifact",
        None,
        None,
    )
    .await;
    let round = run(
        &store,
        A,
        "open-ind-1",
        "review.open",
        json!({"session_id":"session-a","expected_session_version":"1","evidence_id": ev}),
    )
    .await;
    let self_approve = run_err(
        &store,
        A,
        "self-approve-ind",
        "review.accept",
        json!({
            "session_id": "session-a",
            "expected_session_version": "1",
            "round_id": round["round_id"],
            "reason": "attempting self approval"
        }),
    )
    .await;
    assert!(
        matches!(self_approve, PgError::AuthorCannotReview),
        "{self_approve:?}"
    );

    // 2. Under simulated multi-agent policy, simulated review explicitly tags
    //    human_approval: false and team_independent_acceptance: false.
    admin
        .batch_execute(
            "UPDATE awr_team.actors SET kind='agent' WHERE id IN ('agent','reviewer');
             UPDATE awr_team.actors SET kind='human' WHERE id='runner';
             UPDATE awr_team.project_memberships SET agent_review=true, membership_version=membership_version+1
               WHERE actor_id IN ('agent','reviewer');
             UPDATE awr_team.project_memberships SET role='admin' WHERE actor_id='runner';
             UPDATE awr_team.workstream_grants SET can_manage=true, can_reconcile_execution=true WHERE client_id='cli-runner';
             INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status) VALUES
               ('reader-tenant','person-author','agent','Sim Author','active'),
               ('reader-tenant','person-reviewer','agent','Sim Reviewer','active')
               ON CONFLICT DO NOTHING;
             INSERT INTO awr_team.project_memberships(tenant_id,project_id,actor_id,role) VALUES
               ('reader-tenant','reader-project','person-author','developer'),
               ('reader-tenant','reader-project','person-reviewer','developer')
               ON CONFLICT DO NOTHING;
             UPDATE awr_team.persons
               SET member_identity='{\"kind\":\"simulated_member\",\"controller_ref\":\"ctrl-1\"}'
               WHERE id='person-author';
             INSERT INTO awr_team.persons(tenant_id,project_id,id,display_name,status,member_identity) VALUES
               ('reader-tenant','reader-project','person-reviewer','Sim Reviewer','active','{\"kind\":\"simulated_member\",\"controller_ref\":\"ctrl-1\"}'),
               ('reader-tenant','reader-project','runner','Supervisor','active',NULL)
               ON CONFLICT DO NOTHING;
             INSERT INTO awr_team.person_agent_bindings(tenant_id,project_id,id,person_id,agent_id,status) VALUES
               ('reader-tenant','reader-project','bind-reviewer','person-reviewer','reviewer','active')
               ON CONFLICT DO NOTHING;",
        )
        .await
        .unwrap();
    for (id, member, actor, client, binding) in [
        (
            "sim-auth-1",
            "person-author",
            "agent",
            "cli-a",
            "bind-agent",
        ),
        (
            "sim-rev-1",
            "person-reviewer",
            "reviewer",
            "cli-reviewer",
            "bind-reviewer",
        ),
    ] {
        AuthorizationStore::from_config(common::with_app_role(&common::test_config(), &db))
            .issue(
                TENANT,
                PROJECT,
                &IssueAuthorizationRequest {
                    request_key: id.into(),
                    authorization: AgentAuthorization {
                        id: id.into(),
                        authorizer_person_id: PersonId::new("runner").unwrap(),
                        responsible_person_id: PersonId::new(member).unwrap(),
                        subject_kind: ExecutionSubjectKind::Agent,
                        subject_id: actor.into(),
                        client_id: client.into(),
                        session_id: None,
                        model_id: None,
                        scope: AuthorizationScope::Project {
                            project_id: PROJECT.into(),
                        },
                        actions: BTreeSet::from([
                            AuthorizedAction::Inspect,
                            AuthorizedAction::StartWork,
                            AuthorizedAction::ClaimCoordination,
                            AuthorizedAction::Review,
                        ]),
                        expires_at_ms: None,
                        status: AuthorizationStatus::Active,
                        revoked_at_ms: None,
                        revoked_by: None,
                        verifiable_capabilities: vec![],
                        self_reported_skill_hints: vec![],
                        parent_authorization_id: None,
                        maintainer_person_id: None,
                        created_at_ms: 1000,
                        binding_id: Some(binding.into()),
                    },
                },
            )
            .await
            .unwrap();
    }
    let row = admin
        .query_one(
            "SELECT contract_json FROM awr_team.work_contracts
             WHERE tenant_id=$1 AND project_id=$2 AND scope_id='main' AND work_id='a'",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap();
    let mut contract: WorkContract = serde_json::from_value(row.get(0)).unwrap();
    contract.codec = WorkContract::CODEC_V4.into();
    contract.completion_policy = "caller_managed_execution_and_simulated_member_review".into();
    contract.execution_settlement = Some(awr_team::ExecutionSettlementPolicy {
        mode: awr_team::ExecutionSettlementMode::IndependentWorkspaceV1,
        workspace_id: "sim-ws".into(),
    });
    contract.scope_paths = vec!["src/api".into()];
    let hash = contract.hash().unwrap();
    let contract_val = serde_json::to_value(&contract).unwrap();
    let _ = WorkstreamBundle::CODEC;
    admin
        .execute(
            "UPDATE awr_team.work_contracts SET contract_json=$1, contract_hash=$2
             WHERE tenant_id=$3 AND project_id=$4 AND scope_id='main' AND work_id='a'",
            &[&contract_val, &hash, &TENANT, &PROJECT],
        )
        .await
        .unwrap();

    // Approve admission so simulated author can claim and execute.
    approve_work(&store, RUNNER, "a", "admit-sim")
        .await
        .unwrap();
    let claim = run(
        &store,
        A,
        "sim-claim",
        "claim.acquire",
        json!({"session_id":"session-a","expected_session_version":"1","expected_work_version":"0","ttl_seconds":600}),
    )
    .await;
    let p = prepare(&store, A, "a").await;
    let intent = run(
        &store,
        A,
        "sim-prepare",
        "execution.prepare",
        json!({
            "session_id":"session-a","expected_session_version":"1",
            "claim_id":claim["claim_id"],"expected_fence":claim["fence"],
            "expected_lease_version":claim["lease_version"],
            "expected_work_version":p["data"]["runtime"]["work_version"],
            "input_digest":INPUT,"declared_scope":["src/api"]
        }),
    )
    .await;
    let p2 = prepare(&store, A, "a").await;
    let started = run(
        &store,
        A,
        "sim-start",
        "execution.start",
        json!({
            "session_id":"session-a","expected_session_version":"1",
            "execution_id":intent["execution_id"],"expected_execution_version":intent["execution_version"],
            "claim_id":claim["claim_id"],"expected_fence":claim["fence"],
            "expected_lease_version":claim["lease_version"],
            "expected_work_version":p2["data"]["runtime"]["work_version"],
            "execution_mode":"caller_managed"
        }),
    )
    .await;
    let artifact_bytes = b"simulated-result-bytes";
    let result_digest = hex_encode(&sha2::Sha256::digest(artifact_bytes));
    run(
        &store,
        A,
        "sim-report",
        "execution.report",
        json!({
            "session_id":"session-a","expected_session_version":"1",
            "execution_id":intent["execution_id"],"expected_execution_version":started["execution_version"],
            "outcome":"succeeded","output_digest":result_digest,
            "observed_paths":["src/api/handler.rs"],"note":"simulated execution succeeded",
            "workspace_settlement":{
                "workspace_id":"sim-ws","input_digest":INPUT,"environment_digest":"c".repeat(64),
                "claim_id":claim["claim_id"],"expected_fence":claim["fence"],
                "expected_lease_version":claim["lease_version"],
                "executor_stopped":true,"no_external_effects":true
            }
        }),
    )
    .await;
    let sim_ev = run(
        &store,
        A,
        "sim-ev",
        "evidence.submit",
        json!({
            "session_id":"session-a","expected_session_version":"1",
            "payload":{"passed":true,"output_digest":result_digest},
            "artifact_hex":hex_encode(artifact_bytes),
            "input_digest":INPUT,"dirty_tree":false,
            "execution_id":intent["execution_id"]
        }),
    )
    .await;
    let sim_round = run(
        &store,
        A,
        "sim-open",
        "review.open",
        json!({"session_id":"session-a","expected_session_version":"1","evidence_id":sim_ev["evidence_id"]}),
    )
    .await;
    let sim_decided = run(
        &store,
        REVIEWER_TOKEN,
        "sim-decide",
        "review.decide",
        json!({
            "session_id":"session-reviewer","expected_session_version":"1",
            "round_id":sim_round["round_id"],"decision":"approve",
            "reason":"simulated reviewer verified output"
        }),
    )
    .await;
    assert_eq!(sim_decided["state"], "approved");
    assert_eq!(
        sim_decided["independence_kind"],
        "simulated_member_independent"
    );
    assert_eq!(sim_decided["human_approval"], false);
    assert_eq!(sim_decided["team_independent_acceptance"], false);
}

#[tokio::test]
async fn decide_rejects_revoked_evidence_and_reduce_scope_requires_new_binding_and_file_digests_diff()
 {
    let governed = candidate("governed_enforce", complete());
    let (_g, admin, db, store) = setup_with_specs(files(&governed)).await;
    seed_actors(&admin).await;

    // 1. Round 1 with file_digests: both src/retry.rs and src/unrelated.rs recorded.
    let ev1 = submit_evidence(
        &admin,
        &store,
        "exec-edge-1",
        1,
        "ev-edge-1",
        b"edge-v1",
        None,
        Some(json!({
            "file_digests": {
                "src/retry.rs": "1".repeat(64),
                "src/unrelated.rs": "2".repeat(64)
            }
        })),
    )
    .await;
    let r1 = run(
        &store,
        A,
        "open-edge-1",
        "review.open",
        json!({"session_id":"session-a","expected_session_version":"1","evidence_id": ev1}),
    )
    .await;
    run(
        &store,
        REVIEWER_TOKEN,
        "ret-edge-1",
        "review.return",
        decision_args(
            &r1["round_id"],
            json!({"findings": [blocking_finding("E1", "Retry fails under load")]}),
        ),
    )
    .await;

    // 2. Round 2 changes ONLY src/retry.rs digest; src/unrelated.rs digest is unchanged.
    let ev2 = submit_evidence(
        &admin,
        &store,
        "exec-edge-2",
        2,
        "ev-edge-2",
        b"edge-v2",
        None,
        Some(json!({
            "file_digests": {
                "src/retry.rs": "3".repeat(64),
                "src/unrelated.rs": "2".repeat(64)
            }
        })),
    )
    .await;
    let r2 = run(
        &store,
        A,
        "open-edge-2",
        "review.open",
        json!({"session_id":"session-a","expected_session_version":"1","evidence_id": ev2}),
    )
    .await;
    assert_eq!(r2["re_review"]["changed_files"], json!(["src/retry.rs"]));

    // 3. If ev2 is revoked directly in DB while r2 is still 'open', review.decide explicitly
    //    rejects referencing revoked evidence with PgError::EvidenceInvalid.
    let ev_rev_open = submit_evidence(
        &admin,
        &store,
        "exec-edge-open",
        3,
        "ev-edge-open",
        b"edge-open",
        None,
        None,
    )
    .await;
    let r_open = run(
        &store,
        A,
        "open-edge-open",
        "review.open",
        json!({"session_id":"session-a","expected_session_version":"1","evidence_id": ev_rev_open}),
    )
    .await;
    admin
        .execute(
            "UPDATE awr_team.evidence
             SET status='revoked', revoked_at=clock_timestamp(),
                 revoked_by_actor_id='agent', revoked_reason='revoked while round still open'
             WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
            &[&TENANT, &PROJECT, &ev_rev_open],
        )
        .await
        .unwrap();
    let decide_err = run_err(
        &store,
        REVIEWER_TOKEN,
        "decide-open-revoked",
        "review.decide",
        json!({
            "session_id": "session-reviewer",
            "expected_session_version": "1",
            "round_id": r_open["round_id"],
            "decision": "approve",
            "reason": "must reject revoked evidence"
        }),
    )
    .await;
    assert!(
        matches!(decide_err, PgError::EvidenceInvalid),
        "{decide_err:?}"
    );

    // 4. Reject a fresh round 2 to trigger the 2-round escalation, check list_rework_escalations,
    //    resolve with reduce_scope (does NOT unlock old binding), then publish reduced scope.
    let r2b = run(
        &store,
        A,
        "open-edge-2b",
        "review.open",
        json!({"session_id":"session-a","expected_session_version":"1","evidence_id": ev2}),
    )
    .await;
    let mut e2 = blocking_finding("E2", "Still broken in src/retry.rs");
    e2["scope"] = json!({"kind": "delta", "path": "src/retry.rs"});
    let rej2 = run(
        &store,
        REVIEWER_TOKEN,
        "ret-edge-2b",
        "review.return",
        decision_args(&r2b["round_id"], json!({"findings": [e2]})),
    )
    .await;
    let esc_id = rej2["rework_escalation"]["escalation_id"]
        .as_str()
        .unwrap()
        .to_string();

    let listed = store
        .commands()
        .list_rework_escalations(TENANT, PROJECT, A, "a")
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].escalation_id, esc_id);
    assert_eq!(listed[0].status, "open");

    // Resolve with reduce_scope: stays blocked under the old governance binding.
    let resolved = store
        .commands()
        .resolve_rework_escalation(
            TENANT,
            PROJECT,
            A,
            &esc_id,
            "reduce_scope",
            "Narrowing deliverable before retrying",
        )
        .await
        .unwrap();
    assert_eq!(resolved.chosen_option.as_deref(), Some("reduce_scope"));
    let still_blocked = run_err(
        &store,
        A,
        "open-old-scope",
        "review.open",
        json!({"session_id":"session-a","expected_session_version":"1","evidence_id": ev2}),
    )
    .await;
    assert!(matches!(
        still_blocked,
        PgError::AdmissionRequired {
            code: "rework_budget_exceeded",
            ..
        }
    ));

    // Publishing the reduced scope produces a new governance_binding, cleanly allowing a fresh round.
    let mut reduced = governed.clone();
    reduced.works[0].definition.as_mut().unwrap().deliverable =
        Some("Reduced failure mode list".into());
    publish(&db, Some(&reduced)).await.unwrap();
    let fresh = run(
        &store,
        A,
        "open-reduced-scope",
        "review.open",
        json!({"session_id":"session-a","expected_session_version":"1","evidence_id": ev2}),
    )
    .await;
    assert_eq!(fresh["state"], "open");
}
