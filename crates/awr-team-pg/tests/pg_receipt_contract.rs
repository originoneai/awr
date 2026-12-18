#![cfg(feature = "pg-tests")]
mod common;
#[path = "fixtures/workstream_access.rs"]
mod fixture;

use awr_core::{
    AgentAuthorization, AuthorizationScope, AuthorizationStatus, AuthorizedAction,
    ExecutionSubjectKind, Id, IssueAuthorizationRequest, PersonId,
};
use awr_team::{
    DraftChange, DraftDefinitionState, DraftOpKind, OrdinaryPlanningSelfApprovePolicy, TaskDraft,
};
use awr_team_pg::{
    AuthorizationStore, EXPECTED_SCHEMA_VERSION, PgError, PlanningDraftRequest,
    PlanningSuggestRequest, SourceStore, UpdateRecordRequest, check_schema, migrate,
    workstream_credential_hash,
};
use fixture::*;
use serde_json::json;
use std::collections::BTreeSet;

const ALICE_AGENT_1: &str =
    "awr1.alice-a1.1111111111111111111111111111111111111111111111111111111111111111";
const ALICE_AGENT_2: &str =
    "awr1.alice-a2.2222222222222222222222222222222222222222222222222222222222222222";
const BOB_HUMAN: &str =
    "awr1.bob-hum1.3333333333333333333333333333333333333333333333333333333333333333";
const BOB_AGENT: &str =
    "awr1.bob-agt1.4444444444444444444444444444444444444444444444444444444444444444";

async fn counts(admin: &tokio_postgres::Client) -> (i64, i64, i64, i64) {
    let row = admin
        .query_one(
            "SELECT (SELECT count(*) FROM awr_team.sessions),
                    (SELECT count(*) FROM awr_team.checkpoints),
                    (SELECT count(*) FROM awr_team.events),
                    (SELECT count(*) FROM awr_team.operations)",
            &[],
        )
        .await
        .unwrap();
    (row.get(0), row.get(1), row.get(2), row.get(3))
}

#[allow(clippy::too_many_arguments)]
async fn issue_agent_grant(
    db: &str,
    grant_id: &str,
    person_id: &str,
    agent_id: &str,
    client_id: &str,
    binding_id: &str,
    scope: AuthorizationScope,
    actions: &[AuthorizedAction],
) {
    let authorization = AgentAuthorization {
        id: grant_id.into(),
        authorizer_person_id: PersonId::new(person_id).unwrap(),
        responsible_person_id: PersonId::new(person_id).unwrap(),
        subject_kind: ExecutionSubjectKind::Agent,
        subject_id: agent_id.into(),
        client_id: client_id.into(),
        session_id: None,
        model_id: None,
        scope,
        actions: actions.iter().copied().collect::<BTreeSet<_>>(),
        expires_at_ms: None,
        status: AuthorizationStatus::Active,
        revoked_at_ms: None,
        revoked_by: None,
        verifiable_capabilities: vec![],
        self_reported_skill_hints: vec![],
        parent_authorization_id: None,
        maintainer_person_id: None,
        created_at_ms: 1000,
        binding_id: Some(binding_id.into()),
    };
    AuthorizationStore::from_config(common::with_app_role(&common::test_config(), db))
        .issue(
            TENANT,
            PROJECT,
            &IssueAuthorizationRequest {
                request_key: format!("issue-{grant_id}"),
                authorization,
            },
        )
        .await
        .unwrap();
}

