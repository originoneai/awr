//! Authenticated intake regressions, not native collaboration acceptance.
#![cfg(feature = "pg-tests")]
mod common;
#[path = "fixtures/workstream_access.rs"]
mod fixture;
use awr_core::*;
use awr_team_pg::{
    AuthorizationStore, PgError, WorkstreamCommand, WorkstreamQuery, WorkstreamReadStore,
};
use fixture::*;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use tokio_postgres::Client;

const SUPERVISOR: &str =
    "awr1.supervisor.dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
const OTHER_AGENT: &str =
    "awr1.other-agent.eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
const OTHER_CLIENT: &str =
    "awr1.other-client.ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff";

mod assignee_directory {
    use super::*;

    fn lookup(work: &str) -> awr_team_pg::WorkstreamQuery {
        let mut q = query("task.assignees");
        q.work_id = Some(work.into());
        q
    }

    async fn read(store: &WorkstreamReadStore, q: awr_team_pg::WorkstreamQuery) -> Value {
        store.query(TENANT, PROJECT, SUPERVISOR, q).await.unwrap()
    }

    async fn issue(admin: &Client, db: &str, id: &str, actions: &[AuthorizedAction], created: i64) {
        let grant = AgentAuthorization {
            id: id.into(),
            authorizer_person_id: PersonId::new("manager-person").unwrap(),
            responsible_person_id: PersonId::new("manager-person").unwrap(),
            subject_kind: ExecutionSubjectKind::Agent,
            subject_id: "reviewer".into(),
            client_id: "supervisor-client".into(),
            session_id: None,
            model_id: None,
            scope: AuthorizationScope::Task {
                project_id: PROJECT.into(),
                work_item_id: "a".into(),
            },
            actions: actions.iter().copied().collect(),
            expires_at_ms: None,
            status: AuthorizationStatus::Active,
            revoked_at_ms: None,
            revoked_by: None,
            verifiable_capabilities: vec![],
            self_reported_skill_hints: vec![],
            parent_authorization_id: None,
            maintainer_person_id: None,
            created_at_ms: created,
            binding_id: Some("manager-binding".into()),
        };
        let auths =
            AuthorizationStore::from_config(common::with_app_role(&common::test_config(), db));
        auths
            .issue(
                TENANT,
                PROJECT,
                &IssueAuthorizationRequest {
                    request_key: format!("issue-{id}"),
                    authorization: grant,
                },
            )
            .await
            .unwrap();
        assert_eq!(
            admin
                .query_one(
                    "SELECT count(*) FROM awr_team.agent_authorizations WHERE id=$1",
                    &[&id]
                )
                .await
                .unwrap()
                .get::<_, i64>(0),
            1
        );
    }

