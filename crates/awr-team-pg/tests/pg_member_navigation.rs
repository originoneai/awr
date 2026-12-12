#![cfg(feature = "pg-tests")]
mod common;
#[path = "fixtures/workstream_access.rs"]
mod fixture;
use awr_core::{
    AgentAuthorization, AuthorizationScope, AuthorizationStatus, AuthorizedAction,
    ExecutionSubjectKind, IssueAuthorizationRequest, PersonId,
};
use awr_team::{ExecutionSettlementPolicy, WorkContract};
use awr_team_pg::{AuthorizationStore, PgError};
use fixture::*;
use serde_json::{Value, json};
use std::collections::BTreeSet;

#[tokio::test]
async fn inactive_definitions_do_not_cycle_from_prepare_back_to_next() {
    let (_g, owner, _db, store) = setup().await;
    enable_writes(&owner).await;
    for with_runtime in [false, true] {
        if with_runtime {
            owner.batch_execute("INSERT INTO awr_team.work_runtime(tenant_id,project_id,scope_id,work_id,state) SELECT tenant_id,project_id,scope_id,work_id,'pending' FROM awr_team.work_contracts WHERE work_id='a'").await.unwrap();
        }
        for state in ["archived", "draft", "cancelled"] {
            owner
                .execute(
                    "UPDATE awr_team.work_contracts SET definition_state=$1 WHERE work_id='a'",
                    &[&state],
                )
                .await
                .unwrap();
            let prepared = prepare(&store, A, "a").await;
            assert_eq!(prepared["data"]["definition_state"], state);
            assert_eq!(prepared["data"]["runtime"].is_null(), !with_runtime);
            assert_eq!(prepared["data"]["context_complete"], false);
            assert!(
                prepared["data"]["completeness_reasons"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("work_definition_inactive"))
            );
            assert_eq!(
                prepared["data"]["guidance"]["code"],
                "work_definition_inactive"
            );
            let action = &prepared["data"]["guidance"]["action"];
            assert_eq!(action["op"], "work.next");
            let mut follow = query(action["op"].as_str().unwrap());
            follow.limit = Some(1);
            // Follow the actual inactive guidance with a one-item page. A
            // filtered first row must not hide later enabled work or repeat a.
            let page = store
                .query(TENANT, PROJECT, A, follow.clone())
                .await
                .unwrap();
            assert_eq!(
                page["data"]["items"][0]["work_id"], "c",
                "{state}, runtime={with_runtime}"
            );
            assert_eq!(page["data"]["items"][0]["definition_state"], "enabled");
            assert_eq!(
                page["data"]["items"][0]["next_query"],
                json!({
                    "protocol_version":1,"op":"work.prepare","work_id":"c",
                    "workstream_id":page["data"]["items"][0]["workstream_id"]
                })
            );
            assert!(page["data"]["next_cursor"].is_null());
            let next_read = store
                .query(
                    TENANT,
                    PROJECT,
                    A,
                    serde_json::from_value(page["data"]["items"][0]["next_query"].clone()).unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(next_read["data"]["work_id"], "c");
            assert!(
                !next_read["data"]["completeness_reasons"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("work_definition_inactive"))
            );
            let mut observe = query("work.observe");
            observe.work_id = Some("a".into());
            let observed = store.query(TENANT, PROJECT, A, observe).await.unwrap();
            assert_eq!(observed["data"]["definition_state"], state);
            assert_eq!(observed["data"]["execution_authorized"], false);
            // Follow the historical session's actual guidance back to next.
            // An inactive session without recovery must not regain priority.
            let mut history = own_query("work.observe");
            history.session_id = Some("session-a".into());
            let historical = store.query(TENANT, PROJECT, A, history).await.unwrap();
            assert_eq!(historical["data"]["definition_state"], state);
            let op = historical["data"]["guidance"]["action"]["op"]
                .as_str()
                .unwrap();
            assert_eq!(op, "work.next");
            let redirected = store.query(TENANT, PROJECT, A, query(op)).await.unwrap();
            assert_eq!(redirected["data"]["resume"], json!([]));
            assert_eq!(redirected["data"]["resume_truncated"], false);
            // No candidate remains when all visible definitions are inactive.
            owner
                .execute(
                    "UPDATE awr_team.work_contracts SET definition_state=$1 WHERE work_id='c'",
                    &[&state],
                )
                .await
                .unwrap();
            let empty = store.query(TENANT, PROJECT, A, follow).await.unwrap();
            assert_eq!(empty["data"]["items"], json!([]));
            assert!(empty["data"]["next_cursor"].is_null());
            owner.batch_execute("UPDATE awr_team.work_contracts SET definition_state='enabled' WHERE work_id='c'").await.unwrap();
        }
    }
}

#[tokio::test]
async fn enabled_read_only_candidates_point_to_observation() {
    let (_g, owner, _db, store) = setup().await;
    let before: i64 = owner
        .query_one("SELECT count(*) FROM awr_team.work_runtime", &[])
        .await
        .unwrap()
        .get(0);
    // Cover both an existing own session and a visible task with no session.
    let mut contract: WorkContract = serde_json::from_value(
        owner
            .query_one(
                "SELECT contract_json FROM awr_team.work_contracts WHERE work_id='c'",
                &[],
            )
            .await
            .unwrap()
            .get(0),
    )
    .unwrap();
    contract.required_dependencies.clear();
    owner.execute("UPDATE awr_team.work_contracts SET contract_json=$1,contract_hash=$2 WHERE work_id='c'",
        &[&json!(contract), &contract.hash().unwrap()]).await.unwrap();
    for work in ["a", "c"] {
        let next = store
            .query(TENANT, PROJECT, A, query("work.next"))
            .await
            .unwrap();
        let item = next["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["work_id"] == work)
            .unwrap();
        assert_eq!(item["navigation"], "observe");
        assert_eq!(
            item["next_query"],
            json!({"protocol_version":1,"op":"work.observe",
            "work_id":work,"workstream_id":item["workstream_id"]})
        );
        let observed = store
            .query(
                TENANT,
                PROJECT,
                A,
                serde_json::from_value(item["next_query"].clone()).unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(observed["data"]["work_id"], work);
        assert_eq!(observed["data"]["execution_authorized"], false);
        let hint = &observed["data"]["guidance"];
        assert_eq!(hint["code"], "inspect_only");
        assert_eq!(hint["action"]["op"], "work.next");
        assert!(
            hint["action"]["note"]
                .as_str()
                .unwrap()
                .contains("Stop automatic navigation")
        );
        assert!(
            hint["action"]["note"]
                .as_str()
                .unwrap()
                .contains("only after")
        );
        assert_eq!(
            hint["recheck_on"],
            "member, delegation, source or workstream permissions change"
        );
    }
    assert_eq!(
        owner
            .query_one("SELECT count(*) FROM awr_team.work_runtime", &[])
            .await
            .unwrap()
            .get::<_, i64>(0),
        before
    );
}

#[tokio::test]
async fn mixed_definition_pages_keep_all_enabled_candidates_once() {
    let (_g, owner, _db, store) = setup().await;
    enable_writes(&owner).await;
    let base: Value = owner
        .query_one(
            "SELECT contract_json FROM awr_team.work_contracts WHERE work_id='a'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let states = [
        "archived",
        "enabled",
        "draft",
        "enabled",
        "cancelled",
        "enabled",
        "archived",
    ];
    let mut expected = vec!["a".to_owned(), "c".to_owned()];
    for (index, state) in states.into_iter().enumerate() {
        let work = format!("page-{index}");
        let mut contract: WorkContract = serde_json::from_value(base.clone()).unwrap();
        contract.work_id = awr_team::WorkId::new(&work).unwrap();
        contract.external_key = work.clone();
        owner.execute("INSERT INTO awr_team.work_items(tenant_id,project_id,id,external_key) VALUES($1,$2,$3,$3)",
            &[&TENANT, &PROJECT, &work]).await.unwrap();
        owner.execute("INSERT INTO awr_team.workstream_ownership(tenant_id,project_id,work_id,workstream_id)
            SELECT tenant_id,project_id,$1,workstream_id FROM awr_team.workstream_ownership WHERE work_id='a'",
            &[&work]).await.unwrap();
        owner.execute("INSERT INTO awr_team.work_contracts(tenant_id,project_id,snapshot_id,scope_id,work_id,contract_hash,definition_state,title,contract_json)
            SELECT tenant_id,project_id,snapshot_id,scope_id,$1,$2,$3,$1,$4 FROM awr_team.work_contracts WHERE work_id='a'",
            &[&work, &contract.hash().unwrap(), &state, &json!(contract)]).await.unwrap();
        owner.execute("INSERT INTO awr_team.workstream_snapshot_ownership(tenant_id,project_id,snapshot_id,scope_id,work_id,workstream_id,ownership_version)
            SELECT tenant_id,project_id,snapshot_id,scope_id,$1,workstream_id,ownership_version FROM awr_team.workstream_snapshot_ownership WHERE work_id='a'",
            &[&work]).await.unwrap();
        if state == "enabled" {
            expected.push(work);
        }
    }
    let mut q = query("work.next");
    q.limit = Some(2);
    let mut actual = Vec::new();
    for page_index in 0..3 {
        let page = store.query(TENANT, PROJECT, A, q.clone()).await.unwrap();
        let items = page["data"]["items"].as_array().unwrap();
        assert_eq!(items.len(), if page_index < 2 { 2 } else { 1 });
        for item in items {
            assert_eq!(item["definition_state"], "enabled");
            actual.push(item["work_id"].as_str().unwrap().to_owned());
            let read = store
                .query(
                    TENANT,
                    PROJECT,
                    A,
                    serde_json::from_value(item["next_query"].clone()).unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(read["data"]["work_id"], item["work_id"]);
            assert_eq!(read["data"]["definition_state"], "enabled");
        }
        q.cursor = page["data"]["next_cursor"].as_str().map(str::to_owned);
        assert_eq!(q.cursor.is_some(), page_index < 2);
    }
    assert_eq!(actual, expected);
}

#[tokio::test]
async fn inactive_history_does_not_consume_the_resume_bound() {
    let (_g, owner, _db, store) = setup().await;
    owner.batch_execute("UPDATE awr_team.work_contracts SET definition_state='archived' WHERE work_id='a';
        INSERT INTO awr_team.sessions(tenant_id,project_id,id,scope_id,work_id,actor_id,client_id,conversation_id,state,workstream_id,ownership_version)
        SELECT s.tenant_id,s.project_id,'history-'||n,s.scope_id,s.work_id,s.actor_id,s.client_id,'history-'||n,s.state,s.workstream_id,s.ownership_version
        FROM awr_team.sessions s CROSS JOIN generate_series(1,23) n WHERE s.id='session-a';
        INSERT INTO awr_team.sessions(tenant_id,project_id,id,scope_id,work_id,actor_id,client_id,conversation_id,state,workstream_id,ownership_version)
        SELECT s.tenant_id,s.project_id,'z-eligible-'||lpad(n::text,2,'0'),s.scope_id,'c',s.actor_id,s.client_id,'eligible-'||n,s.state,s.workstream_id,s.ownership_version
        FROM awr_team.sessions s CROSS JOIN generate_series(0,20) n WHERE s.id='session-a'").await.unwrap();
    for truncated in [true, false] {
        let next = store
            .query(TENANT, PROJECT, A, query("work.next"))
            .await
            .unwrap();
        let resume = next["data"]["resume"].as_array().unwrap();
        assert_eq!(resume.len(), 20);
        assert_eq!(next["data"]["resume_truncated"], truncated);
        assert_eq!(next["data"]["coverage"]["resume_complete"], !truncated);
        for (index, item) in resume.iter().enumerate() {
            assert_eq!(item["session_id"], format!("z-eligible-{index:02}"));
            assert_eq!(item["work_id"], "c");
        }
        owner
            .batch_execute("DELETE FROM awr_team.sessions WHERE id='z-eligible-20'")
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn inactive_sessions_with_recovery_retain_their_current_guidance() {
    let (_g, owner, _db, store) = setup().await;
    enable_writes(&owner).await;
    start_owned_run(&store).await;
    for state in ["archived", "draft", "cancelled"] {
        owner
            .execute(
                "UPDATE awr_team.work_contracts SET definition_state=$1 WHERE work_id='a'",
                &[&state],
            )
            .await
            .unwrap();
        for (setup_sql, expected_code, expected_op) in [
            (
                "UPDATE awr_team.work_runtime SET recovery_blocked=true WHERE work_id='a'",
                "inspect_recovery",
                "work.recovery",
            ),
            (
                "UPDATE awr_team.work_runtime SET recovery_blocked=false WHERE work_id='a'; UPDATE awr_team.executions SET contract_hash=repeat('d',64) WHERE work_id='a'",
                "refresh_execution",
                "execution.inspect",
            ),
            (
                "UPDATE awr_team.executions e SET contract_hash=c.contract_hash FROM awr_team.work_contracts c WHERE e.work_id=c.work_id; UPDATE awr_team.claims SET expires_at=clock_timestamp()-interval '1 minute' WHERE work_id='a'",
                "inspect_expired_claim",
                "execution.inspect",
            ),
            (
                "UPDATE awr_team.executions SET state='unknown' WHERE work_id='a'",
                "reconcile_execution",
                "execution.inspect",
            ),
        ] {
            owner.batch_execute(setup_sql).await.unwrap();
            let before = execution_state(&owner).await;
            let next = store
                .query(TENANT, PROJECT, A, query("work.next"))
                .await
                .unwrap();
            assert!(
                next["data"]["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|item| item["work_id"] != "a")
            );
            let resume = &next["data"]["resume"][0];
            assert_eq!(resume["session_id"], "session-a");
            let observed = store
                .query(
                    TENANT,
                    PROJECT,
                    A,
                    serde_json::from_value(resume["next_query"].clone()).unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(observed["data"]["definition_state"], state);
            assert_eq!(observed["data"]["guidance"]["code"], expected_code);
            assert_eq!(observed["data"]["guidance"]["action"]["op"], expected_op);
            assert_eq!(observed["data"]["execution_authorized"], false);
            assert_eq!(execution_state(&owner).await, before);
        }
        owner.batch_execute("UPDATE awr_team.executions SET state='running' WHERE work_id='a'; UPDATE awr_team.claims SET expires_at=clock_timestamp()+interval '1 hour' WHERE work_id='a'").await.unwrap();
    }
}

#[tokio::test]
async fn inactive_expiring_claim_stale_blocker_and_inactive_runtime_do_not_loop() {
    let (_g, owner, _db, store) = setup().await;
    enable_writes(&owner).await;
    let contract = prepare(&store, A, "a").await["data"]["contract_hash"]
        .as_str()
        .unwrap()
        .to_string();
    // Acquire a live claim expiring within 60s (no execution) so guidance::select
    // produces renew_claim before task_intake::guidance runs.
    store
        .commands()
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &prepare(&store, A, "a").await,
                "expiring-claim",
                "claim.acquire",
                json!({"session_id":"session-a","expected_session_version":"1",
                "expected_work_version":"0","ttl_seconds":30}),
            ),
        )
        .await
        .unwrap();
    for state in ["archived", "draft", "cancelled"] {
        owner
            .execute(
                "UPDATE awr_team.work_contracts SET definition_state=$1 WHERE work_id='a'",
                &[&state],
            )
            .await
            .unwrap();
        let mut observe = own_query("work.observe");
        observe.session_id = Some("session-a".into());
        let observed = store.query(TENANT, PROJECT, A, observe).await.unwrap();
        assert_eq!(
            observed["data"]["guidance"]["code"], "work_definition_inactive",
            "{state}"
        );
        assert_eq!(
            observed["data"]["guidance"]["action"]["op"], "work.next",
            "{state}"
        );
        let next = store
            .query(TENANT, PROJECT, A, query("work.next"))
            .await
            .unwrap();
        assert_eq!(next["data"]["resume"], json!([]), "{state}");
    }

    // Stale caller-reported blocked phase on an inactive definition (with no
    // open wait_item) must not self-loop on work.observe, while a durable open
    // wait_item stays visible and keeps the session listed.
    owner
        .batch_execute(
            "DELETE FROM awr_team.claims WHERE work_id='a';
             UPDATE awr_team.work_contracts SET definition_state='archived' WHERE work_id='a'",
        )
        .await
        .unwrap();
    let blocked_progress = json!({
        "phase": "blocked",
        "summary": "Previously blocked before archive",
        "completed": [],
        "blockers": ["old blocker"],
        "artifacts": [],
        "tests": []
    });
    owner
        .execute(
            "UPDATE awr_team.checkpoints
             SET contract_hash=$1, progress_json=$2, created_at=clock_timestamp()
             WHERE id='cp-session-a'",
            &[&contract, &blocked_progress],
        )
        .await
        .unwrap();
    let mut observe = own_query("work.observe");
    observe.session_id = Some("session-a".into());
    let observed = store
        .query(TENANT, PROJECT, A, observe.clone())
        .await
        .unwrap();
    assert_eq!(
        observed["data"]["guidance"]["code"],
        "work_definition_inactive"
    );
    assert_eq!(observed["data"]["guidance"]["action"]["op"], "work.next");
    let next = store
        .query(TENANT, PROJECT, A, query("work.next"))
        .await
        .unwrap();
    assert_eq!(next["data"]["resume"], json!([]));

    owner
        .batch_execute(
            "INSERT INTO awr_team.wait_items(tenant_id,project_id,id,session_id,work_id,question,state)
             VALUES('reader-tenant','reader-project','open-wait-a','session-a','a','Still pending?','open')",
        )
        .await
        .unwrap();
    let with_wait = store
        .query(TENANT, PROJECT, A, observe.clone())
        .await
        .unwrap();
    assert_eq!(with_wait["data"]["guidance"]["code"], "blocked");
    let next_with_wait = store
        .query(TENANT, PROJECT, A, query("work.next"))
        .await
        .unwrap();
    assert_eq!(
        next_with_wait["data"]["resume"][0]["session_id"],
        "session-a"
    );

    // Enabled definition with cancelled/archived runtime and no open wait_item
    // must also omit the historical own session from resume.
    owner
        .batch_execute(
            "DELETE FROM awr_team.wait_items WHERE id='open-wait-a';
             UPDATE awr_team.work_contracts SET definition_state='enabled' WHERE work_id='a'",
        )
        .await
        .unwrap();
    for runtime_state in ["cancelled", "archived"] {
        owner
            .execute(
                "UPDATE awr_team.work_runtime SET state=$1 WHERE work_id='a'",
                &[&runtime_state],
            )
            .await
            .unwrap();
        let observed = store
            .query(TENANT, PROJECT, A, observe.clone())
            .await
            .unwrap();
        assert_eq!(
            observed["data"]["guidance"]["code"], "work_inactive",
            "{runtime_state}"
        );
        assert_eq!(
            observed["data"]["guidance"]["action"]["op"], "work.next",
            "{runtime_state}"
        );
        let next = store
            .query(TENANT, PROJECT, A, query("work.next"))
            .await
            .unwrap();
        assert_eq!(next["data"]["resume"], json!([]), "{runtime_state}");
    }
}

#[tokio::test]
async fn delegated_agent_inactive_session_filtering_matches_observation() {
    let (_g, owner, db, store) = setup().await;
    enable_writes(&owner).await;
    owner
        .batch_execute(
            "UPDATE awr_team.actors SET kind='agent' WHERE tenant_id='reader-tenant' AND id='agent';
             INSERT INTO awr_team.persons(tenant_id,project_id,id,display_name,status)
               VALUES('reader-tenant','reader-project','alice','Alice','active');
             INSERT INTO awr_team.person_agent_bindings(tenant_id,project_id,id,person_id,agent_id,status)
               VALUES('reader-tenant','reader-project','bind-agent','alice','agent','active');
             UPDATE awr_team.work_contracts SET definition_state='archived' WHERE work_id='a'",
        )
        .await
        .unwrap();
    let auths = AuthorizationStore::from_config(common::with_app_role(&common::test_config(), &db));
    for (id, work) in [("task-read-a", "a"), ("task-read-c", "c")] {
        auths
            .issue(
                TENANT,
                PROJECT,
                &IssueAuthorizationRequest {
                    request_key: id.into(),
                    authorization: AgentAuthorization {
                        id: id.into(),
                        authorizer_person_id: PersonId::new("alice").unwrap(),
                        responsible_person_id: PersonId::new("alice").unwrap(),
                        subject_kind: ExecutionSubjectKind::Agent,
                        subject_id: "agent".into(),
                        client_id: "cli-a".into(),
                        session_id: None,
                        model_id: None,
                        scope: AuthorizationScope::Task {
                            project_id: PROJECT.into(),
                            work_item_id: work.into(),
                        },
                        actions: BTreeSet::from([AuthorizedAction::Inspect]),
                        expires_at_ms: None,
                        status: AuthorizationStatus::Active,
                        revoked_at_ms: None,
                        revoked_by: None,
                        verifiable_capabilities: vec![],
                        self_reported_skill_hints: vec![],
                        parent_authorization_id: None,
                        maintainer_person_id: None,
                        created_at_ms: 1000,
                        binding_id: Some("bind-agent".into()),
                    },
                },
            )
            .await
            .unwrap();
    }

    // Clear c's dependency on archived a so c surfaces as an observe candidate.
    let mut contract: WorkContract = serde_json::from_value(
        owner
            .query_one(
                "SELECT contract_json FROM awr_team.work_contracts WHERE work_id='c'",
                &[],
            )
            .await
            .unwrap()
            .get(0),
    )
    .unwrap();
    contract.required_dependencies.clear();
    owner
        .execute(
            "UPDATE awr_team.work_contracts SET contract_json=$1,contract_hash=$2 WHERE work_id='c'",
            &[&json!(contract), &contract.hash().unwrap()],
        )
        .await
        .unwrap();

    // Without recovery, the task-scoped read-only agent omits archived session-a
    // and routes enabled read-only candidate c to work.observe.
    let next = store
        .query(TENANT, PROJECT, A, query("work.next"))
        .await
        .unwrap();
    assert_eq!(next["data"]["resume"], json!([]));
    assert_eq!(next["data"]["items"].as_array().unwrap().len(), 1);
    assert_eq!(next["data"]["items"][0]["work_id"], "c");
    assert_eq!(next["data"]["items"][0]["navigation"], "observe");
    assert_eq!(next["data"]["items"][0]["next_query"]["op"], "work.observe");

    // With a recovery barrier on archived a, the same delegated agent keeps
    // session-a in resume and matches direct work.observe guidance.
    owner
        .batch_execute(
            "INSERT INTO awr_team.work_runtime(tenant_id,project_id,scope_id,work_id,state,recovery_blocked)
             VALUES('reader-tenant','reader-project','main','a','running',true)",
        )
        .await
        .unwrap();
    let blocked_next = store
        .query(TENANT, PROJECT, A, query("work.next"))
        .await
        .unwrap();
    assert_eq!(blocked_next["data"]["resume"][0]["session_id"], "session-a");
    let observed = store
        .query(
            TENANT,
            PROJECT,
            A,
            serde_json::from_value(blocked_next["data"]["resume"][0]["next_query"].clone())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(observed["data"]["guidance"]["code"], "inspect_recovery");
    assert_eq!(
        observed["data"]["guidance"]["action"]["op"],
        "work.recovery"
    );
}

#[tokio::test]
async fn navigation_and_audit_obey_identity_visibility_and_stable_cursors() {
    let (_g, owner, _db, store) = setup().await;
    enable_writes(&owner).await;
    let initial = store
        .query(TENANT, PROJECT, A, query("work.next"))
        .await
        .unwrap();
    assert_eq!(initial["data"]["items"][0]["navigation"], "prepare");
    assert_eq!(initial["data"]["items"][0]["suggested_action"], "try_claim");
    assert_eq!(initial["data"]["items"][0]["dependency_blocked"], false);
    assert_eq!(
        initial["data"]["items"][1]["suggested_action"],
        "waiting_dependency"
    );
    assert_eq!(initial["data"]["items"][1]["dependency_blocked"], true);
    assert_eq!(initial["data"]["page_recommendation"]["work_id"], "a");
    assert_eq!(
        initial["data"]["coverage"],
        json!({"items_complete":true, "resume_complete":true})
    );
    assert_eq!(
        initial["data"]["items"][0]["next_query"]["op"],
        "work.prepare"
    );
    let prepared = store
        .query(
            TENANT,
            PROJECT,
            A,
            serde_json::from_value(initial["data"]["items"][0]["next_query"].clone()).unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(prepared["data"]["definition_state"], "enabled");
    assert_eq!(prepared["data"]["context_complete"], true);
    assert_eq!(
        initial["data"]["items"][1]["navigation"],
        "waiting_dependency"
    );
    owner.batch_execute("INSERT INTO awr_team.work_runtime(tenant_id,project_id,scope_id,work_id,state) SELECT tenant_id,project_id,scope_id,work_id,'pending' FROM awr_team.work_contracts ON CONFLICT DO NOTHING").await.unwrap();
    let caps = store
        .query(TENANT, PROJECT, A, query("capabilities"))
        .await
        .unwrap();
    assert_eq!(caps["identity"]["actor_id"], "agent");
    assert_eq!(caps["identity"]["can_manage_members"], false);
    let next = store
        .query(TENANT, PROJECT, A, query("work.next"))
        .await
        .unwrap();
    assert_eq!(next["data"]["resume"][0]["session_id"], "session-a");
    assert!(!next.to_string().contains("session-b"));
    assert!(!next.to_string().contains("b-private"));
    assert_eq!(next["data"]["execution_authorized"], false);
    let items = next["data"]["items"].as_array().unwrap();
    assert_eq!(
        items.iter().find(|w| w["work_id"] == "a").unwrap()["navigation"],
        "prepare"
    );
    assert_eq!(
        items.iter().find(|w| w["work_id"] == "c").unwrap()["navigation"],
        "waiting_dependency"
    );
    let mut q = query("work.next");
    q.limit = Some(1);
    let page = store.query(TENANT, PROJECT, A, q.clone()).await.unwrap();
    q.cursor = page["data"]["next_cursor"].as_str().map(str::to_owned);
    let page2 = store.query(TENANT, PROJECT, A, q.clone()).await.unwrap();
    assert_eq!(page["data"]["coverage"]["items_complete"], false);
    assert_eq!(page2["data"]["coverage"]["items_complete"], false);
    assert!(page2["data"]["next_cursor"].is_null());
    assert!(page2["data"]["page_recommendation"].is_null());
    assert_ne!(
        page["data"]["items"][0]["work_id"],
        page2["data"]["items"][0]["work_id"]
    );
    assert!(matches!(
        store.query(TENANT, PROJECT, B, q).await,
        Err(PgError::CursorExpired)
    ));
    owner.batch_execute("INSERT INTO awr_team.sessions(tenant_id,project_id,id,scope_id,work_id,actor_id,client_id,conversation_id,state,workstream_id,ownership_version) SELECT tenant_id,project_id,'other-session',scope_id,work_id,'reviewer','review-cli','other-conversation','active',workstream_id,ownership_version FROM awr_team.sessions WHERE id='session-a'; INSERT INTO awr_team.claims(tenant_id,project_id,id,scope_id,work_id,session_id,actor_id,fence,expires_at,state) VALUES('reader-tenant','reader-project','other-claim','main','a','other-session','reviewer',1,clock_timestamp()+interval '5 minutes','active')").await.unwrap();
    let held = store
        .query(TENANT, PROJECT, A, query("work.next"))
        .await
        .unwrap();
    assert_eq!(held["data"]["items"][0]["navigation"], "held");
    assert_eq!(held["data"]["items"][0]["suggested_action"], "observe");
    assert!(held["data"]["page_recommendation"].is_null());
    owner.batch_execute("UPDATE awr_team.claims SET expires_at=clock_timestamp()-interval '1 minute' WHERE id='other-claim'").await.unwrap();
    let expired = store
        .query(TENANT, PROJECT, A, query("work.next"))
        .await
        .unwrap();
    assert_eq!(
        expired["data"]["items"][0]["navigation"],
        "recovery_required"
    );
    owner.batch_execute("DELETE FROM awr_team.claims WHERE id='other-claim'; DELETE FROM awr_team.sessions WHERE id='other-session'").await.unwrap();
    let prepared = prepare(&store, A, "a").await;
    store
        .commands()
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &prepared,
                "navigation-start",
                "session.start",
                json!({"conversation_id":"navigation"}),
            ),
        )
        .await
        .unwrap();
    let development = store
        .query(TENANT, PROJECT, A, query("audit.development"))
        .await
        .unwrap();
    assert!(
        development["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["action"] == "session.start"
                && r["client_id"] == "cli-a"
                && r["work_id"] == "a")
    );
    assert!(!development.to_string().contains("payload"));
    assert!(!development.to_string().contains("b-private"));
    let first = store
        .request_audit_begin(TENANT, PROJECT, A, "work.prepare", Some("a"))
        .await
        .unwrap();
    store
        .request_audit_finish(TENANT, PROJECT, &first, "succeeded")
        .await
        .unwrap();
    let second = store
        .request_audit_begin(TENANT, PROJECT, A, "access.preview", Some("b-private"))
        .await
        .unwrap();
    store
        .request_audit_finish(TENANT, PROJECT, &second, "denied")
        .await
        .unwrap();
    let mut q = query("audit.requests");
    q.limit = Some(1);
    let page = store.query(TENANT, PROJECT, A, q.clone()).await.unwrap();
    assert_eq!(page["data"]["items"][0]["result"], "denied");
    assert!(page["data"]["items"][0]["work_id"].is_null());
    assert_eq!(page["data"]["items"][0]["credential_id"], "reader-a");
    q.cursor = page["data"]["next_cursor"].as_str().map(str::to_owned);
    // A newer request must not repeat or displace already paged records.
    let unknown = store
        .request_audit_begin(TENANT, PROJECT, A, "work.next", None)
        .await
        .unwrap();
    let next = store.query(TENANT, PROJECT, A, q).await.unwrap();
    assert_eq!(next["data"]["items"][0]["id"], first);
    let all = store
        .query(TENANT, PROJECT, A, query("audit.requests"))
        .await
        .unwrap();
    assert!(
        all["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["id"] == unknown && r["result"] == "unknown")
    );
    assert!(!all.to_string().contains(A));
    assert!(!all.to_string().contains("secret_hash"));
    owner.batch_execute("UPDATE awr_team.project_memberships SET role='developer',membership_version=membership_version+1 WHERE actor_id='agent'; INSERT INTO awr_team.request_audit(tenant_id,project_id,id,actor_id,client_id,credential_id,action) VALUES('reader-tenant','reader-project','other-record','reviewer','review-cli','review-credential','work.next')").await.unwrap();
    let own = store
        .query(TENANT, PROJECT, A, query("audit.requests"))
        .await
        .unwrap();
    assert_eq!(own["data"]["scope"], "self");
    assert!(
        own["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["actor_id"] == "agent")
    );
    let mut other = query("audit.requests");
    other.member_actor_id = Some("reviewer".into());
    assert!(matches!(
        store.query(TENANT, PROJECT, A, other).await,
        Err(PgError::Forbidden)
    ));
    let mut other = query("audit.development");
    other.member_actor_id = Some("reviewer".into());
    assert!(matches!(
        store.query(TENANT, PROJECT, A, other).await,
        Err(PgError::Forbidden)
    ));
    assert!(matches!(
        store.query(TENANT, PROJECT, NONE, query("work.next")).await,
        Err(PgError::Forbidden)
    ));
    let rows: Value = owner
        .query_one(
            "SELECT coalesce(jsonb_agg(to_jsonb(a)), '[]'::jsonb) FROM awr_team.request_audit a",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert!(!rows.to_string().contains(A));
}

async fn start_owned_run(store: &awr_team_pg::WorkstreamReadStore) -> (Value, Value) {
    let claim = store
        .commands()
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &prepare(store, A, "a").await,
                "resume-claim",
                "claim.acquire",
                json!({"session_id":"session-a","expected_session_version":"1",
                "expected_work_version":"0","ttl_seconds":3600}),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();
    let p = prepare(store, A, "a").await;
    let intent = store
        .commands()
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p,
                "resume-intent",
                "execution.prepare",
                json!({"session_id":"session-a","expected_session_version":"1",
                "claim_id":claim["claim_id"],"expected_fence":claim["fence"],
                "expected_lease_version":claim["lease_version"],
                "expected_work_version":p["data"]["runtime"]["work_version"],
                "input_digest":"a".repeat(64),"declared_scope":["src/api"]}),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();
    let p = prepare(store, A, "a").await;
    let started = store
        .commands()
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p,
                "resume-start",
                "execution.start",
                json!({"session_id":"session-a","expected_session_version":"1",
                "execution_id":intent["execution_id"],
                "expected_execution_version":intent["execution_version"],
                "claim_id":claim["claim_id"],"expected_fence":claim["fence"],
                "expected_lease_version":claim["lease_version"],
                "expected_work_version":p["data"]["runtime"]["work_version"],
                "execution_mode":"caller_managed"}),
            ),
        )
        .await
        .unwrap();
    assert_eq!(started["execution_authorized"], true);
    (claim, started["receipt"]["data"].clone())
}

#[tokio::test]
async fn settled_workspace_expiry_guides_fresh_claim_without_replaying_execution() {
    for outcome in ["succeeded", "failed", "cancelled"] {
        let (_g, owner, _, store) = setup().await;
        enable_writes(&owner).await;
        let mut contract: WorkContract = serde_json::from_value(
            owner
                .query_one(
                    "SELECT contract_json FROM awr_team.work_contracts WHERE work_id='a'",
                    &[],
                )
                .await
                .unwrap()
                .get(0),
        )
        .unwrap();
        contract.codec = WorkContract::CODEC_V3.into();
        contract.completion_policy = ExecutionSettlementPolicy::COMPLETION_POLICY.into();
        contract.verification_requirements = vec!["test".into()];
        contract.execution_settlement = Some(
            serde_json::from_value(json!({
                "mode":"independent_workspace_v2","workspace_id":"fixture-workspace"
            }))
            .unwrap(),
        );
        owner.execute("UPDATE awr_team.work_contracts SET contract_json=$1,contract_hash=$2 WHERE work_id='a'",
            &[&json!(contract), &contract.hash().unwrap()]).await.unwrap();
        let (claim, run) = start_owned_run(&store).await;
        let p = prepare(&store, A, "a").await;
        store.commands().execute(TENANT, PROJECT, A, command(&p, "settle-workspace", "execution.report",
            json!({"session_id":"session-a","expected_session_version":"1",
                "execution_id":run["execution_id"],"expected_execution_version":run["execution_version"],
                "outcome":outcome,"output_digest":"c".repeat(64),"observed_paths":["src/api"],
                "note":"Stopped the fixture workspace without external effects",
                "workspace_settlement":{"workspace_id":"fixture-workspace","input_digest":"a".repeat(64),
                    "environment_digest":"b".repeat(64),"claim_id":claim["claim_id"],
                    "expected_fence":claim["fence"],"expected_lease_version":claim["lease_version"],
                    "executor_stopped":true,"no_external_effects":true}}))).await.unwrap();
        let p = prepare(&store, A, "a").await;
        store.commands().execute(TENANT, PROJECT, A, command(&p, "declare-fixture-client", "session.checkpoint",
            json!({"session_id":"session-a","expected_session_version":"1",
                "context_hash":p["data"]["context_hash"],"next_action":"Review the current result","open_loops":[],
                "client_info":{"product":"Fixture Agent"}}))).await.unwrap();
        owner
            .batch_execute(
                "UPDATE awr_team.claims SET expires_at=clock_timestamp()-interval '1 minute'",
            )
            .await
            .unwrap();
        let before = execution_state(&owner).await;
        let p = prepare(&store, A, "a").await;
        assert_eq!(p["data"]["guidance"]["action"]["op"], "claim.acquire");
        for op in ["work.observe", "work.recovery", "session.inspect"] {
            let observed = store
                .query(TENANT, PROJECT, A, own_query(op))
                .await
                .unwrap();
            assert_eq!(observed["data"]["guidance"], p["data"]["guidance"]);
            assert_eq!(observed["data"]["automatic_resume"], false);
        }
        assert_eq!(
            execution_state(&owner).await,
            before,
            "advice must remain read-only"
        );
        let observed = store
            .query(TENANT, PROJECT, A, own_query("work.observe"))
            .await
            .unwrap();
        assert_eq!(observed["data"]["execution"]["effects_settled"], true);
        assert_eq!(
            observed["data"]["collaboration"]["recovery"]["expired_claim"],
            true
        );
        assert_eq!(
            observed["data"]["collaboration"]["recovery"]["claim_binding_changed"],
            false
        );
        assert_eq!(observed["data"]["execution_authorized"], false);
        let renewed = store
            .commands()
            .execute(
                TENANT,
                PROJECT,
                A,
                command(
                    &p,
                    "cannot-renew-elapsed",
                    "claim.renew",
                    json!({"session_id":"session-a","expected_session_version":"2",
                "claim_id":claim["claim_id"],"expected_fence":claim["fence"],
                "expected_lease_version":claim["lease_version"],"ttl_seconds":3600}),
                ),
            )
            .await;
        assert!(matches!(renewed, Err(PgError::LeaseExpired)));
        let p = prepare(&store, A, "a").await;
        let fresh = store
            .commands()
            .execute(
                TENANT,
                PROJECT,
                A,
                command(
                    &p,
                    "fresh-after-settlement",
                    "claim.acquire",
                    json!({"session_id":"session-a","expected_session_version":"2",
                "expected_work_version":p["data"]["runtime"]["work_version"],"ttl_seconds":3600}),
                ),
            )
            .await
            .unwrap();
        assert_ne!(fresh["receipt"]["data"]["claim_id"], claim["claim_id"]);
        assert_eq!(fresh["receipt"]["data"]["fence"], "2");
        let observed = store
            .query(TENANT, PROJECT, A, own_query("work.observe"))
            .await
            .unwrap();
        assert_eq!(
            observed["data"]["execution"]["execution_id"],
            run["execution_id"]
        );
        assert_eq!(observed["data"]["execution"]["state"], outcome);
        assert_eq!(observed["data"]["execution_authorized"], false);
    }
}

async fn execution_state(owner: &tokio_postgres::Client) -> Value {
    owner
        .query_one(
            "SELECT jsonb_build_object(
        'sessions',(SELECT jsonb_agg(to_jsonb(s) ORDER BY id) FROM awr_team.sessions s),
        'claims',(SELECT jsonb_agg(to_jsonb(c) ORDER BY id) FROM awr_team.claims c),
        'executions',(SELECT jsonb_agg(to_jsonb(e) ORDER BY id) FROM awr_team.executions e),
        'work',(SELECT jsonb_agg(to_jsonb(w) ORDER BY work_id) FROM awr_team.work_runtime w),
        'operations',(SELECT jsonb_agg(to_jsonb(o) ORDER BY id) FROM awr_team.operations o),
        'events',(SELECT jsonb_agg(to_jsonb(e) ORDER BY id) FROM awr_team.events e))",
            &[],
        )
        .await
        .unwrap()
        .get(0)
}

fn own_query(op: &str) -> awr_team_pg::WorkstreamQuery {
    let mut q = query(op);
    q.work_id = Some("a".into());
    q.session_id = Some("session-a".into());
    q
}

#[tokio::test]
async fn native_resume_navigation_and_checkpoint_reads_use_current_guidance_without_new_effects() {
    let (_g, owner, _, store) = setup().await;
    enable_writes(&owner).await;
    let (claim, _) = start_owned_run(&store).await;
    let before = execution_state(&owner).await;
    let observed = store
        .query(TENANT, PROJECT, A, own_query("work.observe"))
        .await
        .unwrap();
    let navigation = store
        .query(TENANT, PROJECT, A, query("work.next"))
        .await
        .unwrap();
    assert_eq!(navigation["data"]["resume"][0]["session_id"], "session-a");
    assert_eq!(
        navigation["data"]["resume"][0]["next_query"]["op"],
        "work.observe"
    );
    assert_eq!(navigation["data"]["items"][0]["navigation"], "resume");
    assert_eq!(navigation["data"]["items"][0]["suggested_action"], "resume");
    assert_eq!(
        navigation["data"]["items"][0]["next_query"]["op"],
        "work.observe"
    );
    assert_eq!(navigation["data"]["execution_authorized"], false);
    assert_eq!(observed["data"]["claim"]["id"], claim["claim_id"]);
    assert_eq!(observed["data"]["execution"]["lease_live"], true);
    for op in ["session.inspect", "work.recovery"] {
        let history = store
            .query(TENANT, PROJECT, A, own_query(op))
            .await
            .unwrap();
        assert_eq!(history["data"]["guidance"], observed["data"]["guidance"]);
        assert_eq!(history["data"]["checkpoint_actions_are_historical"], true);
        assert_eq!(history["data"]["automatic_resume"], false);
        assert_eq!(history["data"]["items"][0]["next_action"], "continue alpha");
        assert!(history["data"]["guidance"].to_string().len() < 900);
    }
    assert_eq!(execution_state(&owner).await, before);
}

#[tokio::test]
async fn concurrent_navigation_preserves_owned_resume_and_peer_visibility() {
    let (_g, owner, _, store) = setup().await;
    enable_writes(&owner).await;
    start_owned_run(&store).await;
    owner.execute("INSERT INTO awr_team.workstream_grants(tenant_id,project_id,actor_id,client_id,workstream_id,authority_version,can_read)
        VALUES($1,$2,'agent','cli-b',$3,1,true)", &[&TENANT,&PROJECT,&awr_core::Id::from(1).to_string()]).await.unwrap();
    let before = execution_state(&owner).await;
    let (own, peer) = tokio::join!(
        store.query(TENANT, PROJECT, A, query("work.next")),
        store.query(TENANT, PROJECT, B, query("work.next"))
    );
    let own = own.unwrap();
    let peer = peer.unwrap();
    assert_eq!(own["data"]["items"][0]["navigation"], "resume");
    let other = peer["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["work_id"] == "a")
        .unwrap();
    assert_ne!(other["navigation"], "resume");
    assert!(!peer["data"]["resume"].to_string().contains("session-a"));
    assert!(!own.to_string().contains("b-private"));
    for result in [own, peer] {
        assert_eq!(result["data"]["execution_authorized"], false);
    }
    assert_eq!(execution_state(&owner).await, before);
}

#[tokio::test]
async fn expired_run_guidance_never_revives_the_lease_or_repeats_execution() {
    let (_g, owner, _, store) = setup().await;
    enable_writes(&owner).await;
    let (claim, _) = start_owned_run(&store).await;
    owner.batch_execute("UPDATE awr_team.claims SET expires_at=clock_timestamp()-interval '1 second' WHERE work_id='a'").await.unwrap();
    let before = execution_state(&owner).await;
    let navigation = store
        .query(TENANT, PROJECT, A, query("work.next"))
        .await
        .unwrap();
    assert_eq!(
        navigation["data"]["items"][0]["navigation"],
        "recovery_required"
    );
    let observed = store
        .query(TENANT, PROJECT, A, own_query("work.observe"))
        .await
        .unwrap();
    assert_eq!(observed["data"]["claim"]["lease_live"], false);
    assert_eq!(observed["data"]["execution"]["state"], "running");
    for op in ["session.inspect", "work.recovery", "work.observe"] {
        let current = store
            .query(TENANT, PROJECT, A, own_query(op))
            .await
            .unwrap();
        let guidance = &current["data"]["guidance"];
        assert_eq!(guidance["code"], "inspect_expired_claim");
        assert!(
            guidance["action"]["note"]
                .as_str()
                .unwrap()
                .contains("cannot be renewed")
        );
        assert!(
            guidance["action"]["note"]
                .as_str()
                .unwrap()
                .contains("settle")
        );
        assert!(guidance.to_string().len() < 900);
    }
    assert_eq!(execution_state(&owner).await, before);
    let p = prepare(&store, A, "a").await;
    assert!(matches!(
        store
            .commands()
            .execute(
                TENANT,
                PROJECT,
                A,
                command(
                    &p,
                    "expired-renew",
                    "claim.renew",
                    json!({
            "session_id":"session-a","expected_session_version":"1",
            "claim_id":claim["claim_id"],"expected_fence":claim["fence"],
            "expected_lease_version":claim["lease_version"],"ttl_seconds":3600})
                )
            )
            .await,
        Err(PgError::LeaseExpired)
    ));
    assert!(matches!(
        store
            .commands()
            .execute(
                TENANT,
                PROJECT,
                A,
                command(
                    &p,
                    "expired-reacquire",
                    "claim.acquire",
                    json!({
            "session_id":"session-a","expected_session_version":"1",
            "expected_work_version":p["data"]["runtime"]["work_version"],"ttl_seconds":3600})
                )
            )
            .await,
        Err(PgError::RecoveryBlocked)
    ));
    assert_eq!(execution_state(&owner).await, before);
}

#[tokio::test]
async fn current_resume_guidance_rechecks_epoch_recovery_and_revoked_permissions() {
    let (_g, owner, _, store) = setup().await;
    enable_writes(&owner).await;
    start_owned_run(&store).await;
    owner
        .batch_execute(
            "UPDATE awr_team.executions SET contract_hash=repeat('d',64) WHERE work_id='a'",
        )
        .await
        .unwrap();
    let changed = store
        .query(TENANT, PROJECT, A, query("work.next"))
        .await
        .unwrap();
    assert_eq!(
        changed["data"]["items"][0]["navigation"],
        "recovery_required"
    );
    let changed = store
        .query(TENANT, PROJECT, A, own_query("work.recovery"))
        .await
        .unwrap();
    assert_eq!(changed["data"]["guidance"]["code"], "refresh_execution");
    owner.batch_execute("UPDATE awr_team.executions e SET contract_hash=c.contract_hash
        FROM awr_team.work_contracts c JOIN awr_team.projects p ON p.tenant_id=c.tenant_id AND p.id=c.project_id AND p.active_snapshot_id=c.snapshot_id
        WHERE e.tenant_id=c.tenant_id AND e.project_id=c.project_id AND e.work_id=c.work_id AND e.work_id='a'").await.unwrap();
    owner.batch_execute("UPDATE awr_team.projects SET coordinator_epoch='epoch-after-restart' WHERE id='reader-project' AND tenant_id='reader-tenant'").await.unwrap();
    let navigation = store
        .query(TENANT, PROJECT, A, query("work.next"))
        .await
        .unwrap();
    assert_eq!(
        navigation["data"]["items"][0]["navigation"],
        "recovery_required"
    );
    for op in ["session.inspect", "work.recovery"] {
        let current = store
            .query(TENANT, PROJECT, A, own_query(op))
            .await
            .unwrap();
        assert_eq!(current["data"]["guidance"]["code"], "refresh_execution");
    }
    owner.batch_execute("UPDATE awr_team.workstream_grants SET active=false,grant_version=grant_version+1 WHERE client_id='cli-a'").await.unwrap();
    for q in [
        query("work.next"),
        own_query("session.inspect"),
        own_query("work.recovery"),
    ] {
        assert!(matches!(
            store.query(TENANT, PROJECT, A, q).await,
            Err(PgError::Forbidden)
        ));
    }
    owner.batch_execute("UPDATE awr_team.workstream_grants SET active=true,grant_version=grant_version+1 WHERE client_id='cli-a'").await.unwrap();
    let recovered = store
        .query(TENANT, PROJECT, A, own_query("work.recovery"))
        .await
        .unwrap();
    assert_eq!(recovered["data"]["guidance"]["code"], "refresh_execution");
    assert_eq!(recovered["data"]["items"][0]["session_id"], "session-a");
}

#[tokio::test]
async fn task_delegated_agent_can_resume_its_own_live_run_without_borrowing_authority() {
    use awr_core::*;
    use awr_team_pg::AuthorizationStore;
    use std::collections::BTreeSet;

    let (_g, owner, db, store) = setup().await;
    owner.batch_execute("UPDATE awr_team.actors SET kind='agent' WHERE tenant_id='reader-tenant' AND id='agent';
        INSERT INTO awr_team.persons(tenant_id,project_id,id,display_name,status) VALUES('reader-tenant','reader-project','owner','Owner','active');
        INSERT INTO awr_team.person_agent_bindings(tenant_id,project_id,id,person_id,agent_id,status) VALUES('reader-tenant','reader-project','binding','owner','agent','active')").await.unwrap();
    enable_writes(&owner).await;
    let authorization = AgentAuthorization {
        id: "resume-authorization".into(),
        authorizer_person_id: PersonId::new("owner").unwrap(),
        responsible_person_id: PersonId::new("owner").unwrap(),
        subject_kind: ExecutionSubjectKind::Agent,
        subject_id: "agent".into(),
        client_id: "cli-a".into(),
        session_id: None,
        model_id: None,
        scope: AuthorizationScope::Task {
            project_id: PROJECT.into(),
            work_item_id: "a".into(),
        },
        actions: BTreeSet::from([
            AuthorizedAction::Inspect,
            AuthorizedAction::StartWork,
            AuthorizedAction::ClaimCoordination,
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
        binding_id: Some("binding".into()),
    };
    AuthorizationStore::from_config(common::with_app_role(&common::test_config(), &db))
        .issue(
            TENANT,
            PROJECT,
            &IssueAuthorizationRequest {
                request_key: "resume-grant".into(),
                authorization,
            },
        )
        .await
        .unwrap();
    start_owned_run(&store).await;
    let before = execution_state(&owner).await;
    let current = store
        .query(TENANT, PROJECT, A, query("work.next"))
        .await
        .unwrap();
    assert_eq!(current["data"]["items"].as_array().unwrap().len(), 1);
    assert_eq!(current["data"]["items"][0]["navigation"], "resume");
    assert_eq!(current["data"]["execution_authorized"], false);
    assert!(!current.to_string().contains("b-private"));
    for op in ["session.inspect", "work.recovery"] {
        let recovered = store
            .query(TENANT, PROJECT, A, own_query(op))
            .await
            .unwrap();
        assert!(!recovered["data"]["guidance"].is_null());
    }
    assert_eq!(execution_state(&owner).await, before);
}