async fn setup_member_identities(admin: &tokio_postgres::Client, db: &str) {
    enable_writes(admin).await;
    admin
        .batch_execute(
            "INSERT INTO awr_team.persons(tenant_id,project_id,id,display_name,status) VALUES
                ('reader-tenant','reader-project','agent','Alice Human','active'),
                ('reader-tenant','reader-project','bob','Bob Human','active');
             INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status) VALUES
                ('reader-tenant','alice-agent-1','agent','Alice Agent 1','active'),
                ('reader-tenant','alice-agent-2','agent','Alice Agent 2','active'),
                ('reader-tenant','bob','human','Bob Human','active'),
                ('reader-tenant','bob-agent','agent','Bob Agent','active');
             INSERT INTO awr_team.project_memberships(tenant_id,project_id,actor_id,role) VALUES
                ('reader-tenant','reader-project','alice-agent-1','admin'),
                ('reader-tenant','reader-project','alice-agent-2','admin'),
                ('reader-tenant','reader-project','bob','admin'),
                ('reader-tenant','reader-project','bob-agent','admin');
             INSERT INTO awr_team.person_agent_bindings(tenant_id,project_id,id,person_id,agent_id,status) VALUES
                ('reader-tenant','reader-project','bind-alice-1','agent','alice-agent-1','active'),
                ('reader-tenant','reader-project','bind-alice-2','agent','alice-agent-2','active'),
                ('reader-tenant','reader-project','bind-bob-1','bob','bob-agent','active');",
        )
        .await
        .unwrap();

    let ws1 = Id::from(1).to_string();
    let ws2 = Id::from(2).to_string();
    for (cred_id, actor_id, client_id, token) in [
        ("alice-a1", "alice-agent-1", "cli-alice-1", ALICE_AGENT_1),
        ("alice-a2", "alice-agent-2", "cli-alice-2", ALICE_AGENT_2),
        ("bob-hum1", "bob", "cli-bob-human", BOB_HUMAN),
        ("bob-agt1", "bob-agent", "cli-bob-agent", BOB_AGENT),
    ] {
        let hash = workstream_credential_hash(token).unwrap();
        admin
            .execute(
                "INSERT INTO awr_team.credentials(tenant_id,id,actor_id,client_id,secret_hash)
                 VALUES($1,$2,$3,$4,$5)",
                &[&TENANT, &cred_id, &actor_id, &client_id, &hash],
            )
            .await
            .unwrap();
        for stream in [&ws1, &ws2] {
            admin
                .execute(
                    "INSERT INTO awr_team.workstream_grants(tenant_id,project_id,actor_id,client_id,workstream_id,authority_version,can_read,can_write,active)
                     VALUES($1,$2,$3,$4,$5,1,true,true,true)",
                    &[&TENANT, &PROJECT, &actor_id, &client_id, stream],
                )
                .await
                .unwrap();
        }
    }
    // Give human Alice's second client (B: actor='agent', client='cli-b') read/write on ws1 as well.
    admin
        .execute(
            "INSERT INTO awr_team.workstream_grants(tenant_id,project_id,actor_id,client_id,workstream_id,authority_version,can_read,can_write,active)
             VALUES($1,$2,'agent','cli-b',$3,1,true,true,true)
             ON CONFLICT (tenant_id,project_id,actor_id,client_id,workstream_id)
             DO UPDATE SET can_read=true,can_write=true,active=true",
            &[&TENANT, &PROJECT, &ws1],
        )
        .await
        .unwrap();
    // Give human Alice's primary client (A) write on ws2 too so project planning ops work cleanly.
    admin
        .execute(
            "INSERT INTO awr_team.workstream_grants(tenant_id,project_id,actor_id,client_id,workstream_id,authority_version,can_read,can_write,active)
             VALUES($1,$2,'agent','cli-a',$3,1,true,true,true)
             ON CONFLICT (tenant_id,project_id,actor_id,client_id,workstream_id)
             DO UPDATE SET can_read=true,can_write=true,active=true",
            &[&TENANT, &PROJECT, &ws2],
        )
        .await
        .unwrap();

    let project_scope = AuthorizationScope::Project {
        project_id: PROJECT.into(),
    };
    issue_agent_grant(
        db,
        "grant-alice-1",
        "agent",
        "alice-agent-1",
        "cli-alice-1",
        "bind-alice-1",
        project_scope.clone(),
        &[
            AuthorizedAction::Inspect,
            AuthorizedAction::StartWork,
            AuthorizedAction::EditPlanning,
        ],
    )
    .await;
    issue_agent_grant(
        db,
        "grant-alice-2",
        "agent",
        "alice-agent-2",
        "cli-alice-2",
        "bind-alice-2",
        project_scope.clone(),
        &[AuthorizedAction::Inspect],
    )
    .await;
    issue_agent_grant(
        db,
        "grant-bob",
        "bob",
        "bob-agent",
        "cli-bob-agent",
        "bind-bob-1",
        project_scope,
        &[AuthorizedAction::Inspect],
    )
    .await;
}