    async fn agent_supervisor(admin: &Client) {
        admin.batch_execute("UPDATE awr_team.actors SET kind='agent' WHERE id='reviewer';
            INSERT INTO awr_team.persons(tenant_id,project_id,id,display_name,status,member_identity)
              VALUES('reader-tenant','reader-project','manager-person','Manager','active',
                '{\"kind\":\"simulated_member\",\"controller_ref\":\"shared-controller\"}'::jsonb);
            INSERT INTO awr_team.person_agent_bindings(tenant_id,project_id,id,person_id,agent_id,status)
              VALUES('reader-tenant','reader-project','manager-binding','manager-person','reviewer','active')").await.unwrap();
    }

    #[tokio::test]
    async fn names_are_scoped_literal_unambiguous_and_read_only() {
        let (_guard, admin, db, store) = setup().await;
        enable_writes(&admin).await;
        members(&admin, &db).await;
        assert!(matches!(
            store
                .project_access()
                .inspect(TENANT, PROJECT, SUPERVISOR, "alice", "cli-a")
                .await,
            Err(PgError::Forbidden)
        ));
        let before = snapshot(&admin).await;
        let first = read(&store, lookup("a")).await;
        assert_eq!(
            first["data"]["items"],
            json!([
                {"name":"Alice","assignee_person_id":"alice"},
                {"name":"Bob","assignee_person_id":"bob"},
            ])
        );
        assert!(first["data"]["next_cursor"].is_null());
        assert_eq!(snapshot(&admin).await, before);
        for forbidden in [
            "secret_hash",
            "worker-b",
            "PRIVATE NEXT ACTION",
            "private-beta",
        ] {
            assert!(!first.to_string().contains(forbidden));
        }
        assert!(
            store
                .query(TENANT, PROJECT, SUPERVISOR, lookup("b-private"))
                .await
                .is_err()
        );
        assert!(matches!(
            store.query(TENANT, PROJECT, A, lookup("a")).await,
            Err(PgError::Forbidden)
        ));
        admin
            .batch_execute(
                "UPDATE awr_team.persons SET display_name='Mei%_ UI' WHERE id='alice';
            UPDATE awr_team.persons SET display_name='Mei plain' WHERE id='bob'",
            )
            .await
            .unwrap();
        let mut q = lookup("a");
        q.search = Some("%_".into());
        assert_eq!(
            read(&store, q).await["data"]["items"][0]["assignee_person_id"],
            "alice"
        );
        admin
            .batch_execute(
                "UPDATE awr_team.persons SET display_name='MEI' WHERE id IN ('alice','bob')",
            )
            .await
            .unwrap();
        let mut q = lookup("a");
        q.search = Some("mei".into());
        assert_eq!(
            read(&store, q).await["data"]["items"],
            json!([
                {"name":"MEI","assignee_person_id":"alice"},
                {"name":"MEI","assignee_person_id":"bob"},
            ])
        );
    }

    #[tokio::test]
    async fn one_combined_live_grant_is_required_and_action_only_grants_do_not_mask_it() {
        let (_guard, admin, db, store) = setup().await;
        enable_writes(&admin).await;
        members(&admin, &db).await;
        agent_supervisor(&admin).await;
        issue(
            &admin,
            &db,
            "earlier-assignment",
            &[AuthorizedAction::AssignWork],
            500,
        )
        .await;
        issue(
            &admin,
            &db,
            "separate-reader",
            &[AuthorizedAction::Inspect],
            1000,
        )
        .await;
        let before = snapshot(&admin).await;
        assert!(matches!(
            store.query(TENANT, PROJECT, SUPERVISOR, lookup("a")).await,
            Err(PgError::Forbidden)
        ));
        assert_ne!(
            prepare(&store, SUPERVISOR, "a").await["data"]["guidance"]["action"]["op"],
            "task.assignees"
        );
        assert_eq!(snapshot(&admin).await, before);
        issue(
            &admin,
            &db,
            "combined-directory",
            &[AuthorizedAction::Inspect, AuthorizedAction::AssignWork],
            2000,
        )
        .await;
        let result = read(&store, lookup("a")).await;
        assert_eq!(result["data"]["items"].as_array().unwrap().len(), 2);
        assert_eq!(
            prepare(&store, SUPERVISOR, "a").await["data"]["guidance"]["action"]["op"],
            "task.assignees"
        );
        assert!(
            store
                .query(TENANT, PROJECT, SUPERVISOR, lookup("b-private"))
                .await
                .is_err()
        );
        let mut q = lookup("a");
        q.limit = Some(1);
        q.cursor = Some(
            read(&store, q.clone()).await["data"]["next_cursor"]
                .as_str()
                .unwrap()
                .into(),
        );
        AuthorizationStore::from_config(common::with_app_role(&common::test_config(), &db))
            .revoke(
                TENANT,
                PROJECT,
                &RevokeAuthorizationRequest {
                    request_key: "revoke-directory".into(),
                    authorization_id: "combined-directory".into(),
                    revoked_by: PersonId::new("manager-person").unwrap(),
                    revoked_at_ms: 3000,
                    reason: "assignment scope ended".into(),
                },
            )
            .await
            .unwrap();
        let before = snapshot(&admin).await;
        assert!(matches!(
            store.query(TENANT, PROJECT, SUPERVISOR, q).await,
            Err(PgError::Forbidden)
        ));
        assert_eq!(snapshot(&admin).await, before);
    }

    #[tokio::test]
    async fn bounded_scanning_can_return_an_empty_page_without_exposing_hidden_ids() {
        let (_guard, admin, db, store) = setup().await;
        enable_writes(&admin).await;
        members(&admin, &db).await;
        admin.batch_execute("INSERT INTO awr_team.persons(tenant_id,project_id,id,display_name,status)
            SELECT 'reader-tenant','reader-project','00-hidden-'||lpad(n::text,3,'0'),'Withheld name','active'
            FROM generate_series(1,100) n").await.unwrap();
        let before = snapshot(&admin).await;
        let first = read(&store, lookup("a")).await;
        assert_eq!(first["data"]["items"], json!([]));
        let cursor = first["data"]["next_cursor"].as_str().unwrap();
        assert!(!cursor.contains("00-hidden") && !first.to_string().contains("Withheld name"));
        let mut q = lookup("a");
        q.cursor = Some(cursor.into());
        q.limit = Some(1);
        let second = read(&store, q.clone()).await;
        assert_eq!(second["data"]["items"][0]["assignee_person_id"], "alice");
        q.cursor = Some(second["data"]["next_cursor"].as_str().unwrap().into());
        let third = read(&store, q).await;
        assert_eq!(third["data"]["items"][0]["assignee_person_id"], "bob");
        assert!(third["data"]["next_cursor"].is_null());
        assert_eq!(snapshot(&admin).await, before);
    }

    #[tokio::test]
    async fn current_target_policy_is_shared_and_assignment_rechecks_after_lookup() {
        let (_guard, admin, db, store) = setup().await;
        enable_writes(&admin).await;
        members(&admin, &db).await;
        for (disable, restore) in [
            (
                "UPDATE awr_team.workstream_grants SET active=false WHERE actor_id='worker-b'",
                "UPDATE awr_team.workstream_grants SET active=true WHERE actor_id='worker-b'",
            ),
            (
                "UPDATE awr_team.person_agent_bindings SET status='disabled' WHERE id='bind-b'",
                "UPDATE awr_team.person_agent_bindings SET status='active' WHERE id='bind-b'",
            ),
            (
                "UPDATE awr_team.actors SET status='disabled' WHERE id='bob'",
                "UPDATE awr_team.actors SET status='active' WHERE id='bob'",
            ),
            (
                "UPDATE awr_team.persons SET status='disabled' WHERE id='bob'",
                "UPDATE awr_team.persons SET status='active' WHERE id='bob'",
            ),
            (
                "UPDATE awr_team.project_memberships SET business_roles='[\"observer\"]'::jsonb WHERE actor_id='bob'",
                "UPDATE awr_team.project_memberships SET business_roles='[\"developer\"]'::jsonb WHERE actor_id='bob'",
            ),
            (
                "UPDATE awr_team.workstream_grants SET authority_version=2 WHERE actor_id='worker-b'",
                "UPDATE awr_team.workstream_grants SET authority_version=1 WHERE actor_id='worker-b'",
            ),
        ] {
            assert_eq!(
                read(&store, lookup("a")).await["data"]["items"]
                    .as_array()
                    .unwrap()
                    .len(),
                2
            );
            let command = assign(&store, "a", "lookup-then-assign", "bob").await;
            admin.batch_execute(disable).await.unwrap();
            let before = snapshot(&admin).await;
            assert_eq!(
                read(&store, lookup("a")).await["data"]["items"]
                    .as_array()
                    .unwrap()
                    .len(),
                1
            );
            assert!(matches!(
                store
                    .commands()
                    .execute(TENANT, PROJECT, SUPERVISOR, command)
                    .await,
                Err(PgError::Forbidden)
            ));
            assert_eq!(snapshot(&admin).await, before);
            admin.batch_execute(restore).await.unwrap();
        }
    }

    #[tokio::test]
    async fn typed_access_change_invalidates_cursor_and_rejects_stale_assignment_atomically() {
        let (_guard, admin, db, store) = setup().await;
        enable_writes(&admin).await;
        members(&admin, &db).await;
        let mut q = lookup("a");
        q.limit = Some(1);
        q.cursor = Some(
            read(&store, q.clone()).await["data"]["next_cursor"]
                .as_str()
                .unwrap()
                .into(),
        );
        let old_command = assign(&store, "a", "assign-before-access-change", "bob").await;
        let mut owner = common::connect_config(&common::with_db(&common::test_config(), &db)).await;
        let plan = awr_team_pg::AccessPlan {
            protocol_version: 1,
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            actor: awr_team_pg::AccessActor {
                id: "worker-b".into(),
                kind: "agent".into(),
                display_name: "Worker B".into(),
            },
            client_id: "cli-b".into(),
            role: "developer".into(),
            business_roles: Some(BTreeSet::from([awr_team::BusinessRole::Developer])),
            assignment_grant: None,
            grants: vec![],
            credential: None,
            revoke_credentials: vec![],
            independent_review: false,
            agent_review: false,
        };
        let preview = awr_team_pg::OperatorAccess::preview(&mut owner, &plan)
            .await
            .unwrap();
        awr_team_pg::OperatorAccess::apply(
            &mut owner,
            &plan,
            "revoke-target-scope",
            preview["state_digest"].as_str().unwrap(),
            preview["plan_digest"].as_str().unwrap(),
        )
        .await
        .unwrap();
        let before = snapshot(&admin).await;
        assert!(matches!(
            store.query(TENANT, PROJECT, SUPERVISOR, q).await,
            Err(PgError::CursorExpired)
        ));
        assert!(
            store
                .commands()
                .execute(TENANT, PROJECT, SUPERVISOR, old_command)
                .await
                .is_err()
        );
        assert_eq!(
            read(&store, lookup("a")).await["data"]["items"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(snapshot(&admin).await, before);
    }

    #[tokio::test]
    async fn activated_task_contract_change_expires_directory_cursor_and_stale_assignment() {
        let (_guard, admin, db, store) = setup().await;
        enable_writes(&admin).await;
        members(&admin, &db).await;
        let mut q = lookup("a");
        q.limit = Some(1);
        let first = read(&store, q.clone()).await;
        q.cursor = Some(first["data"]["next_cursor"].as_str().unwrap().into());
        let old_command = assign(&store, "a", "assign-before-source-change", "bob").await;
        let mut bundle: Value = admin.query_one("SELECT jsonb_build_object(
            'codec',$3::text,'catalog',c.catalog_json,'contracts',(
              SELECT jsonb_agg(jsonb_build_object('workstream_id',o.workstream_id,'contract',w.contract_json) ORDER BY w.work_id)
              FROM awr_team.work_contracts w JOIN awr_team.workstream_snapshot_ownership o
                ON o.tenant_id=w.tenant_id AND o.project_id=w.project_id
                AND o.snapshot_id=w.snapshot_id AND o.scope_id=w.scope_id AND o.work_id=w.work_id
              WHERE w.tenant_id=p.tenant_id AND w.project_id=p.id AND w.snapshot_id=p.active_snapshot_id))
            FROM awr_team.projects p JOIN awr_team.workstream_catalogs c
              ON c.tenant_id=p.tenant_id AND c.project_id=p.id AND c.snapshot_id=p.active_snapshot_id
            WHERE p.tenant_id=$1 AND p.id=$2",
            &[&TENANT,&PROJECT,&awr_team::WorkstreamBundle::CODEC]).await.unwrap().get(0);
        // Assignment fences the selected task contract, not unrelated project
        // changes. Change that contract through reviewed source activation.
        bundle["contracts"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|entry| entry["contract"]["work_id"] == "a")
            .unwrap()["contract"]["acceptance"]
            .as_array_mut()
            .unwrap()
            .push(json!("record verified member dispatch"));
        admin
            .batch_execute(
                "INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status) VALUES
            ('reader-tenant','source-author','agent','Source author','active'),
            ('reader-tenant','source-reviewer','human','Source reviewer','active');
            INSERT INTO awr_team.project_memberships(tenant_id,project_id,actor_id,role) VALUES
            ('reader-tenant','reader-project','source-reviewer','reviewer')",
            )
            .await
            .unwrap();
        let source = awr_team_pg::SourceStore::from_config(common::with_app_role(
            &common::test_config(),
            &db,
        ));
        let candidate = source
            .ingest(awr_team_pg::IngestRequest {
                tenant_id: TENANT.into(),
                project_id: PROJECT.into(),
                actor_id: "source-author".into(),
                parser_version: "workstreams/1".into(),
                files: vec![
                    awr_team_pg::SourceFile {
                        path: "workstreams.json".into(),
                        bytes: serde_json::to_vec(&bundle).unwrap(),
                    },
                    awr_team_pg::SourceFile {
                        path: "docs/public-notes.md".into(),
                        bytes: b"# Public notes\nMember dispatch is part of acceptance.\n".to_vec(),
                    },
                ],
            })
            .await
            .unwrap();
        source
            .approve(
                TENANT,
                PROJECT,
                &candidate.proposal_id,
                "source-reviewer",
                &candidate.manifest_digest,
            )
            .await
            .unwrap();
        source
            .activate_workstreams(
                TENANT,
                PROJECT,
                "source-author",
                &candidate.proposal_id,
                &awr_team::SourceActivationPlan {
                    candidate_digest: candidate.manifest_digest.clone(),
                    parser_version: candidate.parser_version.clone(),
                    expected_authority_epoch: candidate.base_epoch.clone(),
                    approved_candidate_digest: candidate.manifest_digest.clone(),
                },
            )
            .await
            .unwrap();
        let before = snapshot(&admin).await;
        assert!(matches!(
            store.query(TENANT, PROJECT, SUPERVISOR, q).await,
            Err(PgError::CursorExpired)
        ));
        assert!(
            store
                .commands()
                .execute(TENANT, PROJECT, SUPERVISOR, old_command)
                .await
                .is_err()
        );
        let fresh = read(&store, lookup("a")).await;
        assert_ne!(fresh["source_snapshot_id"], first["source_snapshot_id"]);
        assert_eq!(fresh["data"]["items"].as_array().unwrap().len(), 2);
        assert_eq!(snapshot(&admin).await, before);
        let refreshed_command = assign(&store, "a", "assign-after-source-change", "bob").await;
        assert!(
            store
                .commands()
                .execute(TENANT, PROJECT, SUPERVISOR, refreshed_command)
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn cursor_and_guidance_respect_identity_search_recovery_and_context_boundaries() {
        let (_guard, admin, db, store) = setup().await;
        enable_writes(&admin).await;
        members(&admin, &db).await;
        let mut q = lookup("a");
        q.limit = Some(1);
        q.cursor = Some(
            read(&store, q.clone()).await["data"]["next_cursor"]
                .as_str()
                .unwrap()
                .into(),
        );
        let mut changed = q.clone();
        changed.search = Some("Bob".into());
        assert!(matches!(
            store.query(TENANT, PROJECT, SUPERVISOR, changed).await,
            Err(PgError::CursorExpired)
        ));
        let alternate =
            "awr1.directory-alt.1111111111111111111111111111111111111111111111111111111111111111";
        admin
            .execute(
                "INSERT INTO awr_team.credentials(tenant_id,id,actor_id,client_id,secret_hash)
            VALUES($1,'directory-alt','reviewer','supervisor-client',$2)",
                &[
                    &TENANT,
                    &awr_team_pg::workstream_credential_hash(alternate).unwrap(),
                ],
            )
            .await
            .unwrap();
        assert!(matches!(
            store.query(TENANT, PROJECT, alternate, q.clone()).await,
            Err(PgError::CursorExpired)
        ));
        let mut forged: Value = serde_json::from_str(q.cursor.as_ref().unwrap()).unwrap();
        forged["key"] = json!("hidden-member-selector");
        q.cursor = Some(forged.to_string());
        assert!(matches!(
            store.query(TENANT, PROJECT, SUPERVISOR, q).await,
            Err(PgError::CursorExpired)
        ));
        let p = prepare(&store, SUPERVISOR, "a").await;
        let hint = &p["data"]["guidance"];
        assert_eq!(hint["action"]["op"], "task.assignees");
        assert!(hint["action"].get("command_base").is_none());
        assert!(hint["action"].get("caller_slots").is_none());
        assert_eq!(hint["action"]["query"]["work_id"], "a");
        let note = hint["action"]["note"].as_str().unwrap();
        for entry in [
            "awr_team_command/task.assign",
            "assignee_person_id",
            "expected_responsibility_version",
            "responsibility.version",
        ] {
            assert!(note.contains(entry));
        }
        assert!(hint.to_string().len() < 900);
        for op in ["work.snapshot", "work.observe"] {
            let mut q = query(op);
            q.work_id = Some("a".into());
            let result = read(&store, q).await;
            assert_eq!(result["data"]["guidance"], *hint);
            if op == "work.snapshot" {
                assert_eq!(result["data"]["context_hash"], p["data"]["context_hash"]);
            }
        }
        admin.batch_execute("INSERT INTO awr_team.work_runtime(tenant_id,project_id,scope_id,work_id,state,recovery_blocked)
            VALUES('reader-tenant','reader-project','main','a','in_progress',true)").await.unwrap();
        assert_eq!(
            prepare(&store, SUPERVISOR, "a").await["data"]["guidance"]["action"]["op"],
            "work.recovery"
        );
        let mut tiny = query("work.prepare");
        tiny.work_id = Some("a".into());
        tiny.max_context_bytes = Some(1);
        let incomplete = store.query(TENANT, PROJECT, SUPERVISOR, tiny).await;
        assert!(
            incomplete.is_err()
                || incomplete.unwrap()["data"]["guidance"]["action"]["op"] != "task.assignees"
        );
    }
}

async fn members(admin: &Client, db: &str) {
    admin.batch_execute("UPDATE awr_team.actors SET kind='agent' WHERE id='agent';
        UPDATE awr_team.project_memberships SET role='developer',business_roles='[\"developer\"]'::jsonb WHERE actor_id='agent';
        UPDATE awr_team.project_memberships SET role='maintainer',business_roles='[\"supervisor\"]'::jsonb,assignment_grant=true WHERE actor_id='reviewer';
        INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status) VALUES
          ('reader-tenant','alice','agent','Member Alice','active'),
          ('reader-tenant','bob','agent','Member Bob','active'),
          ('reader-tenant','worker-b','agent','Worker B','active'),
          ('reader-tenant','worker-alt','agent','Alternate worker','active');
        INSERT INTO awr_team.project_memberships(tenant_id,project_id,actor_id,role,business_roles) VALUES
          ('reader-tenant','reader-project','alice','developer','[\"developer\"]'::jsonb),
          ('reader-tenant','reader-project','bob','developer','[\"developer\"]'::jsonb),
          ('reader-tenant','reader-project','worker-b','developer','[\"developer\"]'::jsonb),
          ('reader-tenant','reader-project','worker-alt','developer','[\"developer\"]'::jsonb);
        INSERT INTO awr_team.persons(tenant_id,project_id,id,display_name,status,member_identity) VALUES
          ('reader-tenant','reader-project','alice','Alice','active','{\"kind\":\"simulated_member\",\"controller_ref\":\"shared-controller\"}'::jsonb),
          ('reader-tenant','reader-project','bob','Bob','active','{\"kind\":\"simulated_member\",\"controller_ref\":\"shared-controller\"}'::jsonb);
        INSERT INTO awr_team.person_agent_bindings(tenant_id,project_id,id,person_id,agent_id,status) VALUES
          ('reader-tenant','reader-project','bind-a','alice','agent','active'),
          ('reader-tenant','reader-project','bind-b','bob','worker-b','active'),
          ('reader-tenant','reader-project','bind-alt','alice','worker-alt','active');
        UPDATE awr_team.credentials SET actor_id='worker-b' WHERE id='reader-b';").await.unwrap();
    for (actor, client) in [
        ("reviewer", "supervisor-client"),
        ("worker-b", "cli-b"),
        ("worker-alt", "cli-alt"),
        ("agent", "cli-other"),
    ] {
        admin.execute("INSERT INTO awr_team.workstream_grants(tenant_id,project_id,actor_id,client_id,workstream_id,authority_version,can_read,can_write)
            VALUES($1,$2,$3,$4,$5,1,true,true)",&[&TENANT,&PROJECT,&actor,&client,&Id::from(1).to_string()]).await.unwrap();
    }
    for (id, actor, client, token) in [
        ("supervisor", "reviewer", "supervisor-client", SUPERVISOR),
        ("other-agent", "worker-alt", "cli-alt", OTHER_AGENT),
        ("other-client", "agent", "cli-other", OTHER_CLIENT),
    ] {
        admin.execute("INSERT INTO awr_team.credentials(tenant_id,id,actor_id,client_id,secret_hash) VALUES($1,$2,$3,$4,$5)",
            &[&TENANT,&id,&actor,&client,&awr_team_pg::workstream_credential_hash(token).unwrap()]).await.unwrap();
    }
    let auths = AuthorizationStore::from_config(common::with_app_role(&common::test_config(), db));
    for (id, person, actor, client, binding) in [
        ("auth-a", "alice", "agent", "cli-a", "bind-a"),
        ("auth-b", "bob", "worker-b", "cli-b", "bind-b"),
        ("auth-alt", "alice", "worker-alt", "cli-alt", "bind-alt"),
        ("auth-other-client", "alice", "agent", "cli-other", "bind-a"),
    ] {
        let grant = AgentAuthorization {
            id: id.into(),
            authorizer_person_id: PersonId::new(person).unwrap(),
            responsible_person_id: PersonId::new(person).unwrap(),
            subject_kind: ExecutionSubjectKind::Agent,
            subject_id: actor.into(),
            client_id: client.into(),
            session_id: None,
            model_id: None,
            scope: AuthorizationScope::Workstream {
                project_id: PROJECT.into(),
                workstream_id: Id::from(1).to_string(),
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
            binding_id: Some(binding.into()),
        };
        auths
            .issue(
                TENANT,
                PROJECT,
                &IssueAuthorizationRequest {
                    request_key: format!("issue-{id}"),
                    authorization: grant,
                },
            )
            .await
            .unwrap();
    }
}

async fn snapshot(admin: &Client) -> Value {
    admin.query_one("SELECT jsonb_build_object(
        'responsibilities',(SELECT jsonb_agg(to_jsonb(r) ORDER BY work_id) FROM awr_team.task_responsibilities r),
        'responsibility_events',(SELECT jsonb_agg(to_jsonb(r) ORDER BY id) FROM awr_team.responsibility_events r),
        'responsibility_receipts',(SELECT jsonb_agg(to_jsonb(r) ORDER BY request_key) FROM awr_team.responsibility_receipts r),
        'claims',(SELECT jsonb_agg(to_jsonb(r) ORDER BY id) FROM awr_team.claims r),
        'runtime',(SELECT jsonb_agg(to_jsonb(r) ORDER BY work_id) FROM awr_team.work_runtime r),
        'events',(SELECT jsonb_agg(to_jsonb(r) ORDER BY id) FROM awr_team.events r),
        'operations',(SELECT jsonb_agg(to_jsonb(r) ORDER BY id) FROM awr_team.operations r),
        'persons',(SELECT jsonb_agg(to_jsonb(r) ORDER BY id) FROM awr_team.persons r),
        'revision',(SELECT project_revision FROM awr_team.projects WHERE tenant_id=$1 AND id=$2))",
        &[&TENANT,&PROJECT]).await.unwrap().get(0)
}

async fn start(store: &WorkstreamReadStore, token: &str, work: &str, request: &str) -> String {
    let p = prepare(store, token, work).await;
    store
        .commands()
        .execute(
            TENANT,
            PROJECT,
            token,
            command(
                &p,
                request,
                "session.start",
                json!({"conversation_id":request,
                    "client_info":{"product":"Synthetic Agent","capabilities":{
                        "model":"unsupported","usage":"unsupported","progress":"supported"}}}),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]["session_id"]
        .as_str()
        .unwrap()
        .into()
}

async fn start_without_client(
    store: &WorkstreamReadStore,
    token: &str,
    work: &str,
    request: &str,
) -> String {
    let p = prepare(store, token, work).await;
    store
        .commands()
        .execute(
            TENANT,
            PROJECT,
            token,
            command(
                &p,
                request,
                "session.start",
                json!({"conversation_id": request}),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]["session_id"]
        .as_str()
        .unwrap()
        .into()
}

async fn assign(
    store: &WorkstreamReadStore,
    work: &str,
    request: &str,
    target: &str,
) -> WorkstreamCommand {
    let p = prepare(store, SUPERVISOR, work).await;
    command(
        &p,
        request,
        "task.assign",
        json!({"assignee_person_id":target,
        "expected_responsibility_version":p["data"]["responsibility"]["version"]}),
    )
}

async fn take(
    store: &WorkstreamReadStore,
    token: &str,
    work: &str,
    session: &str,
    request: &str,
    accept: bool,
) -> WorkstreamCommand {
    let p = prepare(store, token, work).await;
    let mut args = json!({"session_id":session,"expected_session_version":"1",
        "expected_responsibility_version":p["data"]["responsibility"]["version"],
        "expected_work_version":p["data"]["runtime"]["work_version"].as_str().unwrap_or("0"),"ttl_seconds":60});
    if accept {
        args["assignment_request_key"] =
            p["data"]["responsibility"]["pending"]["transfer_request_key"].clone();
    }
    command(
        &p,
        request,
        if accept {
            "task.accept_assignment"
        } else {
            "task.claim_available"
        },
        args,
    )
}

#[tokio::test]
async fn supervisor_reserves_without_execution_session_and_target_accepts_atomically() {
    let (_guard, admin, db, store) = setup().await;
    enable_writes(&admin).await;
    members(&admin, &db).await;
    let before = snapshot(&admin).await;
    let reserved = store
        .commands()
        .execute(
            TENANT,
            PROJECT,
            SUPERVISOR,
            assign(&store, "a", "dispatch", "alice").await,
        )
        .await
        .unwrap();
    assert_eq!(
        reserved["receipt"]["data"]["coordination_claim_acquired"],
        false
    );
    assert_eq!(reserved["current_responsibility"]["owner"], "alice");
    assert_eq!(
        reserved["current_responsibility"]["pending"]["kind"],
        "no_acceptor"
    );
    assert_eq!(snapshot(&admin).await["claims"], before["claims"]);
    let accepted = store
        .commands()
        .execute(
            TENANT,
            PROJECT,
            A,
            take(&store, A, "a", "session-a", "accept", true).await,
        )
        .await
        .unwrap();
    assert!(accepted["current_responsibility"]["pending"].is_null());
    assert_eq!(
        accepted["current_responsibility"]["current_executor"]["agent_id"],
        "agent"
    );
    assert_eq!(accepted["receipt"]["data"]["state"], "active");
    assert_eq!(accepted["execution_authorized"], false);
    assert_eq!(
        snapshot(&admin).await["claims"].as_array().unwrap().len(),
        1
    );
}

#[tokio::test]
async fn prepare_guidance_provides_exact_session_and_atomic_intake_commands() {
    for accept_assignment in [false, true] {
        let (_guard, admin, db, store) = setup_with_assigned_tasks().await;
        let work = "aa-assigned";
        enable_writes(&admin).await;
        members(&admin, &db).await;
        if accept_assignment {
            store
                .commands()
                .execute(
                    TENANT,
                    PROJECT,
                    SUPERVISOR,
                    assign(&store, work, "guided-assignment", "alice").await,
                )
                .await
                .unwrap();
        }

        let prepared = prepare(&store, A, work).await;
        let action = &prepared["data"]["guidance"]["action"];
        assert_eq!(action["op"], "session.start");
        assert_eq!(
            action["caller_slots"],
            json!(["request_id", "args.conversation_id"])
        );
        let mut start = action["command_base"].clone();
        assert_eq!(start["op"], action["op"]);
        assert_eq!(start["args"], json!({}));
        assert!(start.get("request_id").is_none());
        start["request_id"] = json!(format!("guided-start-{accept_assignment}"));
        start["args"]["conversation_id"] =
            json!(format!("guided-conversation-{accept_assignment}"));
        start["args"]["client_info"] = json!({"product":"Synthetic Agent"});
        let started = store
            .commands()
            .execute(TENANT, PROJECT, A, serde_json::from_value(start).unwrap())
            .await
            .unwrap();
        let session = started["receipt"]["data"]["session_id"].as_str().unwrap();

        let mut observe = query("work.observe");
        observe.work_id = Some(work.into());
        observe.session_id = Some(session.into());
        let observed = store.query(TENANT, PROJECT, A, observe).await.unwrap();
        assert_no_prepare_base(&observed["data"]["guidance"]);

        let mut q = query("work.prepare");
        q.work_id = Some(work.into());
        q.session_id = Some(session.into());
        let prepared = store.query(TENANT, PROJECT, A, q).await.unwrap();
        let action = &prepared["data"]["guidance"]["action"];
        let expected_op = if accept_assignment {
            "task.accept_assignment"
        } else {
            "task.claim_available"
        };
        assert_eq!(action["op"], expected_op);
        assert_eq!(
            action["caller_slots"],
            json!(["request_id", "args.ttl_seconds"])
        );
        let mut take = action["command_base"].clone();
        assert_eq!(take["op"], action["op"]);
        assert_eq!(take["args"]["session_id"], session);
        assert_eq!(
            take["args"]["expected_session_version"],
            started["receipt"]["data"]["session_version"]
        );
        assert_eq!(
            take["args"]["expected_responsibility_version"],
            prepared["data"]["responsibility"]["version"]
        );
        assert!(prepared["data"]["runtime"].is_null());
        assert_eq!(take["args"]["expected_work_version"], "0");
        if accept_assignment {
            assert_eq!(
                take["args"]["assignment_request_key"],
                prepared["data"]["responsibility"]["pending"]["transfer_request_key"]
            );
        } else {
            assert!(take["args"].get("assignment_request_key").is_none());
        }
        assert!(take["args"].get("ttl_seconds").is_none());
        take["request_id"] = json!(format!("guided-take-{accept_assignment}"));
        take["args"]["ttl_seconds"] = json!(300);
        let taken = store
            .commands()
            .execute(TENANT, PROJECT, A, serde_json::from_value(take).unwrap())
            .await
            .unwrap();
        assert_eq!(taken["receipt"]["data"]["state"], "active");
        assert_eq!(taken["execution_authorized"], false);
    }
}

async fn entry_state(admin: &Client) -> Value {
    let mut state = snapshot(admin).await;
    state["executions"] = admin
        .query_one(
            "SELECT COALESCE(jsonb_agg(to_jsonb(e) ORDER BY id), '[]'::jsonb) FROM awr_team.executions e",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    state
}

async fn assert_entry_guidance(store: &WorkstreamReadStore, session: &str, op: &str) -> Value {
    let p = prepare(store, A, "a").await;
    let hint = &p["data"]["guidance"];
    assert_eq!(hint["action"]["op"], op);
    if op == "execution.prepare" {
        assert!(hint["action"]["command_base"].is_object());
        assert_eq!(
            hint["action"]["caller_slots"],
            json!(["request_id", "args.input_digest", "args.declared_scope"])
        );
    } else if op == "execution.start" {
        assert_eq!(
            hint["action"]["caller_slots"],
            json!(["request_id", "args.execution_mode"])
        );
        assert_eq!(hint["action"]["command_base"]["op"], op);
    } else if op == "session.checkpoint" {
        assert_checkpoint_command_base(hint, session, &p);
    } else {
        assert!(hint["action"].get("command_base").is_none());
        assert!(hint["action"].get("caller_slots").is_none());
    }
    assert_eq!(p["data"]["execution_admission"], "not_evaluated");
    let mut q = query("work.snapshot");
    q.work_id = Some("a".into());
    q.session_id = Some(session.into());
    let snapshot = store.query(TENANT, PROJECT, A, q).await.unwrap();
    assert_eq!(snapshot["data"]["context_hash"], p["data"]["context_hash"]);
    let snapshot_hint = &snapshot["data"]["guidance"];
    assert_eq!(snapshot_hint["action"]["op"], op);
    assert_no_prepare_base(snapshot_hint);
    assert_eq!(snapshot["data"]["observation"]["guidance"], *snapshot_hint);
    if !matches!(
        op,
        "execution.prepare" | "execution.start" | "session.checkpoint"
    ) {
        assert_eq!(*snapshot_hint, *hint);
    }
    assert_eq!(
        snapshot["data"]["observation"]["execution_authorized"],
        false
    );
    if matches!(
        op,
        "execution.prepare" | "execution.start" | "session.checkpoint"
    ) {
        let mut mandatory = snapshot["data"].clone();
        mandatory.as_object_mut().unwrap().remove("guidance");
        let budget = serde_json::to_vec(&mandatory).unwrap().len();
        let mut bounded = query("work.snapshot");
        bounded.work_id = Some("a".into());
        bounded.session_id = Some(session.into());
        bounded.max_context_bytes = Some(budget);
        let compact = store
            .query(TENANT, PROJECT, A, bounded.clone())
            .await
            .unwrap();
        assert!(compact["data"].get("guidance").is_none());
        assert_no_prepare_base(&compact["data"]["observation"]["guidance"]);
        assert!(serde_json::to_vec(&compact["data"]).unwrap().len() <= budget);
        bounded.max_context_bytes = Some(budget - 1);
        assert!(matches!(
            store.query(TENANT, PROJECT, A, bounded).await,
            Err(PgError::ContextIncomplete)
        ));
    }
    assert!(serde_json::to_vec(hint).unwrap().len() <= 4096);
    for key in ["when", "because", "action", "recheck_on"] {
        assert!(!hint[key].is_null());
    }
    for name in ["work.observe", "session.inspect", "work.recovery"] {
        let mut q = query(name);
        q.work_id = Some("a".into());
        q.session_id = Some(session.into());
        let current = store.query(TENANT, PROJECT, A, q).await.unwrap();
        assert_eq!(current["data"]["guidance"], *snapshot_hint, "{name}");
        assert_no_prepare_base(&current["data"]["guidance"]);
    }
    let next = store
        .query(TENANT, PROJECT, A, query("work.next"))
        .await
        .unwrap();
    let resume = next["data"]["resume"].as_array().unwrap();
    assert!(
        resume
            .iter()
            .any(|r| r["session_id"] == session && r["next_query"]["op"] == "work.observe")
    );
    p
}

async fn current_prepare_guidance(
    store: &WorkstreamReadStore,
    token: &str,
    session: &str,
) -> Value {
    let mut q = query("work.prepare");
    q.work_id = Some("a".into());
    q.session_id = Some(session.into());
    store.query(TENANT, PROJECT, token, q).await.unwrap()["data"]["guidance"].clone()
}

// Review selectors are optional and have lower priority than actionable guidance.
// Check both boundaries so extra metadata cannot displace the command base.
async fn prepared_command_bytes(
    store: &WorkstreamReadStore,
    session: &str,
    prepared: &Value,
) -> usize {
    let mut with_command = prepared["data"].clone();
    let selectors = with_command
        .as_object_mut()
        .unwrap()
        .remove("finding_references")
        .unwrap();
    assert!(selectors.is_object());
    assert!(with_command["guidance"]["action"]["command_base"].is_object());
    let size = serde_json::to_vec(&with_command).unwrap().len();
    let mut q = query("work.prepare");
    q.work_id = Some("a".into());
    q.session_id = Some(session.into());
    q.max_context_bytes = Some(size);
    let exact = store.query(TENANT, PROJECT, A, q).await.unwrap();
    assert_eq!(exact["data"], with_command);
    size
}

fn assert_no_prepare_base(hint: &Value) {
    assert!(hint["action"].get("command_base").is_none(), "{hint}");
    assert!(hint["action"].get("caller_slots").is_none(), "{hint}");
}

fn assert_checkpoint_command_base(hint: &Value, session: &str, prepared: &Value) {
    let action = &hint["action"];
    assert_eq!(action["op"], "session.checkpoint");
    let base = &action["command_base"];
    assert!(base.is_object(), "{hint}");
    assert_eq!(base["protocol_version"], 1);
    assert_eq!(base["op"], "session.checkpoint");
    assert_eq!(base["work_id"], prepared["data"]["work_id"]);
    assert_eq!(base["coordinator_epoch"], prepared["coordinator_epoch"]);
    assert_eq!(
        base["expected_project_revision"],
        prepared["project_revision"]
    );
    assert_eq!(
        base["expected_authority_version"],
        prepared["authority_version"]
    );
    assert_eq!(
        base["expected_ownership_version"],
        prepared["data"]["ownership_version"]
    );
    assert_eq!(
        base["expected_contract_hash"],
        prepared["data"]["contract_hash"]
    );
    assert_eq!(base["args"]["session_id"], session);
    assert_eq!(
        base["args"]["context_hash"],
        prepared["data"]["context_hash"]
    );
    assert_eq!(base["args"]["context_hash"].as_str().unwrap().len(), 64);
    assert!(
        !base["args"]["context_hash"]
            .as_str()
            .unwrap()
            .starts_with("sha256:")
    );
    assert!(base.get("request_id").is_none());
    assert!(base["args"].get("next_action").is_none());
    assert!(base["args"].get("open_loops").is_none());
    assert!(base["args"].get("client_info").is_none());
    assert!(base["args"].get("progress").is_none());
    assert!(base["args"].get("usage").is_none());
    assert!(base["args"].get("claim_id").is_none());
    assert!(base["args"].get("expected_fence").is_none());
    assert!(base["args"].get("expected_lease_version").is_none());
    assert!(base["args"].get("expected_work_version").is_none());
    let mut slots = vec![
        json!("request_id"),
        json!("args.next_action"),
        json!("args.open_loops"),
    ];
    if hint["code"] == "declare_client" {
        slots.push(json!("args.client_info"));
    }
    assert_eq!(action["caller_slots"], json!(slots));
}

fn intake_prepare_query(response: &Value, session: &str) -> WorkstreamQuery {
    let guidance = &response["guidance"];
    assert_eq!(guidance["action"]["op"], "work.prepare");
    assert!(guidance["action"].get("command_base").is_none());
    assert!(guidance["action"].get("caller_slots").is_none());
    let query = &guidance["action"]["query"];
    assert_eq!(query["protocol_version"], 1);
    assert_eq!(query["op"], "work.prepare");
    assert_eq!(query["workstream_id"], response["receipt"]["workstream_id"]);
    assert_eq!(query["work_id"], response["receipt"]["work_id"]);
    assert_eq!(query["session_id"], session);
    serde_json::from_value(query.clone()).unwrap()
}

#[tokio::test]
async fn both_intake_paths_guide_owned_preparation_and_exact_execution_admission() {
    for accept in [true, false] {
        let (_guard, admin, db, store) = setup().await;
        enable_writes(&admin).await;
        members(&admin, &db).await;
        let mut contract: awr_team::WorkContract = serde_json::from_value(
            admin
                .query_one(
                    "SELECT contract_json FROM awr_team.work_contracts WHERE tenant_id=$1 AND project_id=$2 AND scope_id='main' AND work_id='a'",
                    &[&TENANT, &PROJECT],
                )
                .await
                .unwrap()
                .get(0),
        )
        .unwrap();
        contract.scope_paths.push("test".into());
        let contract_hash = contract.hash().unwrap();
        admin
            .execute(
                "UPDATE awr_team.work_contracts SET contract_json=$3,contract_hash=$4 WHERE tenant_id=$1 AND project_id=$2 AND scope_id='main' AND work_id='a'",
                &[&TENANT, &PROJECT, &json!(contract), &contract_hash],
            )
            .await
            .unwrap();
        let session = start(&store, A, "a", "entry-session").await;
        if accept {
            store
                .commands()
                .execute(
                    TENANT,
                    PROJECT,
                    SUPERVISOR,
                    assign(&store, "a", "entry-assignment", "alice").await,
                )
                .await
                .unwrap();
        }
        let mut intake = take(&store, A, "a", &session, "entry-take", accept).await;
        intake.args["ttl_seconds"] = json!(300);
        let taken = store
            .commands()
            .execute(TENANT, PROJECT, A, intake)
            .await
            .unwrap();
        let claim = &taken["receipt"]["data"];
        assert_eq!(taken["execution_authorized"], false);
        let pointed = store
            .query(TENANT, PROJECT, A, intake_prepare_query(&taken, &session))
            .await
            .unwrap();
        let before = entry_state(&admin).await;
        let p = assert_entry_guidance(&store, &session, "execution.prepare").await;
        assert_eq!(pointed["data"]["guidance"], p["data"]["guidance"]);
        assert_eq!(entry_state(&admin).await, before);
        let enriched_bytes = prepared_command_bytes(&store, &session, &p).await;
        let mut bounded_query = query("work.prepare");
        bounded_query.work_id = Some("a".into());
        bounded_query.session_id = Some(session.clone());
        bounded_query.max_context_bytes = Some(enriched_bytes - 1);
        let bounded = store
            .query(TENANT, PROJECT, A, bounded_query)
            .await
            .unwrap();
        assert_eq!(
            bounded["data"]["guidance"]["action"]["op"],
            "execution.prepare"
        );
        assert_no_prepare_base(&bounded["data"]["guidance"]);
        assert!(
            bounded["data"]["guidance"]["action"]
                .get("caller_slots")
                .is_none()
        );
        assert!(serde_json::to_vec(&bounded["data"]).unwrap().len() < enriched_bytes);
        let input = "a".repeat(64);
        let mut prepare_command = pointed["data"]["guidance"]["action"]["command_base"].clone();
        prepare_command["request_id"] = json!("entry-prepare");
        prepare_command["args"]["input_digest"] = json!(input);
        let allowed_scope = pointed["data"]["visible_contract"]["scope_paths"]
            .as_array()
            .unwrap();
        assert_eq!(allowed_scope, &vec![json!("src"), json!("test")]);
        let note = pointed["data"]["guidance"]["action"]["note"]
            .as_str()
            .unwrap();
        assert!(note.contains("all intended effects"));
        assert!(note.contains("including baseline imports"));
        assert!(note.contains("work.prepare.data.visible_contract.scope_paths"));
        assert!(note.contains("same expected_contract_hash"));
        prepare_command["args"]["declared_scope"] = json!(["src"]);
        assert!(
            prepare_command["args"]["declared_scope"]
                .as_array()
                .unwrap()
                .len()
                < allowed_scope.len()
        );
        let prepare_command: WorkstreamCommand = serde_json::from_value(prepare_command).unwrap();
        // The project revision is an audit cursor. An unrelated advance alone
        // must not invalidate the otherwise current base.
        admin
            .execute(
                "UPDATE awr_team.projects SET project_revision=project_revision+1 WHERE tenant_id=$1 AND id=$2",
                &[&TENANT, &PROJECT],
            )
            .await
            .unwrap();
        let prepared = store
            .commands()
            .execute(TENANT, PROJECT, A, prepare_command)
            .await
            .unwrap();
        assert_eq!(prepared["receipt"]["data"]["dispatched"], false);
        let before = entry_state(&admin).await;
        let p = assert_entry_guidance(&store, &session, "execution.start").await;
        assert_eq!(entry_state(&admin).await, before);
        let execution = &prepared["receipt"]["data"];
        let mut start = p["data"]["guidance"]["action"]["command_base"].clone();
        assert_eq!(start["args"]["session_id"], session);
        assert_eq!(start["args"]["claim_id"], claim["claim_id"]);
        assert_eq!(start["args"]["expected_fence"], claim["fence"]);
        assert_eq!(
            start["args"]["expected_lease_version"],
            claim["lease_version"]
        );
        assert_eq!(start["args"]["execution_id"], execution["execution_id"]);
        assert_eq!(
            start["args"]["expected_execution_version"],
            execution["execution_version"]
        );
        assert_eq!(start["args"]["expected_input_digest"], input);
        assert_eq!(
            start["args"]["expected_work_version"],
            p["data"]["runtime"]["work_version"]
        );
        assert_eq!(start["args"]["expected_session_version"], "1");
        start["request_id"] = json!("entry-start");
        start["args"]["execution_mode"] = json!("caller_managed");
        store
            .commands()
            .execute(TENANT, PROJECT, A, serde_json::from_value(start).unwrap())
            .await
            .unwrap();
        let before = entry_state(&admin).await;
        assert_entry_guidance(&store, &session, "session.checkpoint").await;
        let mut q = query("work.observe");
        q.work_id = Some("a".into());
        q.session_id = Some(session.into());
        let observed = store.query(TENANT, PROJECT, A, q).await.unwrap();
        assert_eq!(observed["data"]["execution"]["state"], "running");
        assert_eq!(observed["data"]["execution_authorized"], false);
        assert_eq!(entry_state(&admin).await, before);
        admin.batch_execute("UPDATE awr_team.workstream_grants SET can_write=false,grant_version=grant_version+1 WHERE client_id='cli-a'").await.unwrap();
        let p = prepare(&store, A, "a").await;
        assert_eq!(p["data"]["guidance"]["action"]["op"], "work.next");
    }
}

#[tokio::test]
async fn declare_client_checkpoint_base_then_refresh_prepare_uses_new_session_version() {
    let (_guard, admin, db, store) = setup().await;
    enable_writes(&admin).await;
    members(&admin, &db).await;
    let session = start_without_client(&store, A, "a", "undeclared-session").await;
    let mut intake = take(&store, A, "a", &session, "undeclared-take", false).await;
    intake.args["ttl_seconds"] = json!(300);
    let taken = store
        .commands()
        .execute(TENANT, PROJECT, A, intake)
        .await
        .unwrap();
    assert_eq!(taken["execution_authorized"], false);
    assert_no_prepare_base(&current_prepare_guidance(&store, OTHER_CLIENT, &session).await);

    admin
        .execute(
            "UPDATE awr_team.work_contracts SET definition_state='archived' WHERE tenant_id=$1 AND project_id=$2 AND work_id='a'",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap();
    let inactive = current_prepare_guidance(&store, A, &session).await;
    assert_ne!(inactive["action"]["op"], "execution.prepare");
    assert_no_prepare_base(&inactive);
    admin
        .execute(
            "UPDATE awr_team.work_contracts SET definition_state='enabled' WHERE tenant_id=$1 AND project_id=$2 AND work_id='a'",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap();

    let pointed = store
        .query(TENANT, PROJECT, A, intake_prepare_query(&taken, &session))
        .await
        .unwrap();
    let hint = &pointed["data"]["guidance"];
    assert_eq!(hint["code"], "declare_client");
    assert_eq!(hint["action"]["op"], "session.checkpoint");
    assert_checkpoint_command_base(hint, &session, &pointed);
    assert_eq!(
        hint["action"]["command_base"]["args"]["expected_session_version"],
        "1"
    );
    assert_eq!(
        hint["action"]["caller_slots"],
        json!([
            "request_id",
            "args.next_action",
            "args.open_loops",
            "args.client_info"
        ])
    );
    let p = assert_entry_guidance(&store, &session, "session.checkpoint").await;
    assert_eq!(p["data"]["guidance"]["code"], "declare_client");
    assert_eq!(p["data"]["guidance"], pointed["data"]["guidance"]);

    let enriched_bytes = prepared_command_bytes(&store, &session, &p).await;
    let mut bounded_query = query("work.prepare");
    bounded_query.work_id = Some("a".into());
    bounded_query.session_id = Some(session.clone());
    bounded_query.max_context_bytes = Some(enriched_bytes - 1);
    let bounded = store
        .query(TENANT, PROJECT, A, bounded_query)
        .await
        .unwrap();
    assert_eq!(
        bounded["data"]["guidance"]["action"]["op"],
        "session.checkpoint"
    );
    assert_no_prepare_base(&bounded["data"]["guidance"]);

    let mut checkpoint = p["data"]["guidance"]["action"]["command_base"].clone();
    checkpoint["request_id"] = json!("declare-client");
    checkpoint["args"]["next_action"] =
        json!("Continue owned preparation after declaring client capabilities");
    checkpoint["args"]["open_loops"] = json!(["Keep the live claim until execution is prepared"]);
    checkpoint["args"]["client_info"] = json!({
        "product":"Synthetic Agent",
        "capabilities":{"model":"unknown","usage":"unknown","progress":"unknown"}
    });
    let committed = store
        .commands()
        .execute(
            TENANT,
            PROJECT,
            A,
            serde_json::from_value(checkpoint.clone()).unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(committed["receipt"]["data"]["session_version"], "2");

    checkpoint["request_id"] = json!("stale-declare-client");
    assert!(matches!(
        store
            .commands()
            .execute(
                TENANT,
                PROJECT,
                A,
                serde_json::from_value(checkpoint.clone()).unwrap()
            )
            .await,
        Err(PgError::PreconditionsChanged)
    ));

    let refreshed = prepare(&store, A, "a").await;
    assert_eq!(
        refreshed["data"]["guidance"]["action"]["op"],
        "execution.prepare"
    );
    let base = &refreshed["data"]["guidance"]["action"]["command_base"];
    assert!(base.is_object());
    assert_eq!(base["args"]["session_id"], session);
    assert_eq!(base["args"]["expected_session_version"], "2");
    assert_eq!(
        refreshed["data"]["guidance"]["action"]["caller_slots"],
        json!(["request_id", "args.input_digest", "args.declared_scope"])
    );
    // Refresh every other binding so the old session version is the sole stale
    // precondition, rather than letting an old project revision hide a regression.
    checkpoint["request_id"] = json!("stale-session-version-only");
    checkpoint["expected_project_revision"] = refreshed["project_revision"].clone();
    checkpoint["args"]["context_hash"] = refreshed["data"]["context_hash"].clone();
    assert_eq!(checkpoint["args"]["expected_session_version"], "1");
    assert!(matches!(
        store
            .commands()
            .execute(
                TENANT,
                PROJECT,
                A,
                serde_json::from_value(checkpoint).unwrap()
            )
            .await,
        Err(PgError::PreconditionsChanged)
    ));
    assert_no_prepare_base(&current_prepare_guidance(&store, OTHER_CLIENT, &session).await);
}

#[tokio::test]
async fn checkpoint_base_without_a_claim_preserves_read_only_and_session_guards() {
    let (_guard, admin, db, store) = setup().await;
    enable_writes(&admin).await;
    members(&admin, &db).await;
    let session = start_without_client(&store, A, "a", "unclaimed-session").await;
    let mut q = query("work.prepare");
    q.work_id = Some("a".into());
    q.session_id = Some(session.clone());
    let prepared = store.query(TENANT, PROJECT, A, q.clone()).await.unwrap();
    assert_eq!(prepared["data"]["guidance"]["code"], "declare_client");
    assert_checkpoint_command_base(&prepared["data"]["guidance"], &session, &prepared);
    let before = entry_state(&admin).await;
    assert!(before["claims"].is_null());
    assert_eq!(before["executions"], json!([]));

    admin.batch_execute("UPDATE awr_team.workstream_grants SET can_write=false,grant_version=grant_version+1 WHERE client_id='cli-a'").await.unwrap();
    assert_no_prepare_base(&current_prepare_guidance(&store, A, &session).await);
    admin.batch_execute("UPDATE awr_team.workstream_grants SET can_write=true,grant_version=grant_version+1 WHERE client_id='cli-a'").await.unwrap();

    let prepared = store.query(TENANT, PROJECT, A, q).await.unwrap();
    let hint = &prepared["data"]["guidance"];
    assert_checkpoint_command_base(hint, &session, &prepared);
    let mut checkpoint = hint["action"]["command_base"].clone();
    checkpoint["request_id"] = json!("declare-without-claim");
    checkpoint["args"]["next_action"] = json!("Inspect the ready pool after declaring the client");
    checkpoint["args"]["open_loops"] = json!([]);
    checkpoint["args"]["client_info"] = json!({"product":"Synthetic Agent"});
    let committed = store
        .commands()
        .execute(
            TENANT,
            PROJECT,
            A,
            serde_json::from_value(checkpoint).unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(committed["receipt"]["data"]["session_version"], "2");
    let after = entry_state(&admin).await;
    assert_eq!(after["claims"], before["claims"]);
    assert_eq!(after["executions"], before["executions"]);

    admin
        .execute(
            "UPDATE awr_team.sessions SET state='ended',session_version=session_version+1 WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
            &[&TENANT, &PROJECT, &session],
        )
        .await
        .unwrap();
    assert_no_prepare_base(&current_prepare_guidance(&store, A, &session).await);
}

#[tokio::test]
async fn command_base_requires_current_owner_session_claim_context_epoch_and_authority() {
    let (_guard, admin, db, store) = setup().await;
    enable_writes(&admin).await;
    members(&admin, &db).await;
    let session = start(&store, A, "a", "base-eligibility-session").await;
    let mut intake = take(&store, A, "a", &session, "base-eligibility-take", false).await;
    intake.args["ttl_seconds"] = json!(300);
    let taken = store
        .commands()
        .execute(TENANT, PROJECT, A, intake)
        .await
        .unwrap();
    let prepared = store
        .query(TENANT, PROJECT, A, intake_prepare_query(&taken, &session))
        .await
        .unwrap();
    assert!(prepared["data"]["guidance"]["action"]["command_base"].is_object());
    let epoch = taken["receipt"]["coordinator_epoch"]
        .as_str()
        .unwrap()
        .to_string();

    let other_client = current_prepare_guidance(&store, OTHER_CLIENT, &session).await;
    assert_no_prepare_base(&other_client);

    admin
        .execute(
            "UPDATE awr_team.task_responsibilities SET owner_person_id='bob',version=version+1 WHERE tenant_id=$1 AND project_id=$2 AND work_id='a'",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap();
    assert_no_prepare_base(&current_prepare_guidance(&store, A, &session).await);
    admin
        .execute(
            "UPDATE awr_team.task_responsibilities SET owner_person_id='alice',version=version+1 WHERE tenant_id=$1 AND project_id=$2 AND work_id='a'",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap();

    admin
        .execute(
            "UPDATE awr_team.work_contracts SET definition_state='archived' WHERE tenant_id=$1 AND project_id=$2 AND work_id='a'",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap();
    assert_no_prepare_base(&current_prepare_guidance(&store, A, &session).await);
    admin
        .execute(
            "UPDATE awr_team.work_contracts SET definition_state='enabled' WHERE tenant_id=$1 AND project_id=$2 AND work_id='a'",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap();

    admin
        .execute(
            "UPDATE awr_team.claims SET expires_at=clock_timestamp()-interval '1 second' WHERE tenant_id=$1 AND project_id=$2 AND work_id='a'",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap();
    assert_no_prepare_base(&current_prepare_guidance(&store, A, &session).await);
    admin
        .execute(
            "UPDATE awr_team.claims SET expires_at=clock_timestamp()+interval '5 minutes',coordinator_epoch='old-epoch' WHERE tenant_id=$1 AND project_id=$2 AND work_id='a'",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap();
    assert_no_prepare_base(&current_prepare_guidance(&store, A, &session).await);
    admin
        .execute(
            "UPDATE awr_team.claims SET coordinator_epoch=$3 WHERE tenant_id=$1 AND project_id=$2 AND work_id='a'",
            &[&TENANT, &PROJECT, &epoch],
        )
        .await
        .unwrap();

    admin
        .execute(
            "UPDATE awr_team.sessions SET state='ended',session_version=session_version+1 WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
            &[&TENANT, &PROJECT, &session],
        )
        .await
        .unwrap();
    assert_no_prepare_base(&current_prepare_guidance(&store, A, &session).await);
}

#[tokio::test]
async fn successful_intake_omits_command_base_without_execution_authority() {
    let (_guard, admin, db, store) = setup().await;
    enable_writes(&admin).await;
    members(&admin, &db).await;
    let session = start(&store, A, "a", "coordination-session").await;
    let auths = AuthorizationStore::from_config(common::with_app_role(&common::test_config(), &db));
    let original = auths.get(TENANT, PROJECT, "auth-a").await.unwrap().unwrap();
    auths
        .revoke(
            TENANT,
            PROJECT,
            &RevokeAuthorizationRequest {
                request_key: "revoke-execution-before-intake".into(),
                authorization_id: original.id.clone(),
                revoked_by: original.authorizer_person_id.clone(),
                revoked_at_ms: 2000,
                reason: "Retain coordination without execution".into(),
            },
        )
        .await
        .unwrap();
    let mut coordination = original;
    coordination.id = "coordination-intake-only".into();
    coordination.actions = BTreeSet::from([
        AuthorizedAction::Inspect,
        AuthorizedAction::ClaimCoordination,
    ]);
    coordination.created_at_ms = 2001;
    auths
        .issue(
            TENANT,
            PROJECT,
            &IssueAuthorizationRequest {
                request_key: "issue-coordination-intake-only".into(),
                authorization: coordination,
            },
        )
        .await
        .unwrap();

    let mut intake = take(&store, A, "a", &session, "coordination-only-take", false).await;
    intake.args["ttl_seconds"] = json!(300);
    let taken = store
        .commands()
        .execute(TENANT, PROJECT, A, intake)
        .await
        .unwrap();
    assert_eq!(taken["execution_authorized"], false);
    assert!(!taken.to_string().contains("command_base"));
    let fresh = store
        .query(TENANT, PROJECT, A, intake_prepare_query(&taken, &session))
        .await
        .unwrap();
    let hint = &fresh["data"]["guidance"];
    assert_eq!(hint["code"], "inspect_only");
    assert_no_prepare_base(hint);
}

#[tokio::test]
async fn intake_pointer_defers_ttl_guidance_to_fresh_work_prepare() {
    let mut expected_pointer = None;
    for ttl_seconds in [1, 60, 300] {
        let (_guard, admin, db, store) = setup().await;
        enable_writes(&admin).await;
        members(&admin, &db).await;
        let session = start(&store, A, "a", "ttl-session").await;
        let mut intake = take(&store, A, "a", &session, "ttl-take", false).await;
        intake.args["ttl_seconds"] = json!(ttl_seconds);
        let taken = store
            .commands()
            .execute(TENANT, PROJECT, A, intake)
            .await
            .unwrap();
        let mut pointer = taken["guidance"]["action"]["query"].clone();
        pointer["session_id"] = json!("<current-session>");
        if let Some(expected) = &expected_pointer {
            assert_eq!(&pointer, expected);
        } else {
            expected_pointer = Some(pointer);
        }
        let fresh = store
            .query(TENANT, PROJECT, A, intake_prepare_query(&taken, &session))
            .await
            .unwrap();
        let hint = &fresh["data"]["guidance"];
        if ttl_seconds == 1 {
            assert!(
                matches!(
                    hint["action"]["op"].as_str(),
                    Some("claim.renew" | "claim.inspect")
                ),
                "{hint}"
            );
            assert_no_prepare_base(hint);
        } else if ttl_seconds == 60 {
            assert_eq!(hint["action"]["op"], "claim.renew");
            assert_no_prepare_base(hint);
        } else {
            assert_eq!(hint["action"]["op"], "execution.prepare");
            assert!(hint["action"]["command_base"].is_object());
        }
    }
}

#[tokio::test]
async fn execution_entry_guidance_requires_current_task_execution_authority() {
    for has_prepared_execution in [false, true] {
        let (_guard, admin, db, store) = setup().await;
        enable_writes(&admin).await;
        members(&admin, &db).await;
        let session = start(&store, A, "a", "authority-session").await;
        let mut intake = take(&store, A, "a", &session, "authority-take", false).await;
        intake.args["ttl_seconds"] = json!(300);
        let taken = store
            .commands()
            .execute(TENANT, PROJECT, A, intake)
            .await
            .unwrap();
        let claim = &taken["receipt"]["data"];
        let input = "b".repeat(64);
        let p = prepare(&store, A, "a").await;
        let args = json!({"session_id":session,"expected_session_version":"1",
            "claim_id":claim["claim_id"],"expected_fence":claim["fence"],
            "expected_lease_version":claim["lease_version"],
            "expected_work_version":p["data"]["runtime"]["work_version"],
            "input_digest":input,"declared_scope":["src"]});
        let prepared = if has_prepared_execution {
            Some(
                store
                    .commands()
                    .execute(
                        TENANT,
                        PROJECT,
                        A,
                        command(&p, "authority-prepare", "execution.prepare", args.clone()),
                    )
                    .await
                    .unwrap(),
            )
        } else {
            None
        };
        let op = if has_prepared_execution {
            "execution.start"
        } else {
            "execution.prepare"
        };
        let request_args = prepared.as_ref().map_or(args, |receipt| {
            let e = &receipt["receipt"]["data"];
            json!({"session_id":session,"expected_session_version":"1",
                "claim_id":claim["claim_id"],"expected_fence":claim["fence"],
                "expected_lease_version":claim["lease_version"],
                "expected_work_version":p["data"]["runtime"]["work_version"],
                "execution_id":e["execution_id"],"expected_execution_version":e["execution_version"],
                "execution_mode":"caller_managed","expected_input_digest":input})
        });
        let auths =
            AuthorizationStore::from_config(common::with_app_role(&common::test_config(), &db));
        let original = auths.get(TENANT, PROJECT, "auth-a").await.unwrap().unwrap();
        auths
            .revoke(
                TENANT,
                PROJECT,
                &RevokeAuthorizationRequest {
                    request_key: "revoke-original".into(),
                    authorization_id: original.id.clone(),
                    revoked_by: original.authorizer_person_id.clone(),
                    revoked_at_ms: 2000,
                    reason: "Restrict execution while retaining inspection and coordination".into(),
                },
            )
            .await
            .unwrap();
        let mut coordination = original.clone();
        coordination.id = "coordination-only".into();
        coordination.actions = BTreeSet::from([
            AuthorizedAction::Inspect,
            AuthorizedAction::ClaimCoordination,
        ]);
        coordination.created_at_ms = 2001;
        auths
            .issue(
                TENANT,
                PROJECT,
                &IssueAuthorizationRequest {
                    request_key: "issue-coordination-only".into(),
                    authorization: coordination,
                },
            )
            .await
            .unwrap();
        let mut execution = original.clone();
        execution.id = "other-task-execution".into();
        execution.actions = BTreeSet::from([AuthorizedAction::StartWork]);
        execution.scope = AuthorizationScope::Task {
            project_id: PROJECT.into(),
            work_item_id: "b".into(),
        };
        execution.created_at_ms = 3000;
        for (stage, grant) in [("absent", None), ("other-task", Some(execution.clone()))] {
            if let Some(grant) = grant {
                auths
                    .issue(
                        TENANT,
                        PROJECT,
                        &IssueAuthorizationRequest {
                            request_key: format!("issue-{}", grant.id),
                            authorization: grant,
                        },
                    )
                    .await
                    .unwrap();
            }
            let before = entry_state(&admin).await;
            let p = assert_entry_guidance(&store, &session, "work.next").await;
            assert_eq!(p["data"]["guidance"]["code"], "inspect_only");
            assert!(matches!(
                store
                    .commands()
                    .execute(
                        TENANT,
                        PROJECT,
                        A,
                        command(&p, &format!("denied-{stage}"), op, request_args.clone())
                    )
                    .await,
                Err(PgError::Forbidden)
            ));
            assert_eq!(entry_state(&admin).await, before);
        }
        execution.id = "current-task-execution".into();
        execution.scope = AuthorizationScope::Task {
            project_id: PROJECT.into(),
            work_item_id: "a".into(),
        };
        execution.created_at_ms = 4000;
        auths
            .issue(
                TENANT,
                PROJECT,
                &IssueAuthorizationRequest {
                    request_key: "issue-current-task-execution".into(),
                    authorization: execution.clone(),
                },
            )
            .await
            .unwrap();
        let before = entry_state(&admin).await;
        assert_entry_guidance(&store, &session, op).await;
        assert_eq!(entry_state(&admin).await, before);
        auths
            .revoke(
                TENANT,
                PROJECT,
                &RevokeAuthorizationRequest {
                    request_key: "revoke-current-task-execution".into(),
                    authorization_id: execution.id,
                    revoked_by: original.authorizer_person_id,
                    revoked_at_ms: 5000,
                    reason: "Execution authority was revoked".into(),
                },
            )
            .await
            .unwrap();
        let before = entry_state(&admin).await;
        let p = assert_entry_guidance(&store, &session, "work.next").await;
        assert_eq!(p["data"]["guidance"]["code"], "inspect_only");
        assert!(matches!(
            store
                .commands()
                .execute(
                    TENANT,
                    PROJECT,
                    A,
                    command(&p, "denied-revoked", op, request_args)
                )
                .await,
            Err(PgError::Forbidden)
        ));
        assert_eq!(entry_state(&admin).await, before);
    }
}

#[tokio::test]
async fn two_simulated_members_self_claiming_have_one_atomic_winner() {
    let (_guard, admin, db, store) = setup().await;
    enable_writes(&admin).await;
    members(&admin, &db).await;
    let bob_session = start(&store, B, "a", "bob-session").await;
    let a = take(&store, A, "a", "session-a", "shared-public-id", false).await;
    let b = take(&store, B, "a", &bob_session, "shared-public-id", false).await;
    let commands = store.commands();
    let (a, b) = tokio::join!(
        commands.execute(TENANT, PROJECT, A, a),
        commands.execute(TENANT, PROJECT, B, b)
    );
    assert_ne!(a.is_ok(), b.is_ok());
    let winner = a.as_ref().ok().or(b.as_ref().ok()).unwrap();
    let state = snapshot(&admin).await;
    assert_eq!(state["claims"].as_array().unwrap().len(), 1);
    assert_eq!(state["responsibilities"].as_array().unwrap().len(), 1);
    assert_eq!(
        state["responsibilities"][0]["owner_person_id"],
        winner["current_responsibility"]["owner"]
    );
    assert_eq!(winner["execution_authorized"], false);
    assert!(matches!(
        a.err().or(b.err()),
        Some(PgError::ClaimHeld | PgError::PreconditionsChanged)
    ));
}

#[tokio::test]
async fn supervisor_dispatch_and_pool_claim_cannot_overwrite_each_other() {
    let (_guard, admin, db, store) = setup().await;
    enable_writes(&admin).await;
    members(&admin, &db).await;
    let dispatch = assign(&store, "a", "dispatch", "bob").await;
    let claim = take(&store, A, "a", "session-a", "claim", false).await;
    let commands = store.commands();
    let (dispatch, claim) = tokio::join!(
        commands.execute(TENANT, PROJECT, SUPERVISOR, dispatch),
        commands.execute(TENANT, PROJECT, A, claim)
    );
    assert_ne!(dispatch.is_ok(), claim.is_ok());
    let state = snapshot(&admin).await;
    if dispatch.is_ok() {
        assert_eq!(state["responsibilities"][0]["owner_person_id"], "bob");
        assert!(state["claims"].is_null());
    } else {
        assert_eq!(state["responsibilities"][0]["owner_person_id"], "alice");
        assert_eq!(state["claims"].as_array().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn reserved_dependencies_and_wrong_acceptance_leave_all_facts_unchanged() {
    let (_guard, admin, db, store) = setup().await;
    enable_writes(&admin).await;
    members(&admin, &db).await;
    store
        .commands()
        .execute(
            TENANT,
            PROJECT,
            SUPERVISOR,
            assign(&store, "c", "reserve-dependency", "alice").await,
        )
        .await
        .unwrap();
    let session = start(&store, A, "c", "downstream-session").await;
    let before = snapshot(&admin).await;
    let request = take(&store, A, "c", &session, "blocked-accept", true).await;
    assert!(matches!(
        store.commands().execute(TENANT, PROJECT, A, request).await,
        Err(PgError::MissingDependency)
    ));
    assert_eq!(snapshot(&admin).await, before);
    store
        .commands()
        .execute(
            TENANT,
            PROJECT,
            SUPERVISOR,
            assign(&store, "a", "reserve-ready", "alice").await,
        )
        .await
        .unwrap();
    let bob = start(&store, B, "a", "bob-session").await;
    let wrong_member = take(&store, B, "a", &bob, "wrong-member", true).await;
    let mut wrong_reference = take(&store, A, "a", "session-a", "wrong-reference", true).await;
    wrong_reference.args["assignment_request_key"] = json!("unrelated-transfer-reference");
    for (token, request) in [(B, wrong_member), (A, wrong_reference)] {
        let before = snapshot(&admin).await;
        assert!(matches!(
            store
                .commands()
                .execute(TENANT, PROJECT, token, request)
                .await,
            Err(PgError::Forbidden)
        ));
        assert_eq!(snapshot(&admin).await, before);
    }
    let steal = take(&store, B, "a", &bob, "steal-reservation", false).await;
    let before = snapshot(&admin).await;
    assert!(matches!(
        store.commands().execute(TENANT, PROJECT, B, steal).await,
        Err(PgError::ClaimHeld)
    ));
    assert_eq!(snapshot(&admin).await, before);
}

#[tokio::test]
async fn exact_replay_preserves_receipt_and_exposes_current_state_without_renewal() {
    let (_guard, admin, db, store) = setup().await;
    enable_writes(&admin).await;
    members(&admin, &db).await;
    let request = take(&store, A, "a", "session-a", "once", false).await;
    let original = store
        .commands()
        .execute(TENANT, PROJECT, A, request.clone())
        .await
        .unwrap();
    admin.batch_execute("UPDATE awr_team.claims SET expires_at=clock_timestamp()-interval '1 second';
        UPDATE awr_team.task_responsibilities SET owner_person_id='bob',version=version+1 WHERE work_id='a'").await.unwrap();
    let before = snapshot(&admin).await;
    let replay = store
        .commands()
        .execute(TENANT, PROJECT, A, request.clone())
        .await
        .unwrap();
    assert_eq!(replay["receipt"], original["receipt"]);
    assert_eq!(replay["current_responsibility"]["owner"], "bob");
    let replay_query = intake_prepare_query(&replay, "session-a");
    assert!(!replay.to_string().contains("command_base"));
    assert_eq!(replay["execution_authorized"], false);
    assert_eq!(snapshot(&admin).await, before);
    let fresh = store.query(TENANT, PROJECT, A, replay_query).await.unwrap();
    assert_no_prepare_base(&fresh["data"]["guidance"]);
    assert_eq!(snapshot(&admin).await, before);
    let mut changed = request;
    changed.args["ttl_seconds"] = json!(120);
    assert!(matches!(
        store.commands().execute(TENANT, PROJECT, A, changed).await,
        Err(PgError::IdempotencyConflict)
    ));
    assert_eq!(snapshot(&admin).await, before);
    admin.batch_execute("UPDATE awr_team.workstream_grants SET can_write=false WHERE actor_id='agent' AND client_id='cli-a'").await.unwrap();
    let mut q = query("command.inspect");
    q.work_id = Some("a".into());
    q.request_id = Some("once".into());
    assert!(store.query(TENANT, PROJECT, A, q).await.is_ok());
    let replay = take(&store, A, "a", "session-a", "denied-new-request", false).await;
    assert!(matches!(
        store.commands().execute(TENANT, PROJECT, A, replay).await,
        Err(PgError::Forbidden)
    ));
}

#[tokio::test]
async fn target_policy_and_untrusted_actor_fields_cannot_create_responsibility() {
    let (_guard, admin, db, store) = setup().await;
    enable_writes(&admin).await;
    members(&admin, &db).await;
    let request = assign(&store, "a", "target-policy", "bob").await;
    for (disable, restore) in [
        (
            "UPDATE awr_team.actors SET status='disabled' WHERE id='bob'",
            "UPDATE awr_team.actors SET status='active' WHERE id='bob'",
        ),
        (
            "UPDATE awr_team.persons SET status='disabled' WHERE id='bob'",
            "UPDATE awr_team.persons SET status='active' WHERE id='bob'",
        ),
        (
            "UPDATE awr_team.project_memberships SET role='reader' WHERE actor_id='bob'",
            "UPDATE awr_team.project_memberships SET role='developer' WHERE actor_id='bob'",
        ),
        (
            "UPDATE awr_team.workstream_grants SET can_write=false WHERE actor_id='worker-b'",
            "UPDATE awr_team.workstream_grants SET can_write=true WHERE actor_id='worker-b'",
        ),
    ] {
        admin.batch_execute(disable).await.unwrap();
        let before = snapshot(&admin).await;
        assert!(matches!(
            store
                .commands()
                .execute(TENANT, PROJECT, SUPERVISOR, request.clone())
                .await,
            Err(PgError::Forbidden)
        ));
        assert_eq!(snapshot(&admin).await, before);
        admin.batch_execute(restore).await.unwrap();
    }
    let missing = assign(&store, "a", "missing-target", "not-a-project-member").await;
    let before = snapshot(&admin).await;
    assert!(matches!(
        store
            .commands()
            .execute(TENANT, PROJECT, SUPERVISOR, missing)
            .await,
        Err(PgError::Forbidden)
    ));
    assert_eq!(snapshot(&admin).await, before);
    let mut forged = take(&store, A, "a", "session-a", "forged-claimant", false).await;
    forged.args["claimant"] = json!("bob");
    assert!(
        store
            .commands()
            .execute(TENANT, PROJECT, A, forged)
            .await
            .is_err()
    );
    assert_eq!(snapshot(&admin).await, before);
    let mut session_pair = request;
    session_pair.args["session_id"] = json!("session-a");
    assert!(
        store
            .commands()
            .execute(TENANT, PROJECT, SUPERVISOR, session_pair)
            .await
            .is_err()
    );
    assert_eq!(snapshot(&admin).await, before);
}

fn lease_change(p: &Value, lease: &Value, request: &str, op: &str) -> WorkstreamCommand {
    let mut args = json!({"session_id":lease["session_id"],"expected_session_version":"1",
        "claim_id":lease["claim_id"],"expected_fence":lease["fence"],"expected_lease_version":lease["lease_version"]});
    if op == "claim.renew" {
        args["ttl_seconds"] = json!(60);
    }
    command(p, request, op, args)
}

#[tokio::test]
async fn lease_expiry_and_release_retain_owner_and_require_handoff_for_other_executors() {
    let (_guard, admin, db, store) = setup().await;
    enable_writes(&admin).await;
    members(&admin, &db).await;
    let lease = store
        .commands()
        .execute(
            TENANT,
            PROJECT,
            A,
            take(&store, A, "a", "session-a", "take", false).await,
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone();
    let bob = start(&store, B, "a", "bob").await;
    let alt = start(&store, OTHER_AGENT, "a", "alt").await;
    let client = start(&store, OTHER_CLIENT, "a", "other-client").await;
    admin
        .batch_execute(
            "UPDATE awr_team.claims SET expires_at=clock_timestamp()-interval '1 second'",
        )
        .await
        .unwrap();
    for (token, session) in [(B, bob), (OTHER_AGENT, alt), (OTHER_CLIENT, client)] {
        let p = prepare(&store, token, "a").await;
        let request = command(
            &p,
            "legacy-steal",
            "claim.acquire",
            json!({"session_id":session,"expected_session_version":"1",
            "expected_work_version":p["data"]["runtime"]["work_version"],"ttl_seconds":60}),
        );
        let before = snapshot(&admin).await;
        assert!(matches!(
            store
                .commands()
                .execute(TENANT, PROJECT, token, request)
                .await,
            Err(PgError::ClaimHeld)
        ));
        assert_eq!(snapshot(&admin).await, before);
    }
    let released = store
        .commands()
        .execute(
            TENANT,
            PROJECT,
            A,
            lease_change(
                &prepare(&store, A, "a").await,
                &lease,
                "release",
                "claim.release",
            ),
        )
        .await
        .unwrap();
    assert_eq!(released["current_responsibility"]["owner"], "alice");
    let before = snapshot(&admin).await;
    for (token, action) in [
        (A, "resume"),
        (OTHER_CLIENT, "handoff_required"),
        (B, "observe"),
    ] {
        let next = store
            .query(TENANT, PROJECT, token, query("work.next"))
            .await
            .unwrap();
        assert_eq!(next["data"]["items"][0]["suggested_action"], action);
        assert_eq!(next["data"]["page_recommendation"].is_null(), token != A);
    }
    assert_eq!(snapshot(&admin).await, before);
    assert_eq!(
        released["current_responsibility"]["current_executor"]["agent_id"],
        "agent"
    );
    let p = prepare(&store, A, "a").await;
    let renewed = store.commands().execute(TENANT,PROJECT,A,command(&p,"continue-own","claim.acquire",json!({
        "session_id":"session-a","expected_session_version":"1","expected_work_version":p["data"]["runtime"]["work_version"],"ttl_seconds":60})))
        .await.unwrap();
    assert_eq!(renewed["receipt"]["data"]["fence"], "2");
    assert_eq!(renewed["current_responsibility"]["owner"], "alice");
}

#[tokio::test]
async fn recommendations_prioritize_retained_work_and_assignments_without_changing_page_order() {
    let (_guard, admin, db, store) = setup_with_assigned_tasks().await;
    enable_writes(&admin).await;
    members(&admin, &db).await;
    for (work, request) in [
        ("aa-assigned", "dispatch-first"),
        ("ab-assigned", "dispatch-second"),
    ] {
        store
            .commands()
            .execute(
                TENANT,
                PROJECT,
                SUPERVISOR,
                assign(&store, work, request, "alice").await,
            )
            .await
            .unwrap();
    }
    let first = store
        .query(TENANT, PROJECT, A, query("work.next"))
        .await
        .unwrap();
    assert_eq!(first["data"]["items"][0]["work_id"], "a");
    assert_eq!(first["data"]["items"][0]["suggested_action"], "try_claim");
    assert_eq!(
        first["data"]["page_recommendation"]["work_id"],
        "aa-assigned"
    );
    let session = start(&store, A, "ab-assigned", "begin-assignment").await;
    let accept = take(&store, A, "ab-assigned", &session, "accept-second", true).await;
    store
        .commands()
        .execute(TENANT, PROJECT, A, accept)
        .await
        .unwrap();
    let before = snapshot(&admin).await;
    let current = store
        .query(TENANT, PROJECT, A, query("work.next"))
        .await
        .unwrap();
    let recommended = &current["data"]["page_recommendation"];
    assert_eq!(recommended["work_id"], "ab-assigned");
    assert_eq!(recommended["suggested_action"], "resume");
    assert_eq!(snapshot(&admin).await, before);

    admin
        .batch_execute(
            "UPDATE awr_team.claims SET coordinator_epoch='previous' WHERE work_id='ab-assigned'",
        )
        .await
        .unwrap();
    let stale = store
        .query(TENANT, PROJECT, A, query("work.next"))
        .await
        .unwrap();
    assert_eq!(
        stale["data"]["items"][2]["suggested_action"],
        "recovery_required"
    );
    assert_eq!(
        stale["data"]["page_recommendation"]["work_id"],
        "aa-assigned"
    );
}

#[tokio::test]
async fn navigation_is_current_read_only_and_never_offers_another_members_task() {
    let (_guard, admin, db, store) = setup().await;
    enable_writes(&admin).await;
    members(&admin, &db).await;
    store
        .commands()
        .execute(
            TENANT,
            PROJECT,
            SUPERVISOR,
            assign(&store, "a", "dispatch", "alice").await,
        )
        .await
        .unwrap();
    let before = snapshot(&admin).await;
    for (token, relation) in [(A, "assigned_to_me"), (B, "assigned_to_other")] {
        let next = store
            .query(TENANT, PROJECT, token, query("work.next"))
            .await
            .unwrap();
        let task = next["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["work_id"] == "a")
            .unwrap();
        assert_eq!(task["responsibility"]["relation"], relation);
        if token == B {
            assert_eq!(task["navigation"], "held");
            assert_eq!(task["suggested_action"], "observe");
            assert!(next["data"]["page_recommendation"].is_null());
        } else {
            assert_eq!(task["suggested_action"], "accept_assignment");
            assert_eq!(next["data"]["page_recommendation"]["work_id"], "a");
        }
        let p = prepare(&store, token, "a").await;
        assert_eq!(p["data"]["responsibility"]["version"], "1");
        assert_eq!(p["data"]["responsibility"]["relation"], relation);
        let mut observe = query("work.observe");
        observe.work_id = Some("a".into());
        let hint =
            store.query(TENANT, PROJECT, token, observe).await.unwrap()["data"]["guidance"].clone();
        assert!(hint.to_string().len() < 900);
        for key in ["when", "because", "action", "recheck_on"] {
            assert!(!hint[key].is_null());
        }
        if token == B {
            assert_eq!(hint["action"]["op"], "work.next");
        }
    }
    assert_eq!(snapshot(&admin).await, before);
}

#[tokio::test]
async fn late_failure_rolls_back_responsibility_lease_events_and_receipts_then_exact_retry_succeeds()
 {
    let (_guard, admin, db, store) = setup().await;
    enable_writes(&admin).await;
    members(&admin, &db).await;
    let request = take(&store, A, "a", "session-a", "late-failure", false).await;
    admin.batch_execute("CREATE FUNCTION awr_team.reject_intake_operation() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN RAISE EXCEPTION 'synthetic late intake failure'; END; $$;
        CREATE TRIGGER reject_intake_operation BEFORE INSERT ON awr_team.operations
        FOR EACH ROW EXECUTE FUNCTION awr_team.reject_intake_operation()").await.unwrap();
    let before = snapshot(&admin).await;
    assert!(
        store
            .commands()
            .execute(TENANT, PROJECT, A, request.clone())
            .await
            .is_err()
    );
    assert_eq!(snapshot(&admin).await, before);
    admin
        .batch_execute(
            "DROP TRIGGER reject_intake_operation ON awr_team.operations;
        DROP FUNCTION awr_team.reject_intake_operation()",
        )
        .await
        .unwrap();
    let result = store
        .commands()
        .execute(TENANT, PROJECT, A, request)
        .await
        .unwrap();
    assert_eq!(result["current_responsibility"]["owner"], "alice");
    assert_eq!(result["receipt"]["data"]["fence"], "1");
}

#[tokio::test]
async fn selected_delegation_binding_controls_intake_and_read_guidance_with_multiple_bindings() {
    let (_guard, admin, db, store) = setup().await;
    enable_writes(&admin).await;
    members(&admin, &db).await;
    admin.batch_execute("INSERT INTO awr_team.person_agent_bindings(tenant_id,project_id,id,person_id,agent_id,status)
        VALUES('reader-tenant','reader-project','bind-read-bob','bob','agent','active')").await.unwrap();
    let mut grant: AgentAuthorization = serde_json::from_value(
        admin
            .query_one(
                "SELECT body_json FROM awr_team.agent_authorizations WHERE id='auth-a'",
                &[],
            )
            .await
            .unwrap()
            .get(0),
    )
    .unwrap();
    grant.id = "earlier-read-only".into();
    grant.authorizer_person_id = PersonId::new("bob").unwrap();
    grant.responsible_person_id = PersonId::new("bob").unwrap();
    grant.binding_id = Some("bind-read-bob".into());
    grant.actions = BTreeSet::from([AuthorizedAction::Inspect]);
    grant.created_at_ms = 500;
    let auths = AuthorizationStore::from_config(common::with_app_role(&common::test_config(), &db));
    auths
        .issue(
            TENANT,
            PROJECT,
            &IssueAuthorizationRequest {
                request_key: "read-only-bob".into(),
                authorization: grant.clone(),
            },
        )
        .await
        .unwrap();
    let p = prepare(&store, A, "a").await;
    assert_eq!(p["data"]["responsibility"]["member_person_id"], "alice");
    assert_eq!(
        p["data"]["responsibility"]["coordination_delegation_id"],
        "auth-a"
    );
    let result = store
        .commands()
        .execute(
            TENANT,
            PROJECT,
            A,
            take(&store, A, "a", "session-a", "claim-selected", false).await,
        )
        .await
        .unwrap();
    assert_eq!(result["current_responsibility"]["owner"], "alice");
    assert_eq!(
        result["current_responsibility"]["current_executor"]["binding_id"],
        "bind-a"
    );
    let before = snapshot(&admin).await;
    assert_eq!(
        prepare(&store, A, "a").await["data"]["responsibility"]["relation"],
        "owned_by_me"
    );
    let next = store
        .query(TENANT, PROJECT, A, query("work.next"))
        .await
        .unwrap();
    let item = next["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["work_id"] == "a")
        .unwrap();
    assert_eq!(item["responsibility"]["member_person_id"], "alice");
    assert_eq!(item["suggested_action"], "resume");
    assert_eq!(snapshot(&admin).await, before);

    // The action selector would now start a session for a different person.
    // Keeping the same client must not turn that into advice to resume.
    grant.id = "earlier-start".into();
    grant.actions = BTreeSet::from([AuthorizedAction::StartWork]);
    grant.created_at_ms = 600;
    auths
        .issue(
            TENANT,
            PROJECT,
            &IssueAuthorizationRequest {
                request_key: "start-bob".into(),
                authorization: grant,
            },
        )
        .await
        .unwrap();
    let changed = store
        .query(TENANT, PROJECT, A, query("work.next"))
        .await
        .unwrap();
    let task = &changed["data"]["items"][0];
    assert_eq!(task["responsibility"]["member_person_id"], "alice");
    assert_eq!(task["suggested_action"], "observe");
    assert!(changed["data"]["page_recommendation"].is_null());
}

#[tokio::test]
async fn source_wait_recovery_and_live_authority_gates_leave_intake_atomic() {
    let (_guard, admin, db, store) = setup().await;
    enable_writes(&admin).await;
    members(&admin, &db).await;
    let request = take(&store, A, "a", "session-a", "guarded-take", false).await;
    for (disable, restore) in [
        (
            "UPDATE awr_team.work_contracts SET definition_state='archived' WHERE work_id='a'",
            "UPDATE awr_team.work_contracts SET definition_state='enabled' WHERE work_id='a'",
        ),
        (
            "UPDATE awr_team.person_agent_bindings SET status='disabled' WHERE id='bind-a'",
            "UPDATE awr_team.person_agent_bindings SET status='active' WHERE id='bind-a'",
        ),
        (
            "UPDATE awr_team.credentials SET revoked_at=clock_timestamp() WHERE id='reader-a'",
            "UPDATE awr_team.credentials SET revoked_at=NULL WHERE id='reader-a'",
        ),
        (
            "UPDATE awr_team.project_memberships SET business_roles='[\"observer\"]'::jsonb WHERE actor_id='agent'",
            "UPDATE awr_team.project_memberships SET business_roles='[\"developer\"]'::jsonb WHERE actor_id='agent'",
        ),
    ] {
        admin.batch_execute(disable).await.unwrap();
        let before = snapshot(&admin).await;
        assert!(
            store
                .commands()
                .execute(TENANT, PROJECT, A, request.clone())
                .await
                .is_err()
        );
        assert_eq!(snapshot(&admin).await, before);
        admin.batch_execute(restore).await.unwrap();
    }
    admin.execute("INSERT INTO awr_team.work_runtime(tenant_id,project_id,scope_id,work_id,state,work_version,last_fence,recovery_blocked)
        VALUES($1,$2,'main','a','unclaimed',0,0,true)",&[&TENANT,&PROJECT]).await.unwrap();
    let before = snapshot(&admin).await;
    assert!(matches!(
        store
            .commands()
            .execute(TENANT, PROJECT, A, request.clone())
            .await,
        Err(PgError::RecoveryBlocked)
    ));
    assert_eq!(snapshot(&admin).await, before);
    admin
        .batch_execute("UPDATE awr_team.work_runtime SET recovery_blocked=false")
        .await
        .unwrap();
    admin.batch_execute("INSERT INTO awr_team.wait_items(tenant_id,project_id,id,session_id,work_id,question,state)
        VALUES('reader-tenant','reader-project','wait','session-a','a','Confirm the acceptance criteria','open')").await.unwrap();
    let before = snapshot(&admin).await;
    assert!(matches!(
        store
            .commands()
            .execute(TENANT, PROJECT, A, request.clone())
            .await,
        Err(PgError::WaitOpen)
    ));
    assert_eq!(snapshot(&admin).await, before);
    admin
        .batch_execute("UPDATE awr_team.wait_items SET state='replied',reply='Criteria confirmed'")
        .await
        .unwrap();
    store
        .commands()
        .execute(TENANT, PROJECT, A, request)
        .await
        .unwrap();
}

#[tokio::test]
async fn legacy_acquisition_and_persistence_kernel_share_the_task_lock() {
    let (_guard, admin, db, store) = setup().await;
    enable_writes(&admin).await;
    members(&admin, &db).await;
    let p = prepare(&store, A, "a").await;
    let request = command(
        &p,
        "legacy-take",
        "claim.acquire",
        json!({"session_id":"session-a",
        "expected_session_version":"1","expected_work_version":"0","ttl_seconds":60}),
    );
    let kernel = awr_team_pg::ResponsibilityStore::from_config(common::with_app_role(
        &common::test_config(),
        &db,
    ));
    let owner = ClaimAvailableRequest {
        request_key: "kernel-owner".into(),
        expected_version: 0,
        claimant: PersonId::new("bob").unwrap(),
    };
    let commands = store.commands();
    let (legacy, kernel) = tokio::join!(
        commands.execute(TENANT, PROJECT, A, request),
        kernel.claim_available(TENANT, PROJECT, "a", &owner)
    );
    assert_ne!(legacy.is_ok(), kernel.is_ok());
    let state = snapshot(&admin).await;
    if legacy.is_ok() {
        assert_eq!(state["responsibilities"][0]["owner_person_id"], "alice");
        assert_eq!(state["claims"].as_array().unwrap().len(), 1);
    } else {
        assert_eq!(state["responsibilities"][0]["owner_person_id"], "bob");
        assert!(state["claims"].is_null());
    }
}

#[tokio::test]
async fn controlled_accepted_handoff_allows_a_successor_agent_to_continue_ownership() {
    check_successor(OTHER_AGENT, "worker-alt", "bind-alt", false).await;
}

#[tokio::test]
async fn execution_handoff_to_another_client_fences_the_previous_client_of_the_same_agent() {
    for release in [false, true] {
        check_successor(OTHER_CLIENT, "agent", "bind-a", release).await;
    }
}

async fn check_successor(receiver: &str, agent: &str, binding: &str, release: bool) {
    let (_guard, admin, db, store) = setup().await;
    enable_writes(&admin).await;
    members(&admin, &db).await;
    let first = store
        .commands()
        .execute(
            TENANT,
            PROJECT,
            A,
            take(&store, A, "a", "session-a", "take", false).await,
        )
        .await
        .unwrap();
    let alt = start(&store, receiver, "a", "alternate-session").await;
    admin
        .batch_execute(
            "UPDATE awr_team.claims SET expires_at=clock_timestamp()-interval '1 second'",
        )
        .await
        .unwrap();
    if release {
        let p = prepare(&store, A, "a").await;
        store
            .commands()
            .execute(
                TENANT,
                PROJECT,
                A,
                lease_change(
                    &p,
                    &first["receipt"]["data"],
                    "release-before-transfer",
                    "claim.release",
                ),
            )
            .await
            .unwrap();
    }
    let mut q = query("work.prepare");
    q.work_id = Some("a".into());
    q.session_id = Some("session-a".into());
    q.max_context_bytes = Some(262144);
    let p = store.query(TENANT, PROJECT, A, q).await.unwrap();
    let checkpoint = store.commands().execute(TENANT,PROJECT,A,command(&p,"checkpoint","session.checkpoint",json!({
        "session_id":"session-a","expected_session_version":"1","context_hash":p["data"]["context_hash"],
        "next_action":"Hand over implementation to the alternate Agent","open_loops":[]}))).await.unwrap();
    let successor =
        json!({"kind":"agent_run","person_id":"alice","agent_id":agent,"binding_id":binding});
    let proposed = store.commands().execute(TENANT,PROJECT,A,command(&prepare(&store,A,"a").await,"propose","handoff.propose",json!({
        "session_id":"session-a","expected_session_version":checkpoint["receipt"]["data"]["session_version"],
        "handoff_id":"agent-transfer","kind":"execution","to_person_id":"alice",
        "proposed_successor":successor}))).await.unwrap();
    let inspected = store.commands().execute(TENANT,PROJECT,receiver,command(&prepare(&store,receiver,"a").await,"inspect","handoff.inspect",json!({
        "session_id":alt,"expected_session_version":"1","handoff_id":"agent-transfer","expected_handoff_version":proposed["receipt"]["data"]["version"],
        "inspector_person_id":"alice"}))).await.unwrap();
    assert_eq!(
        inspected["receipt"]["data"]["prepared_context"]["data"]["context_complete"],
        true
    );
    let p = prepare(&store, receiver, "a").await;
    let accepted = store.commands().execute(TENANT,PROJECT,receiver,command(&p,"accept-handoff","handoff.accept",json!({
        "session_id":alt,"expected_session_version":"1","handoff_id":"agent-transfer","expected_handoff_version":inspected["receipt"]["data"]["version"],
        "acceptor_person_id":"alice","successor_execution":successor,
        "inspection_request_id":inspected["receipt"]["data"]["inspection_request_id"],
        "expected_current_fence":p["data"]["runtime"]["last_fence"]}))).await.unwrap();
    assert_eq!(accepted["receipt"]["data"]["status"], "accepted");
    // Even a client acting for the same person and Agent must respect
    // the newer acceptance instead of reusing its earlier claim.
    let old = prepare(&store, A, "a").await;
    let before = snapshot(&admin).await;
    let denied = store
        .commands()
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &old,
                "former-claim",
                "claim.acquire",
                json!({"session_id":"session-a",
        "expected_session_version":checkpoint["receipt"]["data"]["session_version"],
        "expected_work_version":old["data"]["runtime"]["work_version"], "ttl_seconds":60}),
            ),
        )
        .await;
    assert!(matches!(denied, Err(PgError::ClaimHeld)), "{denied:?}");
    assert_eq!(snapshot(&admin).await, before);
    assert_eq!(
        old["data"]["responsibility"]["current_executor_matches_client"],
        false
    );
    let p = prepare(&store, receiver, "a").await;
    let claimed = store.commands().execute(TENANT,PROJECT,receiver,command(&p,"successor-claim","claim.acquire",json!({
        "session_id":alt,"expected_session_version":"1","expected_work_version":p["data"]["runtime"]["work_version"],"ttl_seconds":60}))).await.unwrap();
    assert_eq!(claimed["current_responsibility"]["owner"], "alice");
    assert_eq!(
        claimed["current_responsibility"]["current_executor"]["agent_id"],
        agent
    );
    assert_eq!(claimed["execution_authorized"], false);
}