#[tokio::test]
async fn schema72_operation_receipt_retention_is_atomic_and_preserves_existing_rows() {
    let (_guard, admin, _db) = common::historical_team_schema(68).await;
    for sql in [
        include_str!("../migrations/20261123000070_review_requested_reviewer.sql"),
        include_str!("../migrations/20261206000071_durable_outbox_web_sessions.sql"),
    ] {
        admin.batch_execute(sql).await.unwrap();
    }
    assert_eq!(
        admin
            .query_one("SELECT version FROM awr_team.schema_state", &[])
            .await
            .unwrap()
            .get::<_, i32>(0),
        71
    );

    // Seed pre-v72 rows across all three receipt tables.
    admin
        .batch_execute(
            "INSERT INTO awr_team.tenants(id,name,status) VALUES('t1','T1','active');
             INSERT INTO awr_team.projects(tenant_id,id,key,mode,coordinator_epoch,status)
               VALUES('t1','p1','p1','team','ep1','active');
             INSERT INTO awr_team.operations(tenant_id,project_id,id,actor_id,client_id,request_id,op,request_hash,state,committed_project_revision,result_json)
               VALUES('t1','p1','op-hist','a1','c1','req-hist','session.start','hash-hist','committed',1,'{\"ok\":true}'::jsonb);
             INSERT INTO awr_team.planning_command_receipts(tenant_id,project_id,request_id,op,request_hash,actor_id,client_id,status,result_json)
               VALUES('t1','p1','plan-hist','planning.propose','hash-p','a1','c1','completed','{\"ok\":true}'::jsonb);
             INSERT INTO awr_team.delivery_sync_requests(tenant_id,project_id,actor_id,client_id,request_id,request_hash,result_json)
               VALUES('t1','p1','a1','c1','del-hist',repeat('a',64),'{\"ok\":true}'::jsonb);",
        )
        .await
        .unwrap();

    // Fault injection before schema_state update rolls back v72 cleanly.
    let ddl = include_str!("../migrations/20261218000072_operation_receipt_retention.sql");
    assert!(
        admin
            .batch_execute(&ddl.replace(
                "UPDATE awr_team.schema_state",
                "SELECT 1/0; UPDATE awr_team.schema_state"
            ))
            .await
            .is_err()
    );
    admin.batch_execute("ROLLBACK").await.unwrap();
    assert_eq!(
        admin
            .query_one("SELECT version FROM awr_team.schema_state", &[])
            .await
            .unwrap()
            .get::<_, i32>(0),
        71
    );

    // Idempotent upgrade through v72 to current schema version.
    migrate(&admin).await.unwrap();
    migrate(&admin).await.unwrap();
    check_schema(&admin).await.unwrap();
    assert!(EXPECTED_SCHEMA_VERSION >= 72);

    // Existing rows retain defaults cleanly without synthetic events.
    let op_row = admin
        .query_one(
            "SELECT created_at IS NOT NULL, expires_at IS NOT NULL, author_person_id,
                    (SELECT count(*) FROM awr_team.events)
             FROM awr_team.operations WHERE id='op-hist'",
            &[],
        )
        .await
        .unwrap();
    assert!(op_row.get::<_, bool>(0));
    assert!(op_row.get::<_, bool>(1));
    assert_eq!(op_row.get::<_, Option<String>>(2), None);
    assert_eq!(op_row.get::<_, i64>(3), 0);

    for (table, id_col, id_val) in [
        ("planning_command_receipts", "request_id", "plan-hist"),
        ("delivery_sync_requests", "request_id", "del-hist"),
    ] {
        let has_expiry: bool = admin
            .query_one(
                &format!("SELECT expires_at IS NOT NULL FROM awr_team.{table} WHERE {id_col}=$1"),
                &[&id_val],
            )
            .await
            .unwrap()
            .get(0);
        assert!(
            has_expiry,
            "expected default expires_at on awr_team.{table}"
        );
    }

    for idx in ["operations_expires_at", "operations_author_person_request"] {
        let exists: bool = admin
            .query_one(
                "SELECT EXISTS(SELECT 1 FROM pg_indexes WHERE schemaname='awr_team' AND indexname=$1)",
                &[&idx],
            )
            .await
            .unwrap()
            .get(0);
        assert!(exists, "expected index awr_team.{idx}");
    }
}

#[tokio::test]
async fn exact_replay_returns_original_receipt_and_rejects_mutated_payload() {
    let (_guard, admin, _, store) = setup().await;
    enable_writes(&admin).await;
    let commands = store.commands();
    let prepared = prepare(&store, A, "a").await;
    let start = command(
        &prepared,
        "req-disconnect-1",
        "session.start",
        json!({"conversation_id": "conv-disconnect-1"}),
    );

    let first = commands
        .execute(TENANT, PROJECT, A, start.clone())
        .await
        .unwrap();
    assert_eq!(first["replayed"], false);
    let after_first = counts(&admin).await;

    // Exact replay after disconnect must return original receipt with 1 business change.
    let replayed = commands
        .execute(TENANT, PROJECT, A, start.clone())
        .await
        .unwrap();
    assert_eq!(replayed["replayed"], true);
    assert_eq!(replayed["receipt"], first["receipt"]);
    assert_eq!(replayed["epoch_matches_current"], true);
    assert_eq!(replayed["ownership_matches_current"], true);
    assert_eq!(replayed["execution_authorized"], false);
    assert_eq!(counts(&admin).await, after_first);

    // Same request_id with mutated payload must return IdempotencyConflict.
    let mut mutated = start.clone();
    mutated.args = json!({"conversation_id": "conv-mutated"});
    assert!(matches!(
        commands.execute(TENANT, PROJECT, A, mutated).await,
        Err(PgError::IdempotencyConflict)
    ));
    assert_eq!(counts(&admin).await, after_first);
}

#[tokio::test]
async fn replay_and_inspect_succeed_after_ownership_and_epoch_drift() {
    let (_guard, admin, _, store) = setup().await;
    enable_writes(&admin).await;
    let commands = store.commands();
    let prepared = prepare(&store, A, "a").await;
    let start = command(
        &prepared,
        "req-drift-1",
        "session.start",
        json!({"conversation_id": "conv-drift-1"}),
    );

    let first = commands
        .execute(TENANT, PROJECT, A, start.clone())
        .await
        .unwrap();
    assert_eq!(first["replayed"], false);
    let after_commit = counts(&admin).await;

    // Ownership version AND coordinator epoch both advance while the client is disconnected.
    admin
        .batch_execute(
            "UPDATE awr_team.workstream_snapshot_ownership
                SET ownership_version = 2
              WHERE tenant_id='reader-tenant' AND project_id='reader-project' AND work_id='a';
             UPDATE awr_team.projects
                SET coordinator_epoch = 'epoch-advanced'
              WHERE tenant_id='reader-tenant' AND id='reader-project';",
        )
        .await
        .unwrap();

    // Exact replay BEFORE precondition rejection returns original receipt with drift flags.
    let replayed = commands
        .execute(TENANT, PROJECT, A, start.clone())
        .await
        .unwrap();
    assert_eq!(replayed["replayed"], true);
    assert_eq!(replayed["receipt"], first["receipt"]);
    assert_eq!(replayed["ownership_matches_current"], false);
    assert_eq!(replayed["epoch_matches_current"], false);
    assert_eq!(replayed["execution_authorized"], false);
    assert_eq!(counts(&admin).await, after_commit);

    // Same request_id with mutated payload after drift still fails with IdempotencyConflict.
    let mut mutated = start.clone();
    mutated.args = json!({"conversation_id": "conv-drift-mutated"});
    assert!(matches!(
        commands.execute(TENANT, PROJECT, A, mutated).await,
        Err(PgError::IdempotencyConflict)
    ));

    // A brand new request_id with the stale epoch still fails with EpochChanged.
    let mut fresh_stale = start.clone();
    fresh_stale.request_id = "req-drift-fresh-stale".into();
    assert!(matches!(
        commands.execute(TENANT, PROJECT, A, fresh_stale).await,
        Err(PgError::EpochChanged)
    ));
    assert_eq!(counts(&admin).await, after_commit);

    // command.inspect returns historical committed receipt (not 403) with drift flags.
    let mut inspect = query("command.inspect");
    inspect.work_id = Some("a".into());
    inspect.request_id = Some("req-drift-1".into());
    let observed = store
        .query(TENANT, PROJECT, A, inspect.clone())
        .await
        .unwrap();
    assert_eq!(observed["data"]["state"], "committed");
    assert_eq!(observed["data"]["receipt"], first["receipt"]);
    assert_eq!(observed["data"]["ownership_matches_current"], false);
    assert_eq!(observed["data"]["epoch_matches_current"], false);
    assert_eq!(observed["data"]["replayable_by_caller"], true);

    // Strict workstream boundary still applies if the work item moved streams.
    admin
        .execute(
            "UPDATE awr_team.workstream_snapshot_ownership
                SET workstream_id=$1
              WHERE tenant_id='reader-tenant' AND project_id='reader-project' AND work_id='a'",
            &[&Id::from(2).to_string()],
        )
        .await
        .unwrap();
    assert!(matches!(
        store.query(TENANT, PROJECT, A, inspect).await,
        Err(PgError::Forbidden)
    ));
}

#[tokio::test]
async fn expired_receipt_returns_expired_state_with_manual_verification_guidance() {
    let (_guard, admin, db, store) = setup().await;
    enable_writes(&admin).await;
    let commands = store.commands();
    let start = command(
        &prepare(&store, A, "a").await,
        "req-expire-1",
        "session.start",
        json!({"conversation_id": "conv-expire-1"}),
    );
    commands.execute(TENANT, PROJECT, A, start).await.unwrap();

    // Verify retention window (~7 days) was stored on insert.
    let retention_secs: f64 = admin
        .query_one(
            "SELECT extract(epoch FROM (expires_at - created_at))::double precision
             FROM awr_team.operations
             WHERE tenant_id=$1 AND project_id=$2 AND request_id='req-expire-1'",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap()
        .get(0);
    assert!(
        (retention_secs - 604_800.0).abs() < 60.0,
        "expected ~7 day receipt retention, got {retention_secs}s"
    );

    // Expire the receipt.
    admin
        .execute(
            "UPDATE awr_team.operations
                SET expires_at = clock_timestamp() - interval '5 seconds'
              WHERE tenant_id=$1 AND project_id=$2 AND request_id='req-expire-1'",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap();

    let mut inspect = query("command.inspect");
    inspect.work_id = Some("a".into());
    inspect.request_id = Some("req-expire-1".into());
    let observed = store.query(TENANT, PROJECT, A, inspect).await.unwrap();
    assert_eq!(observed["data"]["state"], "expired");
    assert_eq!(observed["data"]["request_id"], "req-expire-1");
    assert!(
        observed["data"]["expired_at_unix_ms"]
            .as_i64()
            .is_some_and(|ms| ms > 0)
    );
    assert_eq!(observed["data"]["retry"], "manual_verification_required");
    assert!(observed["data"].get("receipt").is_none());
    assert!(
        observed["data"]["action_guidance"]["action"]
            .as_str()
            .unwrap()
            .to_lowercase()
            .contains("verify")
    );

    // Also verify planning_command_receipts expiry handling.
    let source = SourceStore::from_config(common::with_app_role(&common::test_config(), &db));
    let suggest = PlanningSuggestRequest {
        protocol_version: 1,
        request_id: "plan-expire-1".into(),
        rationale: "Need dependency update".into(),
        affected_work_keys: vec!["a".into()],
        proposed_notes: json!({"note": "private-suggestion-note"}),
        author_person_id: None,
    };
    source
        .planning_suggest(TENANT, PROJECT, A, &suggest)
        .await
        .unwrap();
    admin
        .execute(
            "UPDATE awr_team.planning_command_receipts
                SET expires_at = clock_timestamp() - interval '5 seconds'
              WHERE tenant_id=$1 AND project_id=$2 AND request_id='plan-expire-1'",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap();
    let mut pq = query("planning.outcome");
    pq.request_id = Some("plan-expire-1".into());
    let p_out = store.query(TENANT, PROJECT, A, pq).await.unwrap();
    assert_eq!(p_out["data"]["state"], "expired");
    assert_eq!(p_out["data"]["retry"], "manual_verification_required");
    assert_eq!(p_out["data"]["already_recorded"], false);
    assert!(p_out["data"]["result"].is_null());
    assert!(!p_out.to_string().contains("private-suggestion-note"));
}

#[tokio::test]
async fn same_member_cross_client_inspect_is_minimal_and_distinct_member_gets_unknown() {
    let (_guard, admin, db, store) = setup().await;
    setup_member_identities(&admin, &db).await;
    let commands = store.commands();

    let prepared = prepare(&store, ALICE_AGENT_1, "a").await;
    let start = command(
        &prepared,
        "alice-shared-req-1",
        "session.start",
        json!({"conversation_id": "secret-alice-private-convo-42"}),
    );
    let committed = commands
        .execute(TENANT, PROJECT, ALICE_AGENT_1, start)
        .await
        .unwrap();
    let rev = committed["receipt"]["committed_project_revision"]
        .as_str()
        .unwrap()
        .to_owned();

    // author_person_id is populated from the verified active person identity.
    let stored_person: Option<String> = admin
        .query_one(
            "SELECT author_person_id FROM awr_team.operations
             WHERE tenant_id=$1 AND project_id=$2 AND request_id='alice-shared-req-1'",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(stored_person.as_deref(), Some("agent"));

    let mut inspect = query("command.inspect");
    inspect.work_id = Some("a".into());
    inspect.request_id = Some("alice-shared-req-1".into());

    // Another client bound to the SAME verified person (alice-agent-2) gets minimal redacted outcome.
    let cross_agent = store
        .query(TENANT, PROJECT, ALICE_AGENT_2, inspect.clone())
        .await
        .unwrap();
    assert_eq!(cross_agent["data"]["state"], "committed_by_other_client");
    assert_eq!(cross_agent["data"]["op"], "session.start");
    assert_eq!(cross_agent["data"]["work_id"], "a");
    assert_eq!(cross_agent["data"]["committed_project_revision"], rev);
    assert_eq!(cross_agent["data"]["epoch_matches_current"], true);
    assert_eq!(cross_agent["data"]["ownership_matches_current"], true);
    assert_eq!(cross_agent["data"]["replayable_by_caller"], false);
    assert!(cross_agent["data"].get("receipt").is_none());
    assert!(cross_agent["data"].get("args").is_none());
    assert!(
        !cross_agent
            .to_string()
            .contains("secret-alice-private-convo-42")
    );
    assert!(!cross_agent.to_string().contains("cli-alice-1"));
    assert!(
        !cross_agent
            .to_string()
            .contains(committed["receipt"]["data"]["session_id"].as_str().unwrap())
    );

    // Human Alice's own client (B) also maps to the same verified person and gets minimal outcome.
    let cross_human = store
        .query(TENANT, PROJECT, B, inspect.clone())
        .await
        .unwrap();
    assert_eq!(cross_human["data"]["state"], "committed_by_other_client");
    assert_eq!(cross_human["data"]["replayable_by_caller"], false);
    assert!(cross_human["data"].get("receipt").is_none());

    // Distinct member Bob (both human and delegated agent with live WorkRead on same stream)
    // must receive `unknown` — zero existence or payload leak across members.
    for bob_token in [BOB_HUMAN, BOB_AGENT] {
        let bob_view = store
            .query(TENANT, PROJECT, bob_token, inspect.clone())
            .await
            .unwrap();
        assert_eq!(bob_view["data"]["state"], "unknown");
        assert!(bob_view["data"].get("receipt").is_none());
        assert!(
            !bob_view
                .to_string()
                .contains("secret-alice-private-convo-42")
        );
        assert!(!bob_view.to_string().contains("session.start"));
    }

    // Drift flags remain accurate for same-member cross-client inspection.
    admin
        .batch_execute(
            "UPDATE awr_team.workstream_snapshot_ownership
                SET ownership_version = 2
              WHERE tenant_id='reader-tenant' AND project_id='reader-project' AND work_id='a'",
        )
        .await
        .unwrap();
    let drifted = store
        .query(TENANT, PROJECT, ALICE_AGENT_2, inspect)
        .await
        .unwrap();
    assert_eq!(drifted["data"]["state"], "committed_by_other_client");
    assert_eq!(drifted["data"]["ownership_matches_current"], false);
    assert_eq!(drifted["data"]["replayable_by_caller"], false);
}

#[tokio::test]
async fn revoked_credential_and_delegation_cannot_inspect_committed_receipts() {
    let (_guard, admin, db, store) = setup().await;
    setup_member_identities(&admin, &db).await;
    let commands = store.commands();

    let start = command(
        &prepare(&store, ALICE_AGENT_1, "a").await,
        "req-revoke-check-1",
        "session.start",
        json!({"conversation_id": "conv-revoke"}),
    );
    commands
        .execute(TENANT, PROJECT, ALICE_AGENT_1, start)
        .await
        .unwrap();

    let mut inspect = query("command.inspect");
    inspect.work_id = Some("a".into());
    inspect.request_id = Some("req-revoke-check-1".into());
    assert_eq!(
        store
            .query(TENANT, PROJECT, ALICE_AGENT_1, inspect.clone())
            .await
            .unwrap()["data"]["state"],
        "committed"
    );

    for (disable_sql, restore_sql, label) in [
        (
            "UPDATE awr_team.credentials SET revoked_at=clock_timestamp() WHERE id='alice-a1'",
            "UPDATE awr_team.credentials SET revoked_at=NULL WHERE id='alice-a1'",
            "revoked credential",
        ),
        (
            "UPDATE awr_team.agent_authorizations SET status='revoked' WHERE id='grant-alice-1'",
            "UPDATE awr_team.agent_authorizations SET status='active' WHERE id='grant-alice-1'",
            "revoked delegation",
        ),
        (
            "UPDATE awr_team.agent_authorizations SET body_json=jsonb_set(body_json,'{expires_at_ms}','1001'::jsonb) WHERE id='grant-alice-1'",
            "UPDATE awr_team.agent_authorizations SET body_json=jsonb_set(body_json,'{expires_at_ms}','null'::jsonb) WHERE id='grant-alice-1'",
            "expired delegation",
        ),
        (
            "UPDATE awr_team.person_agent_bindings SET status='disabled' WHERE id='bind-alice-1'",
            "UPDATE awr_team.person_agent_bindings SET status='active' WHERE id='bind-alice-1'",
            "disabled person binding",
        ),
    ] {
        admin.batch_execute(disable_sql).await.unwrap();
        assert!(
            matches!(
                store
                    .query(TENANT, PROJECT, ALICE_AGENT_1, inspect.clone())
                    .await,
                Err(PgError::Forbidden)
            ),
            "{label} must be denied on command.inspect"
        );
        admin.batch_execute(restore_sql).await.unwrap();
        assert_eq!(
            store
                .query(TENANT, PROJECT, ALICE_AGENT_1, inspect.clone())
                .await
                .unwrap()["data"]["state"],
            "committed",
            "{label} restore should re-enable inspection"
        );
    }
}

#[tokio::test]
async fn planning_outcome_denies_cross_actor_reads_even_with_project_wide_work_read() {
    let (_guard, admin, db, store) = setup().await;
    setup_member_identities(&admin, &db).await;
    let source = SourceStore::from_config(common::with_app_role(&common::test_config(), &db));

    let draft_req = PlanningDraftRequest {
        protocol_version: 1,
        request_id: "alice-private-draft-1".into(),
        mode: "create".into(),
        candidate_id: None,
        changes: vec![DraftChange {
            op: DraftOpKind::CreateTask,
            before: None,
            after: TaskDraft {
                work_id: "SECRET-PLAN-WORK-99".into(),
                external_key: "SECRET-PLAN-WORK-99".into(),
                title: "SECRET-PLAN-TITLE-99".into(),
                goals: vec!["alpha".into()],
                scope_paths: vec!["specs/api.md".into()],
                acceptance: vec!["Confidential planning draft acceptance criterion".into()],
                required_dependencies: vec![],
                completion_policy: "independent_review".into(),
                dependency_acceptance: None,
                hard_rules: None,
                verification_requirements: None,
                execution_settlement: None,
                examples: None,
                definition_state: DraftDefinitionState::Draft,
                workstream: Some("alpha".into()),
                split_from: None,
                split_children: vec![],
            },
        }],
        suggestion_ids: vec![],
        allowed_spec_roots: vec!["specs".into()],
        project_goal_keys: vec!["alpha".into()],
        self_approve_policy: Some(OrdinaryPlanningSelfApprovePolicy::ordinary_default()),
        author_person_id: Some("agent".into()),
    };
    let created = source
        .planning_draft(TENANT, PROJECT, A, &draft_req)
        .await
        .unwrap();

    // Originating (actor_id, client_id) receives full receipt on both read paths.
    let own_direct = source
        .get_planning_command_receipt(TENANT, PROJECT, A, &draft_req.request_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(own_direct["already_recorded"], true);
    assert_eq!(own_direct["result"], created);
    let mut pq = query("planning.outcome");
    pq.request_id = Some(draft_req.request_id.clone());
    let own_query = store.query(TENANT, PROJECT, A, pq.clone()).await.unwrap();
    assert_eq!(own_query["data"], own_direct);

    // Unrelated identities (Bob human admin AND Bob agent with Project-scoped WorkRead)
    // must be DENIED even though they hold project-wide WorkRead!
    for bob_token in [BOB_HUMAN, BOB_AGENT] {
        assert!(
            matches!(
                source
                    .get_planning_command_receipt(TENANT, PROJECT, bob_token, &draft_req.request_id)
                    .await,
                Err(PgError::Forbidden)
            ),
            "unrelated identity must be denied via get_planning_command_receipt"
        );
        assert!(
            matches!(
                store.query(TENANT, PROJECT, bob_token, pq.clone()).await,
                Err(PgError::Forbidden)
            ),
            "unrelated identity must be denied via planning.outcome query"
        );
    }

    // Another client / agent of the SAME verified active person receives only minimal summary.
    for same_person_token in [B, ALICE_AGENT_2] {
        let minimal_direct = source
            .get_planning_command_receipt(TENANT, PROJECT, same_person_token, &draft_req.request_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(minimal_direct["state"], "committed_by_other_client");
        assert_eq!(minimal_direct["op"], "planning.edit_draft");
        assert_eq!(minimal_direct["already_recorded"], true);
        assert_eq!(minimal_direct["replayable_by_caller"], false);
        assert!(minimal_direct["result"].is_null());
        assert!(minimal_direct.get("request_hash").is_none());
        assert!(minimal_direct.get("actor_id").is_none());
        assert!(minimal_direct.get("client_id").is_none());
        assert!(!minimal_direct.to_string().contains("SECRET-PLAN-TITLE-99"));

        let minimal_query = store
            .query(TENANT, PROJECT, same_person_token, pq.clone())
            .await
            .unwrap();
        assert_eq!(minimal_query["data"], minimal_direct);
    }
}

#[tokio::test]
async fn workless_command_inspect_handles_update_record_and_rejects_work_scope_bypass() {
    let (_guard, admin, db, store) = setup().await;
    setup_member_identities(&admin, &db).await;

    // Make alice-agent-1 a supervisor so it can execute project-level update.record.
    admin
        .batch_execute(
            "UPDATE awr_team.project_memberships
                SET role='maintainer', business_roles='[\"supervisor\"]'::jsonb
              WHERE tenant_id='reader-tenant' AND project_id='reader-project' AND actor_id='alice-agent-1';",
        )
        .await
        .unwrap();

    let update_req: UpdateRecordRequest = serde_json::from_value(json!({
        "protocol_version": 1,
        "request_id": "proj-update-req-1",
        "period_kind": "week",
        "period_key": "2026-W47",
        "starts_on": "2026-11-16",
        "ends_on": "2026-11-22",
        "status": "risk",
        "summary": "Milestone receipt contract delivered."
    }))
    .unwrap();
    let recorded = store
        .commands()
        .record_update(TENANT, PROJECT, ALICE_AGENT_1, &update_req)
        .await
        .unwrap();
    assert_eq!(recorded["replayed"], false);

    // Originating (actor_id, client_id) with project read authority inspects without work_id.
    let mut workless = query("command.inspect");
    workless.request_id = Some("proj-update-req-1".into());
    let inspected = store
        .query(TENANT, PROJECT, ALICE_AGENT_1, workless.clone())
        .await
        .unwrap();
    assert_eq!(inspected["selection_basis"], "project");
    assert_eq!(inspected["data"]["state"], "committed");
    assert_eq!(
        inspected["data"]["receipt"]["protocol"],
        "awr-team-project-update-v1"
    );
    assert_eq!(inspected["data"]["receipt"], recorded["receipt"]);
    assert_eq!(inspected["data"]["replayable_by_caller"], true);

    // Different actor/client receives `unknown` (owns check prevents cross-client disclosure).
    let other_view = store
        .query(TENANT, PROJECT, BOB_AGENT, workless.clone())
        .await
        .unwrap();
    assert_eq!(other_view["data"]["state"], "unknown");
    assert!(
        !other_view
            .to_string()
            .contains("Milestone receipt contract")
    );

    // Workstream-only agent without Project read authority is denied on work-less inspect.
    admin
        .batch_execute(
            "UPDATE awr_team.agent_authorizations
                SET body_json = jsonb_set(body_json, '{scope}', '{\"kind\":\"workstream\",\"project_id\":\"reader-project\",\"workstream_id\":\"00000000000000000000000001\"}'::jsonb)
              WHERE id='grant-bob';",
        )
        .await
        .unwrap();
    assert!(matches!(
        store
            .query(TENANT, PROJECT, BOB_AGENT, workless.clone())
            .await,
        Err(PgError::Forbidden)
    ));

    // Omitting work_id for a work-scoped receipt MUST be rejected to prevent work-scope bypass.
    let work_cmd = command(
        &prepare(&store, A, "a").await,
        "work-scoped-req-1",
        "session.start",
        json!({"conversation_id": "conv-work-scoped"}),
    );
    store
        .commands()
        .execute(TENANT, PROJECT, A, work_cmd)
        .await
        .unwrap();
    let mut bypass = query("command.inspect");
    bypass.request_id = Some("work-scoped-req-1".into());
    assert!(matches!(
        store.query(TENANT, PROJECT, A, bypass).await,
        Err(PgError::Forbidden)
    ));

    // Expiring the project-level update receipt returns `expired`.
    admin
        .execute(
            "UPDATE awr_team.operations
                SET expires_at = clock_timestamp() - interval '1 second'
              WHERE tenant_id=$1 AND project_id=$2 AND request_id='proj-update-req-1'",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap();
    let expired = store
        .query(TENANT, PROJECT, ALICE_AGENT_1, workless)
        .await
        .unwrap();
    assert_eq!(expired["data"]["state"], "expired");
    assert_eq!(expired["data"]["retry"], "manual_verification_required");
}

#[tokio::test]
async fn capabilities_advertises_receipt_contract_v2() {
    let (_guard, _admin, _db, store) = setup().await;
    let caps = store
        .query(TENANT, PROJECT, A, query("capabilities"))
        .await
        .unwrap();
    assert_eq!(
        caps["receipt_contract"],
        json!({
            "version": 2,
            "command_status_query": "command.inspect",
            "retention_seconds": 604800,
            "historical_receipt_inspection": true,
            "same_member_cross_client_minimal_inspect": true,
            "workless_project_command_inspect": true
        })
    );
}
