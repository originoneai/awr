#![cfg(feature = "pg-tests")]
mod common;
use awr_team_pg::{EXPECTED_SCHEMA_VERSION, check_schema, migrate};
use serde_json::{Value, json};

async fn credentials_shape(admin: &tokio_postgres::Client) -> (Vec<String>, Vec<String>) {
    let columns = admin
        .query(
            "SELECT column_name FROM information_schema.columns
             WHERE table_schema='awr_team' AND table_name='credentials' ORDER BY ordinal_position",
            &[],
        )
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.get::<_, String>(0))
        .collect::<Vec<_>>();
    let constraints = admin
        .query(
            "SELECT conname FROM pg_constraint WHERE conrelid='awr_team.credentials'::regclass
             ORDER BY conname",
            &[],
        )
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.get::<_, String>(0))
        .collect::<Vec<_>>();
    (columns, constraints)
}

// AWR-PPD-062 (schema 68): the upgrade adds exactly one nullable column to
// `credentials` and nothing else. Existing credentials read NULL from it. Numbers skip
// 67 on this branch: that version belongs to a change that has not landed, and the
// migration list applies by version.
#[tokio::test]
async fn schema76_lesson_engagements_and_staleness_are_atomic_granted_and_rls_isolated() {
    let (_guard, admin, db) = common::historical_team_schema(68).await;
    for sql in [
        include_str!("../migrations/20261123000070_review_requested_reviewer.sql"),
        include_str!("../migrations/20261206000071_durable_outbox_web_sessions.sql"),
        include_str!("../migrations/20261218000072_operation_receipt_retention.sql"),
        include_str!("../migrations/20261218000073_freezes_batches_and_history.sql"),
        include_str!("../migrations/20261218000074_evidence_revocation_and_escalations.sql"),
        include_str!("../migrations/20261218000075_delivery_releases_and_webhooks.sql"),
    ] {
        admin.batch_execute(sql).await.unwrap();
    }
    assert_eq!(
        admin
            .query_one("SELECT version FROM awr_team.schema_state", &[])
            .await
            .unwrap()
            .get::<_, i32>(0),
        75
    );

    // Seed pre-existing v75 lessons and projects to verify additive migration preserves them.
    admin
        .batch_execute(
            "INSERT INTO awr_team.tenants(id,name,status) VALUES('t76','T76','active'),('t76-other','T76 Other','active');
             INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status) VALUES
               ('t76','actor-a','agent','Actor A','active'),
               ('t76-other','actor-x','agent','Actor X','active');
             INSERT INTO awr_team.projects(tenant_id,id,key,mode,coordinator_epoch,status) VALUES
               ('t76','p76-src','p76-src','team','ep1','active'),
               ('t76','p76-dst','p76-dst','team','ep1','active'),
               ('t76','p76-third','p76-third','team','ep1','active'),
               ('t76-other','p76-src','p76-src','team','ep1','active');
             INSERT INTO awr_team.work_scopes(tenant_id,project_id,id,name,status) VALUES
               ('t76','p76-src','main','Main','active'),
               ('t76','p76-dst','main','Main','active');
             INSERT INTO awr_team.work_items(tenant_id,project_id,id,external_key) VALUES
               ('t76','p76-src','w1','W1'),
               ('t76','p76-dst','w1','W1');
             INSERT INTO awr_team.persons(tenant_id,project_id,id,display_name,status) VALUES
               ('t76','p76-src','person-a','Person A','active'),
               ('t76','p76-dst','person-b','Person B','active');
             INSERT INTO awr_team.sessions(tenant_id,project_id,id,scope_id,work_id,actor_id,client_id,conversation_id,state) VALUES
               ('t76','p76-src','sess-a','main','w1','actor-a','cli-a','conv-a','active'),
               ('t76','p76-dst','sess-b','main','w1','actor-a','cli-a','conv-b','active');
             INSERT INTO awr_team.lessons(tenant_id,project_id,id,work_id,session_id,author_person_id,recorded_by_actor_id,recorded_by_client_id,content_json,stage,status,version) VALUES
               ('t76','p76-src','les-legacy','w1','sess-a','person-a','actor-a','cli-a','{\"title\":\"Legacy\"}','project','active',2),
               ('t76','p76-dst','les-dst','w1','sess-b','person-b','actor-a','cli-a','{\"title\":\"Dst\"}','project','active',1);",
        )
        .await
        .unwrap();

    // Fault injection before schema_state update must roll back all v76 DDL atomically.
    let ddl = include_str!("../migrations/20261218000076_lesson_engagements_and_staleness.sql");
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
    let rolled_back = admin
        .query_one(
            "SELECT (SELECT version FROM awr_team.schema_state),
                to_regclass('awr_team.lesson_engagements')::text,
                to_regclass('awr_team.lesson_cross_project_exports')::text,
                EXISTS(SELECT 1 FROM information_schema.columns
                    WHERE table_schema='awr_team' AND table_name='lessons'
                      AND column_name='recheck_required')",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(rolled_back.get::<_, i32>(0), 75);
    assert_eq!(rolled_back.get::<_, Option<String>>(1), None);
    assert_eq!(rolled_back.get::<_, Option<String>>(2), None);
    assert!(!rolled_back.get::<_, bool>(3));

    // Idempotent upgrade through v76.
    migrate(&admin).await.unwrap();
    migrate(&admin).await.unwrap();
    check_schema(&admin).await.unwrap();
    assert!(EXPECTED_SCHEMA_VERSION >= 76);
    assert_eq!(
        admin
            .query_one("SELECT version FROM awr_team.schema_state", &[])
            .await
            .unwrap()
            .get::<_, i32>(0),
        EXPECTED_SCHEMA_VERSION
    );

    // Pre-existing lessons row is preserved with safe defaults and nullable metadata.
    let legacy = admin
        .query_one(
            "SELECT confirmed_at IS NULL, recheck_required, recheck_reason, paused_at IS NULL,
                    revocation_reason, promoted_rule_ref
             FROM awr_team.lessons
             WHERE tenant_id='t76' AND project_id='p76-src' AND id='les-legacy'",
            &[],
        )
        .await
        .unwrap();
    assert!(legacy.get::<_, bool>(0));
    assert!(!legacy.get::<_, bool>(1));
    assert_eq!(legacy.get::<_, Option<String>>(2), None);
    assert!(legacy.get::<_, bool>(3));
    assert_eq!(legacy.get::<_, Option<String>>(4), None);
    assert_eq!(legacy.get::<_, Option<String>>(5), None);

    // Both new tables enforce RLS + FORCE ROW LEVEL SECURITY.
    for table in ["lesson_engagements", "lesson_cross_project_exports"] {
        let rls = admin
            .query_one(
                "SELECT relrowsecurity, relforcerowsecurity FROM pg_class c
                 JOIN pg_namespace n ON n.oid = c.relnamespace
                 WHERE n.nspname = 'awr_team' AND c.relname = $1",
                &[&table],
            )
            .await
            .unwrap();
        assert!(
            rls.get::<_, bool>(0) && rls.get::<_, bool>(1),
            "expected RLS + FORCE RLS on awr_team.{table}"
        );
    }

    // App role grants + default-deny and cross-project RLS isolation.
    awr_team_pg::Bootstrap::grant_app(&admin, "awr_app")
        .await
        .unwrap();
    let app = common::app_client(&db).await;
    for table in [
        "awr_team.lesson_engagements",
        "awr_team.lesson_cross_project_exports",
    ] {
        for priv_name in ["SELECT", "INSERT", "UPDATE"] {
            let allowed: bool = app
                .query_one(
                    "SELECT has_table_privilege(current_user, $1, $2)",
                    &[&table, &priv_name],
                )
                .await
                .unwrap()
                .get(0);
            assert!(allowed, "awr_app missing {priv_name} on {table}");
        }
    }

    admin
        .batch_execute(
            "INSERT INTO awr_team.lesson_engagements(tenant_id,project_id,work_id,lesson_id,lesson_version,disposition,outcome_status)
             VALUES
               ('t76','p76-src','w1','les-legacy',2,'adopted','pending'),
               ('t76','p76-dst','w1','les-dst',1,'delivered','pending');
             INSERT INTO awr_team.lesson_cross_project_exports(export_id,tenant_id,source_project_id,target_project_id,grant_id,source_lesson_version,redacted_content_json,expires_at)
             VALUES
               ('exp-1','t76','p76-src','p76-dst','grant-1',2,'{\"title\":\"Redacted\"}',clock_timestamp() + interval '1 hour');",
        )
        .await
        .unwrap();

    // Default-deny when no scope GUC is set.
    for table in ["lesson_engagements", "lesson_cross_project_exports"] {
        assert_eq!(
            app.query_one(&format!("SELECT count(*) FROM awr_team.{table}"), &[])
                .await
                .unwrap()
                .get::<_, i64>(0),
            0,
            "expected default-deny RLS on awr_team.{table}"
        );
    }

    // Scoped to third project sees neither engagement nor export.
    app.batch_execute(
        "SELECT set_config('awr.tenant_id','t76',false),
                set_config('awr.project_id','p76-third',false)",
    )
    .await
    .unwrap();
    assert_eq!(
        app.query_one("SELECT count(*) FROM awr_team.lesson_engagements", &[])
            .await
            .unwrap()
            .get::<_, i64>(0),
        0
    );
    assert_eq!(
        app.query_one(
            "SELECT count(*) FROM awr_team.lesson_cross_project_exports",
            &[]
        )
        .await
        .unwrap()
        .get::<_, i64>(0),
        0
    );

    // Target project sees its own engagement and the cross-project export, but cannot modify the export.
    app.batch_execute(
        "SELECT set_config('awr.tenant_id','t76',false),
                set_config('awr.project_id','p76-dst',false)",
    )
    .await
    .unwrap();
    let dst_engagements: Vec<String> = app
        .query("SELECT lesson_id FROM awr_team.lesson_engagements", &[])
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(dst_engagements, vec!["les-dst".to_string()]);
    assert_eq!(
        app.query_one(
            "SELECT count(*) FROM awr_team.lesson_cross_project_exports",
            &[]
        )
        .await
        .unwrap()
        .get::<_, i64>(0),
        1
    );
    assert!(
        app.execute(
            "UPDATE awr_team.lesson_cross_project_exports SET revoked_at=clock_timestamp() WHERE export_id='exp-1'",
            &[],
        )
        .await
        .is_err(),
        "target project must not mutate source project's cross-project export"
    );

    // Source project sees its own engagement and can update/revoke its own export.
    app.batch_execute(
        "SELECT set_config('awr.tenant_id','t76',false),
                set_config('awr.project_id','p76-src',false)",
    )
    .await
    .unwrap();
    let src_engagements: Vec<String> = app
        .query("SELECT lesson_id FROM awr_team.lesson_engagements", &[])
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(src_engagements, vec!["les-legacy".to_string()]);
    assert_eq!(
        app.execute(
            "UPDATE awr_team.lesson_cross_project_exports
             SET revoked_at=clock_timestamp(), revocation_reason='withdrawn'
             WHERE export_id='exp-1'",
            &[],
        )
        .await
        .unwrap(),
        1
    );
}

#[tokio::test]
async fn schema74_evidence_revocation_and_escalations_are_atomic_granted_and_rls_isolated() {
    let (_guard, admin, db) = common::historical_team_schema(68).await;
    for sql in [
        include_str!("../migrations/20261123000070_review_requested_reviewer.sql"),
        include_str!("../migrations/20261206000071_durable_outbox_web_sessions.sql"),
        include_str!("../migrations/20261218000072_operation_receipt_retention.sql"),
        include_str!("../migrations/20261218000073_freezes_batches_and_history.sql"),
    ] {
        admin.batch_execute(sql).await.unwrap();
    }
    assert_eq!(
        admin
            .query_one("SELECT version FROM awr_team.schema_state", &[])
            .await
            .unwrap()
            .get::<_, i32>(0),
        73
    );

    // Seed pre-existing v73 rows to confirm migration 74 preserves them cleanly.
    admin
        .batch_execute(
            "INSERT INTO awr_team.tenants(id,name,status) VALUES('t74a','T74A','active'),('t74b','T74B','active');
             INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status) VALUES
               ('t74a','actor-a','human','Actor A','active'),
               ('t74b','actor-b','human','Actor B','active');
             INSERT INTO awr_team.projects(tenant_id,id,key,mode,coordinator_epoch,status) VALUES
               ('t74a','p74a','p74a','team','ep1','active'),
               ('t74b','p74b','p74b','team','ep1','active');
             INSERT INTO awr_team.work_items(tenant_id,project_id,id,external_key) VALUES
               ('t74a','p74a','w1','W1'),
               ('t74b','p74b','w1','W1');
             INSERT INTO awr_team.evidence(tenant_id,project_id,id,work_id,contract_hash,evidence_kind,trust_basis,digest,payload_json,created_by)
               VALUES('t74a','p74a','ev-legacy','w1',repeat('a',64),'report','trusted_executor',repeat('b',64),'{\"passed\":true}','actor-a');
             INSERT INTO awr_team.review_rounds(tenant_id,project_id,id,work_id,round_index,bundle_hash,contract_hash,author_actor_id,state)
               VALUES('t74a','p74a','rr-legacy','w1',1,repeat('b',64),repeat('a',64),'actor-a','open');",
        )
        .await
        .unwrap();

    // Fault injection before schema_state update must roll back all v74 DDL atomically.
    let ddl = include_str!("../migrations/20261218000074_evidence_revocation_and_escalations.sql");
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
    let rolled_back = admin
        .query_one(
            "SELECT (SELECT version FROM awr_team.schema_state),
                to_regclass('awr_team.rework_escalations')::text,
                EXISTS(SELECT 1 FROM information_schema.columns
                    WHERE table_schema='awr_team' AND table_name='evidence'
                      AND column_name='status'),
                EXISTS(SELECT 1 FROM information_schema.columns
                    WHERE table_schema='awr_team' AND table_name='review_rounds'
                      AND column_name='changed_files_json')",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(rolled_back.get::<_, i32>(0), 73);
    assert_eq!(rolled_back.get::<_, Option<String>>(1), None);
    assert!(!rolled_back.get::<_, bool>(2));
    assert!(!rolled_back.get::<_, bool>(3));

    // Idempotent upgrade through v74.
    migrate(&admin).await.unwrap();
    migrate(&admin).await.unwrap();
    check_schema(&admin).await.unwrap();
    assert!(EXPECTED_SCHEMA_VERSION >= 74);
    assert_eq!(
        admin
            .query_one("SELECT version FROM awr_team.schema_state", &[])
            .await
            .unwrap()
            .get::<_, i32>(0),
        EXPECTED_SCHEMA_VERSION
    );

    // Pre-existing evidence row is preserved with active status and NULL revocation columns.
    let legacy_ev = admin
        .query_one(
            "SELECT status, revoked_at IS NULL, revoked_by_actor_id, revoked_reason, payload_json
             FROM awr_team.evidence WHERE tenant_id='t74a' AND project_id='p74a' AND id='ev-legacy'",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(legacy_ev.get::<_, String>(0), "active");
    assert!(legacy_ev.get::<_, bool>(1));
    assert_eq!(legacy_ev.get::<_, Option<String>>(2), None);
    assert_eq!(legacy_ev.get::<_, Option<String>>(3), None);
    assert_eq!(legacy_ev.get::<_, Value>(4), json!({"passed": true}));

    // Pre-existing review_rounds row keeps NULL changed_files_json.
    let legacy_round: Option<Value> = admin
        .query_one(
            "SELECT changed_files_json FROM awr_team.review_rounds
             WHERE tenant_id='t74a' AND project_id='p74a' AND id='rr-legacy'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(legacy_round, None);

    // rework_escalations enforces RLS + FORCE ROW LEVEL SECURITY.
    let rls = admin
        .query_one(
            "SELECT relrowsecurity, relforcerowsecurity FROM pg_class c
             JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE n.nspname = 'awr_team' AND c.relname = 'rework_escalations'",
            &[],
        )
        .await
        .unwrap();
    assert!(
        rls.get::<_, bool>(0) && rls.get::<_, bool>(1),
        "expected RLS + FORCE RLS on awr_team.rework_escalations"
    );

    // Grants + default-deny and cross-project RLS isolation on rework_escalations and revoke_evidence_row.
    awr_team_pg::Bootstrap::grant_app(&admin, "awr_app")
        .await
        .unwrap();
    let app = common::app_client(&db).await;
    for priv_name in ["SELECT", "INSERT", "UPDATE"] {
        let allowed: bool = app
            .query_one(
                "SELECT has_table_privilege(current_user, 'awr_team.rework_escalations', $1)",
                &[&priv_name],
            )
            .await
            .unwrap()
            .get(0);
        assert!(
            allowed,
            "awr_app missing {priv_name} on awr_team.rework_escalations"
        );
    }
    // Table-level UPDATE/DELETE on awr_team.evidence stays revoked for awr_app.
    for priv_name in ["UPDATE", "DELETE"] {
        let allowed: bool = app
            .query_one(
                "SELECT has_table_privilege(current_user, 'awr_team.evidence', $1)",
                &[&priv_name],
            )
            .await
            .unwrap()
            .get(0);
        assert!(
            !allowed,
            "awr_app must not hold direct {priv_name} on awr_team.evidence"
        );
    }

    admin
        .batch_execute(
            "INSERT INTO awr_team.rework_escalations(tenant_id,project_id,escalation_id,work_id,governance_binding,rejected_rounds,rework_limit,dispute_summary,status)
             VALUES
               ('t74a','p74a','esc-a','w1','bind-a',2,2,'Dispute A','open'),
               ('t74b','p74b','esc-b','w1','bind-b',2,2,'Dispute B','open');",
        )
        .await
        .unwrap();

    // Default-deny with no scope GUC set.
    assert_eq!(
        app.query_one("SELECT count(*) FROM awr_team.rework_escalations", &[])
            .await
            .unwrap()
            .get::<_, i64>(0),
        0
    );
    // Scoped to project B sees only project B's escalation and cannot revoke project A's evidence.
    app.batch_execute(
        "SELECT set_config('awr.tenant_id','t74b',false),
                set_config('awr.project_id','p74b',false)",
    )
    .await
    .unwrap();
    let visible: Vec<String> = app
        .query("SELECT escalation_id FROM awr_team.rework_escalations", &[])
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(visible, vec!["esc-b".to_string()]);
    assert!(
        app.query_opt(
            "SELECT * FROM awr_team.revoke_evidence_row('t74a','p74a','ev-legacy','actor-b','cross-tenant')",
            &[],
        )
        .await
        .is_err(),
        "revoke_evidence_row must refuse cross-project scope"
    );

    // Scoped to project A sees only project A's escalation and can revoke project A's evidence.
    app.batch_execute(
        "SELECT set_config('awr.tenant_id','t74a',false),
                set_config('awr.project_id','p74a',false)",
    )
    .await
    .unwrap();
    let visible_a: Vec<String> = app
        .query("SELECT escalation_id FROM awr_team.rework_escalations", &[])
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(visible_a, vec!["esc-a".to_string()]);
    let revoked = app
        .query_one(
            "SELECT out_status, out_already_revoked FROM awr_team.revoke_evidence_row('t74a','p74a','ev-legacy','actor-a','retracted')",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(revoked.get::<_, String>(0), "revoked");
    assert!(!revoked.get::<_, bool>(1));
    // Revoked status is monotonic and cannot be reverted even by admin.
    assert!(
        admin
            .execute(
                "UPDATE awr_team.evidence SET status='active', revoked_at=NULL, revoked_by_actor_id=NULL, revoked_reason=NULL
                 WHERE tenant_id='t74a' AND project_id='p74a' AND id='ev-legacy'",
                &[],
            )
            .await
            .is_err(),
        "revoked evidence must never revert to active"
    );
}

#[tokio::test]
async fn schema73_freezes_batches_and_history_are_atomic_granted_and_rls_isolated() {
    let (_guard, admin, db) = common::historical_team_schema(68).await;
    for sql in [
        include_str!("../migrations/20261123000070_review_requested_reviewer.sql"),
        include_str!("../migrations/20261206000071_durable_outbox_web_sessions.sql"),
        include_str!("../migrations/20261218000072_operation_receipt_retention.sql"),
    ] {
        admin.batch_execute(sql).await.unwrap();
    }
    assert_eq!(
        admin
            .query_one("SELECT version FROM awr_team.schema_state", &[])
            .await
            .unwrap()
            .get::<_, i32>(0),
        72
    );

    // Fault injection before schema_state update must roll back all v73 DDL atomically.
    let ddl = include_str!("../migrations/20261218000073_freezes_batches_and_history.sql");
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
    let rolled_back = admin
        .query_one(
            "SELECT (SELECT version FROM awr_team.schema_state),
                to_regclass('awr_team.write_freezes')::text,
                to_regclass('awr_team.batch_manifests')::text,
                to_regclass('awr_team.batch_shards')::text,
                to_regclass('awr_team.batch_aggregations')::text,
                EXISTS(SELECT 1 FROM information_schema.columns
                    WHERE table_schema='awr_team' AND table_name='work_contracts'
                      AND column_name='deprecation_decision_id')",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(rolled_back.get::<_, i32>(0), 72);
    assert_eq!(rolled_back.get::<_, Option<String>>(1), None);
    assert_eq!(rolled_back.get::<_, Option<String>>(2), None);
    assert_eq!(rolled_back.get::<_, Option<String>>(3), None);
    assert_eq!(rolled_back.get::<_, Option<String>>(4), None);
    assert!(!rolled_back.get::<_, bool>(5));

    // Idempotent upgrade through v73 to current schema version.
    migrate(&admin).await.unwrap();
    migrate(&admin).await.unwrap();
    check_schema(&admin).await.unwrap();
    assert!(EXPECTED_SCHEMA_VERSION >= 73);
    assert_eq!(
        admin
            .query_one("SELECT version FROM awr_team.schema_state", &[])
            .await
            .unwrap()
            .get::<_, i32>(0),
        EXPECTED_SCHEMA_VERSION
    );

    // All 4 new tables enforce RLS and FORCE ROW LEVEL SECURITY.
    for table in [
        "write_freezes",
        "batch_manifests",
        "batch_shards",
        "batch_aggregations",
    ] {
        let rls = admin
            .query_one(
                "SELECT relrowsecurity, relforcerowsecurity FROM pg_class c
                 JOIN pg_namespace n ON n.oid = c.relnamespace
                 WHERE n.nspname = 'awr_team' AND c.relname = $1",
                &[&table],
            )
            .await
            .unwrap();
        assert!(
            rls.get::<_, bool>(0) && rls.get::<_, bool>(1),
            "expected RLS + FORCE RLS on awr_team.{table}"
        );
    }

    // Additive columns on work_contracts are nullable.
    for col in ["deprecation_decision_id", "superseded_by_work_id"] {
        let info = admin
            .query_one(
                "SELECT is_nullable, data_type FROM information_schema.columns
                 WHERE table_schema='awr_team' AND table_name='work_contracts' AND column_name=$1",
                &[&col],
            )
            .await
            .unwrap();
        assert_eq!(info.get::<_, String>(0), "YES");
        assert_eq!(info.get::<_, String>(1), "text");
    }

    // Grants + default-deny RLS when no scope GUC is set.
    awr_team_pg::Bootstrap::grant_app(&admin, "awr_app")
        .await
        .unwrap();
    let app = common::app_client(&db).await;
    for (table, privs) in [
        (
            "awr_team.write_freezes",
            &["SELECT", "INSERT", "UPDATE"][..],
        ),
        (
            "awr_team.batch_manifests",
            &["SELECT", "INSERT", "UPDATE"][..],
        ),
        ("awr_team.batch_shards", &["SELECT", "INSERT", "UPDATE"][..]),
        ("awr_team.batch_aggregations", &["SELECT", "INSERT"][..]),
    ] {
        for priv_name in privs {
            let allowed: bool = app
                .query_one(
                    "SELECT has_table_privilege(current_user, $1, $2)",
                    &[&table, &priv_name],
                )
                .await
                .unwrap()
                .get(0);
            assert!(allowed, "awr_app missing {priv_name} on {table}");
        }
    }

    admin
        .batch_execute(
            "INSERT INTO awr_team.tenants(id,name,status) VALUES('t73','T73','active');
             INSERT INTO awr_team.projects(tenant_id,id,key,mode,coordinator_epoch,status)
               VALUES('t73','p73','p73','team','ep1','active');
             INSERT INTO awr_team.write_freezes(tenant_id,project_id,freeze_id,scope_kind,target_id,trigger_kind,reason,release_condition,frozen_by_actor_id)
               VALUES('t73','p73','frz-rls','project','p73','manual','Incident freeze','Verify state','actor-1');
             INSERT INTO awr_team.batch_manifests(tenant_id,project_id,batch_id,parent_work_id,input_keys_json,input_manifest_digest,shard_boundaries_json,concurrency_cap,created_by_actor_id)
               VALUES('t73','p73','bat-rls','w1','[\"k1\"]',repeat('a',64),'[{\"shard_id\":\"s1\",\"input_keys\":[\"k1\"]}]',1,'actor-1');
             INSERT INTO awr_team.batch_shards(tenant_id,project_id,batch_id,shard_id,shard_index,input_keys_json,shard_input_digest)
               VALUES('t73','p73','bat-rls','s1',0,'[\"k1\"]',repeat('a',64));
             INSERT INTO awr_team.batch_aggregations(tenant_id,project_id,aggregation_id,batch_id,manifest_digest_verified,observed_input_digest,omitted_keys_json,duplicate_keys_json,stale_generation_rejections_json,passed,receipt_digest,verified_by_actor_id)
               VALUES('t73','p73','agg-rls','bat-rls',true,repeat('a',64),'[]','[]','[]',true,repeat('b',64),'actor-1');",
        )
        .await
        .unwrap();
    for table in [
        "write_freezes",
        "batch_manifests",
        "batch_shards",
        "batch_aggregations",
    ] {
        assert_eq!(
            app.query_one(&format!("SELECT count(*) FROM awr_team.{table}"), &[])
                .await
                .unwrap()
                .get::<_, i64>(0),
            0,
            "expected default-deny RLS on awr_team.{table}"
        );
    }
}

#[tokio::test]
async fn schema71_durable_outbox_and_web_sessions_are_atomic_granted_and_rls_isolated() {
    let (_guard, admin, db) = common::historical_team_schema(68).await;
    // Apply schema 70 to reach the exact pre-v71 schema state.
    admin
        .batch_execute(include_str!(
            "../migrations/20261123000070_review_requested_reviewer.sql"
        ))
        .await
        .unwrap();
    assert_eq!(
        admin
            .query_one("SELECT version FROM awr_team.schema_state", &[])
            .await
            .unwrap()
            .get::<_, i32>(0),
        70
    );

    // Fault injection before schema_state update must roll back both new tables cleanly.
    let ddl = include_str!("../migrations/20261206000071_durable_outbox_web_sessions.sql");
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
    let rolled_back = admin
        .query_one(
            "SELECT (SELECT version FROM awr_team.schema_state),
                to_regclass('awr_team.webhook_outbox')::text,
                to_regclass('awr_team.web_sessions')::text",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(rolled_back.get::<_, i32>(0), 70);
    assert_eq!(rolled_back.get::<_, Option<String>>(1), None);
    assert_eq!(rolled_back.get::<_, Option<String>>(2), None);

    // Idempotent upgrade through v71 to current schema version.
    migrate(&admin).await.unwrap();
    migrate(&admin).await.unwrap();
    check_schema(&admin).await.unwrap();
    assert!(EXPECTED_SCHEMA_VERSION >= 71);
    assert_eq!(
        admin
            .query_one("SELECT version FROM awr_team.schema_state", &[])
            .await
            .unwrap()
            .get::<_, i32>(0),
        EXPECTED_SCHEMA_VERSION
    );

    // Both tables enforce RLS and FORCE ROW LEVEL SECURITY.
    for table in ["webhook_outbox", "web_sessions"] {
        let rls = admin
            .query_one(
                "SELECT relrowsecurity, relforcerowsecurity FROM pg_class c
                 JOIN pg_namespace n ON n.oid = c.relnamespace
                 WHERE n.nspname = 'awr_team' AND c.relname = $1",
                &[&table],
            )
            .await
            .unwrap();
        assert!(
            rls.get::<_, bool>(0) && rls.get::<_, bool>(1),
            "expected RLS + FORCE RLS on awr_team.{table}"
        );
    }

    // DB constraints reject plaintext awr1.* bearers and invalid fingerprints.
    for bad_sql in [
        "INSERT INTO awr_team.web_sessions(session_id,connection_id,tenant_id,actor_id,client_id,bearer_ciphertext,bearer_fingerprint,created_at_ms,expires_at_ms,last_seen_ms)
         VALUES('ws_bad1','browser_bad1','t1','a1','c1','awr1.reader-a.aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','hmac256:0000000000000000000000000000000000000000000000000000000000000000',1000,2000,1000)",
        "INSERT INTO awr_team.web_sessions(session_id,connection_id,tenant_id,actor_id,client_id,bearer_ciphertext,bearer_fingerprint,created_at_ms,expires_at_ms,last_seen_ms)
         VALUES('ws_bad2','browser_bad2','t1','a1','c1','v1:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA','not-a-fingerprint',1000,2000,1000)",
        "INSERT INTO awr_team.webhook_outbox(event_id,tenant_id,project_id,project_key,subscriber_id,event_kind,payload_json,status,attempts,next_attempt_at_ms,created_at_ms)
         VALUES('evt_bad','t1','p1','k1','sub1','review.opened','{}','invalid_status',0,1000,1000)",
    ] {
        assert!(
            admin.execute(bad_sql, &[]).await.is_err(),
            "schema v71 constraint unexpectedly accepted: {bad_sql}"
        );
    }

    // Bootstrap grants awr_app full CRUD on both v71 tables, subject to RLS.
    awr_team_pg::Bootstrap::grant_app(&admin, "awr_app")
        .await
        .unwrap();
    let app = common::app_client(&db).await;
    for table in ["awr_team.webhook_outbox", "awr_team.web_sessions"] {
        for priv_name in ["SELECT", "INSERT", "UPDATE", "DELETE"] {
            let allowed: bool = app
                .query_one(
                    "SELECT has_table_privilege(current_user, $1, $2)",
                    &[&table, &priv_name],
                )
                .await
                .unwrap()
                .get(0);
            assert!(allowed, "awr_app missing {priv_name} on {table}");
        }
    }

    // Default-deny RLS when no scope GUC is set.
    admin
        .execute(
            "INSERT INTO awr_team.webhook_outbox(event_id,tenant_id,project_id,project_key,subscriber_id,event_kind,payload_json,status,attempts,next_attempt_at_ms,created_at_ms)
             VALUES('evt_rls','tenant-a','proj-a','key-a','sub1','review.opened','{}','pending',0,1000,1000)",
            &[],
        )
        .await
        .unwrap();
    admin
        .execute(
            "INSERT INTO awr_team.web_sessions(session_id,connection_id,tenant_id,actor_id,client_id,bearer_ciphertext,bearer_fingerprint,created_at_ms,expires_at_ms,last_seen_ms)
             VALUES('ws_rls','browser_rls','tenant-a','alice','web','v1:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA','hmac256:0000000000000000000000000000000000000000000000000000000000000000',1000,2000,1000)",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(
        app.query_one("SELECT count(*) FROM awr_team.webhook_outbox", &[])
            .await
            .unwrap()
            .get::<_, i64>(0),
        0
    );
    assert_eq!(
        app.query_one("SELECT count(*) FROM awr_team.web_sessions", &[])
            .await
            .unwrap()
            .get::<_, i64>(0),
        0
    );
}

#[tokio::test]
async fn schema68_adds_only_a_nullable_client_name_and_keeps_old_credentials_null() {
    let (_guard, admin, db) = common::historical_team_schema(66).await;
    admin
        .batch_execute(
            "INSERT INTO awr_team.tenants(id,name,status)
               VALUES('name-tenant','Synthetic names','active'),('other-name-tenant','Other','active');
             INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status)
               VALUES('name-tenant','member','human','Synthetic Member','active');
             INSERT INTO awr_team.projects(tenant_id,id,key,mode,coordinator_epoch,status)
               VALUES('name-tenant','name-project','names','team','epoch','active');
             INSERT INTO awr_team.project_memberships(tenant_id,project_id,actor_id,role)
               VALUES('name-tenant','name-project','member','worker');
             INSERT INTO awr_team.credentials(tenant_id,id,actor_id,client_id,secret_hash)
               VALUES('name-tenant','old-credential','member','old-client','hash-a'),
                     ('name-tenant','scoped-credential','member','old-client','hash-b');
             UPDATE awr_team.credentials SET project_id='name-project'
               WHERE tenant_id='name-tenant' AND id='scoped-credential'",
        )
        .await
        .unwrap();
    let (columns_before, constraints_before) = credentials_shape(&admin).await;
    assert!(!columns_before.iter().any(|column| column == "client_name"));
    let old_row: Value = admin
        .query_one(
            "SELECT to_jsonb(c) FROM awr_team.credentials c
             WHERE tenant_id='name-tenant' AND id='old-credential'",
            &[],
        )
        .await
        .unwrap()
        .get(0);

    let ddl = include_str!("../migrations/20261122000068_credential_client_name.sql");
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
    let (columns_rolled_back, constraints_rolled_back) = credentials_shape(&admin).await;
    assert_eq!(columns_rolled_back, columns_before);
    assert_eq!(constraints_rolled_back, constraints_before);
    assert_eq!(
        admin
            .query_one("SELECT version FROM awr_team.schema_state", &[])
            .await
            .unwrap()
            .get::<_, i32>(0),
        66
    );

    migrate(&admin).await.unwrap();
    migrate(&admin).await.unwrap();
    check_schema(&admin).await.unwrap();
    assert!(EXPECTED_SCHEMA_VERSION >= 68);
    let mut expected_columns = columns_before.clone();
    expected_columns.push("client_name".to_owned());
    let (columns_after, constraints_after) = credentials_shape(&admin).await;
    assert_eq!(columns_after, expected_columns);
    let added: Vec<_> = constraints_after
        .iter()
        .filter(|name| !constraints_before.contains(name))
        .collect();
    assert_eq!(added.len(), 1, "one bound on the new column: {added:?}");
    let column = admin
        .query_one(
            "SELECT is_nullable,data_type,column_default FROM information_schema.columns
             WHERE table_schema='awr_team' AND table_name='credentials' AND column_name='client_name'",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(column.get::<_, String>(0), "YES");
    assert_eq!(column.get::<_, String>(1), "text");
    assert_eq!(column.get::<_, Option<String>>(2), None);

    // Credentials that predate the upgrade carry no name, and their row is otherwise unchanged.
    let old_rows = admin
        .query(
            "SELECT id,client_name FROM awr_team.credentials WHERE tenant_id='name-tenant' ORDER BY id",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(old_rows.len(), 2);
    assert!(
        old_rows
            .iter()
            .all(|row| row.get::<_, Option<String>>(1).is_none())
    );
    let mut expected_row = old_row;
    expected_row["client_name"] = Value::Null;
    assert_eq!(
        admin
            .query_one(
                "SELECT to_jsonb(c) FROM awr_team.credentials c
                 WHERE tenant_id='name-tenant' AND id='old-credential'",
                &[],
            )
            .await
            .unwrap()
            .get::<_, Value>(0),
        expected_row
    );

    // The column keeps the registered bound: 1..=120 characters and no control character.
    for (value, accepted) in [
        ("'Synthetic Client'", true),
        ("repeat('x',120)", true),
        ("repeat('客',120)", true),
        ("E'bad\\nname'", false),
        ("repeat('x',121)", false),
        ("''", false),
    ] {
        let statement = format!(
            "UPDATE awr_team.credentials SET client_name={value}
             WHERE tenant_id='name-tenant' AND id='old-credential'"
        );
        assert_eq!(
            admin.execute(&statement, &[]).await.is_ok(),
            accepted,
            "database bound answered {value} differently"
        );
        admin
            .execute(
                "UPDATE awr_team.credentials SET client_name=NULL
                 WHERE tenant_id='name-tenant' AND id='old-credential'",
                &[],
            )
            .await
            .unwrap();
    }

    // Tenant isolation and the app role's write path carry over to the new column.
    awr_team_pg::Bootstrap::grant_app(&admin, "awr_app")
        .await
        .unwrap();
    let app = common::app_client(&db).await;
    app.batch_execute(
        "SELECT set_config('awr.tenant_id','other-name-tenant',false),
                set_config('awr.project_id','name-project',false)",
    )
    .await
    .unwrap();
    assert_eq!(
        app.query_one("SELECT count(*) FROM awr_team.credentials", &[])
            .await
            .unwrap()
            .get::<_, i64>(0),
        0
    );
    app.batch_execute(
        "SELECT set_config('awr.tenant_id','name-tenant',false),
                set_config('awr.project_id','name-project',false)",
    )
    .await
    .unwrap();
    assert_eq!(
        app.execute(
            "UPDATE awr_team.credentials SET client_name='App Written'
             WHERE tenant_id='name-tenant' AND id='scoped-credential'",
            &[],
        )
        .await
        .unwrap(),
        1
    );
    assert_eq!(
        app.query_one(
            "SELECT client_name FROM awr_team.credentials
             WHERE tenant_id='name-tenant' AND id='old-credential'",
            &[],
        )
        .await
        .unwrap()
        .get::<_, Option<String>>(0),
        None
    );

    // The established old-binary gate refuses a schema newer than it understands.
    admin
        .execute(
            "UPDATE awr_team.schema_state SET version=$1 WHERE component='awr_team'",
            &[&(EXPECTED_SCHEMA_VERSION + 1)],
        )
        .await
        .unwrap();
    assert!(matches!(
        check_schema(&admin).await,
        Err(awr_team_pg::PgError::SchemaIncompatible(_))
    ));
    assert!(matches!(
        migrate(&admin).await,
        Err(awr_team_pg::PgError::SchemaIncompatible(_))
    ));
}

#[tokio::test]
async fn schema64_project_updates_are_atomic_versioned_and_isolated() {
    let (_guard, admin, db) = common::historical_team_schema(63).await;
    let ddl = include_str!("../migrations/20261115000064_project_period_updates.sql");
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
    let rolled_back = admin
        .query_one(
            "SELECT (SELECT version FROM awr_team.schema_state),
                to_regclass('awr_team.project_period_updates')::text,
                to_regclass('awr_team.project_period_update_current')::text",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(rolled_back.get::<_, i32>(0), 63);
    assert_eq!(rolled_back.get::<_, Option<String>>(1), None);
    assert_eq!(rolled_back.get::<_, Option<String>>(2), None);

    migrate(&admin).await.unwrap();
    migrate(&admin).await.unwrap();
    check_schema(&admin).await.unwrap();
    admin.batch_execute("INSERT INTO awr_team.tenants(id,name,status)
          VALUES('update-tenant','Synthetic updates','active');
        INSERT INTO awr_team.projects(tenant_id,id,key,mode,coordinator_epoch,status)
          VALUES('update-tenant','update-project','updates','team','epoch','active');
        INSERT INTO awr_team.project_period_updates(tenant_id,project_id,id,period_kind,period_key,
          starts_on,ends_on,status,summary,author_person_id,author_display_name,
          recorded_by_actor_id,recorded_by_client_id,request_id,version)
          VALUES('update-tenant','update-project','week-v1','week','2026-W47','2026-11-16',
            '2026-11-22','risk','First caller sentence','lead','Jordan Lee','agent','client','request-v1',1);
        INSERT INTO awr_team.project_period_update_current(tenant_id,project_id,period_kind,period_key,update_id)
          VALUES('update-tenant','update-project','week','2026-W47','week-v1');").await.unwrap();
    let before: Value = admin
        .query_one(
            "SELECT to_jsonb(u) FROM awr_team.project_period_updates u WHERE id='week-v1'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    for statement in [
        "UPDATE awr_team.project_period_updates SET summary='rewrite' WHERE id='week-v1'",
        "DELETE FROM awr_team.project_period_updates WHERE id='week-v1'",
        "INSERT INTO awr_team.project_period_update_current(tenant_id,project_id,period_kind,period_key,update_id)
          VALUES('update-tenant','update-project','week','2026-W47','week-v1')",
        "INSERT INTO awr_team.project_period_updates(tenant_id,project_id,id,period_kind,period_key,
          starts_on,ends_on,status,summary,author_person_id,author_display_name,
          recorded_by_actor_id,recorded_by_client_id,request_id,version)
          VALUES('update-tenant','update-project','bad-controls','week','2026-W47','2026-11-16',
            '2026-11-22','risk',E'bad\\nline','lead','Jordan','agent','client','bad-controls',2)",
        "INSERT INTO awr_team.project_period_updates(tenant_id,project_id,id,period_kind,period_key,
          starts_on,ends_on,status,summary,author_person_id,author_display_name,
          recorded_by_actor_id,recorded_by_client_id,request_id,version)
          VALUES('update-tenant','update-project','too-long','week','2026-W47','2026-11-16',
            '2026-11-22','risk',repeat('x',201),'lead','Jordan','agent','client','too-long',2)",
    ] {
        assert!(
            admin.batch_execute(statement).await.is_err(),
            "database invariant accepted invalid write: {statement}"
        );
        admin.batch_execute("ROLLBACK").await.unwrap();
    }
    admin.batch_execute("INSERT INTO awr_team.project_period_updates(tenant_id,project_id,id,period_kind,period_key,
          starts_on,ends_on,status,summary,author_person_id,author_display_name,
          recorded_by_actor_id,recorded_by_client_id,request_id,version,supersedes_update_id)
          VALUES('update-tenant','update-project','week-v2','week','2026-W47','2026-11-16',
            '2026-11-22','off','Second caller sentence','lead','Jordan Lee','agent','client','request-v2',2,'week-v1');
        UPDATE awr_team.project_period_update_current SET update_id='week-v2'
          WHERE tenant_id='update-tenant' AND project_id='update-project'
            AND period_kind='week' AND period_key='2026-W47';").await.unwrap();
    let after: Value = admin
        .query_one(
            "SELECT to_jsonb(u) FROM awr_team.project_period_updates u WHERE id='week-v1'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(after, before);
    let counts = admin
        .query_one(
            "SELECT (SELECT count(*) FROM awr_team.project_period_updates),
                (SELECT count(*) FROM awr_team.project_period_update_current),
                (SELECT relrowsecurity FROM pg_class WHERE oid='awr_team.project_period_updates'::regclass),
                (SELECT relforcerowsecurity FROM pg_class WHERE oid='awr_team.project_period_update_current'::regclass)",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(counts.get::<_, i64>(0), 2);
    assert_eq!(counts.get::<_, i64>(1), 1);
    assert!(counts.get::<_, bool>(2) && counts.get::<_, bool>(3));

    // The current pointer cannot name another period's historical row.
    admin.batch_execute("INSERT INTO awr_team.project_period_updates(tenant_id,project_id,id,period_kind,period_key,
          starts_on,ends_on,status,summary,author_person_id,author_display_name,
          recorded_by_actor_id,recorded_by_client_id,request_id,version)
          VALUES('update-tenant','update-project','month-v1','month','2026-11','2026-11-01',
            '2026-11-30','ok','Monthly sentence','lead','Jordan Lee','agent','client','month-v1',1)").await.unwrap();
    assert!(
        admin.execute("INSERT INTO awr_team.project_period_update_current(tenant_id,project_id,period_kind,period_key,update_id)
          VALUES('update-tenant','update-project','month','2026-10','month-v1')", &[]).await.is_err()
    );

    awr_team_pg::Bootstrap::grant_app(&admin, "awr_app")
        .await
        .unwrap();
    let app = common::app_client(&db).await;
    app.batch_execute(
        "SELECT set_config('awr.tenant_id','other-tenant',false),
        set_config('awr.project_id','update-project',false)",
    )
    .await
    .unwrap();
    assert_eq!(
        app.query_one("SELECT count(*) FROM awr_team.project_period_updates", &[])
            .await
            .unwrap()
            .get::<_, i64>(0),
        0
    );
    app.batch_execute(
        "SELECT set_config('awr.tenant_id','update-tenant',false),
        set_config('awr.project_id','update-project',false)",
    )
    .await
    .unwrap();
    assert_eq!(
        app.query_one("SELECT count(*) FROM awr_team.project_period_updates", &[])
            .await
            .unwrap()
            .get::<_, i64>(0),
        3
    );

    // The established old-binary gate refuses a schema newer than it understands.
    admin
        .execute(
            "UPDATE awr_team.schema_state SET version=$1 WHERE component='awr_team'",
            &[&(EXPECTED_SCHEMA_VERSION + 1)],
        )
        .await
        .unwrap();
    assert!(matches!(
        check_schema(&admin).await,
        Err(awr_team_pg::PgError::SchemaIncompatible(_))
    ));
    assert!(matches!(
        migrate(&admin).await,
        Err(awr_team_pg::PgError::SchemaIncompatible(_))
    ));
}

#[tokio::test]
async fn schema65_fact_snapshot_upgrade_preserves_legacy_null_and_requires_complete_facts() {
    let (_guard, admin, _) = common::historical_team_schema(64).await;
    admin
        .batch_execute(
            "INSERT INTO awr_team.tenants(id,name,status)
               VALUES('fact-tenant','Synthetic facts','active');
             INSERT INTO awr_team.projects(tenant_id,id,key,mode,coordinator_epoch,status)
               VALUES('fact-tenant','fact-project','facts','team','epoch','active');
             INSERT INTO awr_team.project_period_updates(tenant_id,project_id,id,period_kind,
               period_key,starts_on,ends_on,status,summary,author_person_id,author_display_name,
               recorded_by_actor_id,recorded_by_client_id,request_id,version)
               VALUES('fact-tenant','fact-project','legacy','week','2026-W47','2026-11-16',
                 '2026-11-22','ok','Legacy sentence','lead','Synthetic lead','agent','client','legacy',1)",
        )
        .await
        .unwrap();
    let ddl = include_str!("../migrations/20261119000065_project_update_fact_snapshots.sql");
    assert!(
        admin
            .batch_execute(&ddl.replace(
                "UPDATE awr_team.schema_state",
                "SELECT 1/0; UPDATE awr_team.schema_state",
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
        64
    );

    migrate(&admin).await.unwrap();
    migrate(&admin).await.unwrap();
    check_schema(&admin).await.unwrap();
    let legacy = admin
        .query_one(
            "SELECT p.settings_json,u.fact_snapshot_ref,u.fact_snapshot_json,
                u.fact_window_start_unix_ms,u.fact_window_end_unix_ms,u.fact_time_zone,u.summary
             FROM awr_team.projects p
             JOIN awr_team.project_period_updates u ON u.tenant_id=p.tenant_id AND u.project_id=p.id
             WHERE p.tenant_id='fact-tenant' AND p.id='fact-project'",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(legacy.get::<_, Value>(0), json!({}));
    assert_eq!(legacy.get::<_, Option<String>>(1), None);
    assert_eq!(legacy.get::<_, Option<Value>>(2), None);
    assert_eq!(legacy.get::<_, Option<i64>>(3), None);
    assert_eq!(legacy.get::<_, Option<i64>>(4), None);
    assert_eq!(legacy.get::<_, Option<String>>(5), None);
    assert_eq!(legacy.get::<_, String>(6), "Legacy sentence");

    assert!(
        admin
            .execute(
                "INSERT INTO awr_team.project_period_updates(tenant_id,project_id,id,period_kind,
                   period_key,starts_on,ends_on,status,summary,author_person_id,author_display_name,
                   recorded_by_actor_id,recorded_by_client_id,request_id,version,fact_snapshot_ref)
                   VALUES('fact-tenant','fact-project','partial','month','2026-11','2026-11-01',
                     '2026-11-30','ok','Partial facts','lead','Synthetic lead','agent','client','partial',1,
                     'snapshot-without-facts')",
                &[],
            )
            .await
            .is_err()
    );
    admin.batch_execute("ROLLBACK").await.unwrap();
    assert!(
        admin
            .execute(
                "INSERT INTO awr_team.projects(tenant_id,id,key,mode,coordinator_epoch,status,settings_json)
                 VALUES('fact-tenant','bad-settings','bad','team','epoch','active','[]')",
                &[],
            )
            .await
            .is_err()
    );
    admin.batch_execute("ROLLBACK").await.unwrap();
}

#[tokio::test]
async fn schema63_planning_rejection_upgrade_is_atomic_and_preserves_earlier_candidates() {
    let (_guard, admin, _) = common::historical_team_schema(62).await;
    admin.batch_execute("INSERT INTO awr_team.tenants(id,name,status) VALUES('planning-tenant','Planning','active');
        INSERT INTO awr_team.projects(tenant_id,id,key,mode,coordinator_epoch,status)
          VALUES('planning-tenant','planning-project','planning','team','epoch','active');
        INSERT INTO awr_team.planning_candidates(tenant_id,project_id,id,author_person_id,
          author_actor_id,author_client_id,baseline_digest,baseline_epoch,draft_revision,candidate_digest,
          state,changes_json,self_approve_policy_json,delivery_completion_policy)
          VALUES('planning-tenant','planning-project','earlier-candidate','member','actor','client',
            'baseline','epoch',1,repeat('a',64),'drafting','[]','{}','independent_review')").await.unwrap();
    let before: Value = admin
        .query_one(
            "SELECT to_jsonb(c) FROM awr_team.planning_candidates c",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let ddl = include_str!("../migrations/20261115000063_planning_rejections.sql");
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
    let rolled_back = admin
        .query_one(
            "SELECT (SELECT version FROM awr_team.schema_state),
        to_regclass('awr_team.planning_rejections')::text",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(rolled_back.get::<_, i32>(0), 62);
    assert!(rolled_back.get::<_, Option<String>>(1).is_none());
    migrate(&admin).await.unwrap();
    migrate(&admin).await.unwrap();
    check_schema(&admin).await.unwrap();
    let after: Value = admin
        .query_one(
            "SELECT to_jsonb(c) FROM awr_team.planning_candidates c",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    // The new column is absent on v62. It must be NULL after upgrade,
    // and every field present on the original candidate must be unchanged.
    let mut expected = before;
    expected["requested_allow_self_approve_ordinary"] = Value::Null;
    assert_eq!(after, expected);
    let table = admin
        .query_one(
            "SELECT relrowsecurity,relforcerowsecurity,
        (SELECT count(*) FROM awr_team.planning_rejections) FROM pg_class
        WHERE oid='awr_team.planning_rejections'::regclass",
            &[],
        )
        .await
        .unwrap();
    assert!(table.get::<_, bool>(0));
    assert!(table.get::<_, bool>(1));
    assert_eq!(table.get::<_, i64>(2), 0);
}

#[tokio::test]
async fn schema60_route_registry_is_atomic_repeatable_and_preserves_existing_connectors() {
    let (_g, admin, _) = common::historical_team_schema(59).await;
    assert!(matches!(
        check_schema(&admin).await,
        Err(awr_team_pg::PgError::SchemaIncompatible(_))
    ));
    admin.batch_execute("INSERT INTO awr_team.tenants(id,name,status) VALUES('route-tenant','Routes','active');
        INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status)
          VALUES('route-tenant','worker','system','Worker','active');
        INSERT INTO awr_team.projects(tenant_id,id,key,mode,coordinator_epoch,status)
          VALUES('route-tenant','route-project','routes','team','epoch','active');
        INSERT INTO awr_team.work_items(tenant_id,project_id,id,external_key)
          VALUES('route-tenant','route-project','work','work');
        INSERT INTO awr_team.delivery_connectors(tenant_id,project_id,id,scope_id,workstream_id,work_id,
          provider,resource,principal_actor_id,principal_client_id,fact_source,version,coordinator_epoch,enabled,configured_by_actor_id)
          VALUES('route-tenant','route-project','connector','main','stream','work',
            'neutral-git','fixture://repository','worker','worker-client','adapter_observation',3,'epoch',true,'worker')").await.unwrap();
    let before: Value = admin
        .query_one(
            "SELECT to_jsonb(c) FROM awr_team.delivery_connectors c",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let ddl = include_str!("../migrations/20261108000060_delivery_route_templates.sql");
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
    let rolled_back = admin
        .query_one(
            "SELECT (SELECT version FROM awr_team.schema_state),
        to_regclass('awr_team.delivery_route_templates')::text",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(rolled_back.get::<_, i32>(0), 59);
    assert!(rolled_back.get::<_, Option<String>>(1).is_none());
    migrate(&admin).await.unwrap();
    migrate(&admin).await.unwrap();
    check_schema(&admin).await.unwrap();
    let after: Value = admin
        .query_one(
            "SELECT to_jsonb(c) FROM awr_team.delivery_connectors c",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(after, before);
    let registry = admin
        .query_one(
            "SELECT relrowsecurity,relforcerowsecurity,
        (SELECT count(*) FROM awr_team.delivery_route_templates)
        FROM pg_class WHERE oid='awr_team.delivery_route_templates'::regclass",
            &[],
        )
        .await
        .unwrap();
    assert!(registry.get::<_, bool>(0));
    assert!(registry.get::<_, bool>(1));
    assert_eq!(registry.get::<_, i64>(2), 0);
}

#[tokio::test]
async fn schema55_adds_nullable_version_bound_source_locator_atomically() {
    let (_g, admin, _) = common::historical_team_schema(54).await;
    let ddl = include_str!("../migrations/20261010000055_delivery_source_locator.sql");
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
    let rollback = admin
        .query_one(
            "SELECT (SELECT version FROM awr_team.schema_state),
         (SELECT count(*) FROM information_schema.columns WHERE table_schema='awr_team'
          AND table_name='delivery_connectors' AND column_name LIKE 'source_locator_%')",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(rollback.get::<_, i32>(0), 54);
    assert_eq!(rollback.get::<_, i64>(1), 0);

    migrate(&admin).await.unwrap();
    migrate(&admin).await.unwrap();
    check_schema(&admin).await.unwrap();
    let upgraded = admin
        .query_one(
            "SELECT (SELECT version FROM awr_team.schema_state),
         (SELECT count(*) FROM information_schema.columns WHERE table_schema='awr_team'
          AND table_name='delivery_connectors' AND column_name LIKE 'source_locator_%'),
         (SELECT count(*) FROM pg_constraint WHERE conname='delivery_source_locator_complete')",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(upgraded.get::<_, i32>(0), EXPECTED_SCHEMA_VERSION);
    assert_eq!(upgraded.get::<_, i64>(1), 3);
    assert_eq!(upgraded.get::<_, i64>(2), 1);

    admin.batch_execute("INSERT INTO awr_team.tenants(id,name,status) VALUES('locator-tenant','Locator','active');
        INSERT INTO awr_team.projects(tenant_id,id,key,mode,coordinator_epoch,status)
            VALUES('locator-tenant','locator-project','locator','team','locator-epoch','active');
        INSERT INTO awr_team.work_items(tenant_id,project_id,id,external_key)
            VALUES('locator-tenant','locator-project','locator-work','locator-work');
        INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status)
            VALUES('locator-tenant','locator-actor','system','Locator actor','active');
        INSERT INTO awr_team.delivery_connectors(tenant_id,project_id,id,scope_id,workstream_id,work_id,
            provider,resource,principal_actor_id,principal_client_id,fact_source,version,coordinator_epoch,enabled,configured_by_actor_id)
            VALUES('locator-tenant','locator-project','locator-connector','main','locator-stream','locator-work',
                'reference','fixture://locator','locator-actor','locator-client','adapter_observation',1,'locator-epoch',true,'locator-actor')").await.unwrap();
    let contract = "awr-git-source-v1";
    let url = "https://git.example.invalid/team/repository.git";
    for (name, contract_value, url_value, version_value) in [
        ("contract_only", Some(contract), None, None),
        ("url_only", None, Some(url), None),
        ("version_only", None, None, Some(1_i64)),
        ("contract_and_url", Some(contract), Some(url), None),
        ("contract_and_version", Some(contract), None, Some(1_i64)),
        ("url_and_version", None, Some(url), Some(1_i64)),
    ] {
        let error = admin
            .execute(
                "UPDATE awr_team.delivery_connectors
            SET source_locator_contract=$1,source_locator_url=$2,source_locator_connector_version=$3
            WHERE id='locator-connector'",
                &[&contract_value, &url_value, &version_value],
            )
            .await
            .unwrap_err();
        assert_eq!(
            error.code(),
            Some(&tokio_postgres::error::SqlState::CHECK_VIOLATION),
            "partial locator must be rejected: {name}"
        );
    }
    assert_eq!(
        admin
            .execute(
                "UPDATE awr_team.delivery_connectors
        SET source_locator_contract=$1,source_locator_url=$2,source_locator_connector_version=$3
        WHERE id='locator-connector'",
                &[&Some(contract), &Some(url), &Some(1_i64)]
            )
            .await
            .unwrap(),
        1
    );
    assert_eq!(admin.execute("UPDATE awr_team.delivery_connectors
        SET source_locator_contract=NULL,source_locator_url=NULL,source_locator_connector_version=NULL
        WHERE id='locator-connector'", &[]).await.unwrap(),1);
}

#[tokio::test]
async fn schema54_late_policy_upgrade_is_atomic_and_preserves_v1_history() {
    let (_g, admin, _) = common::historical_team_schema(53).await;
    admin.batch_execute("INSERT INTO awr_team.tenants(id,name,status) VALUES('upgrade-tenant','Upgrade','active');
        INSERT INTO awr_team.projects(tenant_id,id,key,mode,coordinator_epoch,status)
          VALUES('upgrade-tenant','upgrade-project','upgrade','team','old-epoch','active');
        INSERT INTO awr_team.work_scopes(tenant_id,project_id,id,name,status)
          VALUES('upgrade-tenant','upgrade-project','main','Main','active');
        INSERT INTO awr_team.work_items(tenant_id,project_id,id,external_key)
          VALUES('upgrade-tenant','upgrade-project','old-work','old-work');
        INSERT INTO awr_team.executions(tenant_id,project_id,id,work_id,fence,contract_hash,executor_actor_id,state,settlement_policy_json)
          VALUES('upgrade-tenant','upgrade-project','old-run','old-work',1,'old-contract','old-actor','unknown',
                 '{\"mode\":\"independent_workspace_v1\",\"workspace_id\":\"old-workspace\"}');
        INSERT INTO awr_team.execution_receipts(tenant_id,project_id,id,execution_id,reporter_actor_id,receipt_kind,digest,payload_json)
          VALUES('upgrade-tenant','upgrade-project','old-receipt','old-run','old-actor','caller_asserted','old-digest','{\"note\":\"Preserved unknown observation\"}')")
        .await.unwrap();
    let observe =
        "SELECT jsonb_build_object('execution',(SELECT to_jsonb(e) FROM awr_team.executions e),
                   'receipt',(SELECT to_jsonb(r) FROM awr_team.execution_receipts r))";
    let before: Value = admin.query_one(observe, &[]).await.unwrap().get(0);
    let v2 = json!({"mode":"independent_workspace_v2","workspace_id":"new-workspace"});
    let update = "UPDATE awr_team.executions SET settlement_policy_json=$1 WHERE id='old-run'";
    assert!(admin.execute(update, &[&v2]).await.is_err());
    let ddl = include_str!("../migrations/20261009000054_late_workspace_reports.sql");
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
    let version: i32 = admin
        .query_one("SELECT version FROM awr_team.schema_state", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(version, 53);
    assert!(admin.execute(update, &[&v2]).await.is_err());
    assert_eq!(
        admin
            .query_one(observe, &[])
            .await
            .unwrap()
            .get::<_, Value>(0),
        before
    );
    migrate(&admin).await.unwrap();
    migrate(&admin).await.unwrap();
    check_schema(&admin).await.unwrap();
    assert_eq!(
        admin
            .query_one(observe, &[])
            .await
            .unwrap()
            .get::<_, Value>(0),
        before
    );
    for malformed in [
        json!({"mode":"future","workspace_id":"workspace"}),
        json!({"mode":"independent_workspace_v2"}),
        json!({"mode":"independent_workspace_v2","workspace_id":"../shared"}),
        json!({"mode":"independent_workspace_v2","workspace_id":"workspace","trusted_executor":true}),
    ] {
        assert!(admin.execute(update, &[&malformed]).await.is_err());
    }
    // This administrative fixture write tests only the closed database constraint.
    // Product commands cannot reinterpret a previously admitted V1 run.
    assert_eq!(admin.execute(update, &[&v2]).await.unwrap(), 1);
}

#[tokio::test]
async fn schema52_writeback_intent_upgrade_is_atomic_preserves_unknown_history_and_rls() {
    let (_g, admin, db) = common::historical_team_schema(52).await;
    // Retained legacy data is a migration fixture, never recovery authority.
    admin.batch_execute("INSERT INTO awr_team.tenants(id,name,status) VALUES('upgrade-tenant','Upgrade','active');
        INSERT INTO awr_team.projects(tenant_id,id,key,mode,coordinator_epoch,status)
            VALUES('upgrade-tenant','upgrade-project','upgrade','team','old-epoch','active');
        INSERT INTO awr_team.planning_candidates(tenant_id,project_id,id,author_person_id,author_actor_id,author_client_id,
            baseline_digest,baseline_epoch,draft_revision,candidate_digest,state,changes_json,self_approve_policy_json,delivery_completion_policy)
            VALUES('upgrade-tenant','upgrade-project','legacy-candidate','author','author','author-client',
                'old-base','1',1,'old-candidate','published','[]','{}','ordinary_confirm');
        INSERT INTO awr_team.planning_approvals(tenant_id,project_id,id,candidate_id,candidate_digest,draft_revision,
            approver_person_id,approver_actor_id,approver_client_id,self_approved)
            VALUES('upgrade-tenant','upgrade-project','legacy-approval','legacy-candidate','old-candidate',1,
                'reviewer','reviewer','reviewer-client',false);
        INSERT INTO awr_team.planning_publish_receipts(tenant_id,project_id,id,candidate_id,candidate_digest,draft_revision,
            approval_id,publisher_actor_id,publisher_client_id)
            VALUES('upgrade-tenant','upgrade-project','legacy-publication','legacy-candidate','old-candidate',1,
                'legacy-approval','publisher','publisher-client');
        INSERT INTO awr_team.planning_writeback_journals(tenant_id,project_id,request_id,candidate_id,candidate_digest,
            publish_receipt_id,phase,before_fingerprint,after_fingerprint,publisher_actor_id,body_json)
            VALUES('upgrade-tenant','upgrade-project','legacy-request','legacy-candidate','old-candidate',
                'legacy-publication','source_written','old-before','old-after','publisher','{\"retained\":true}')")
        .await.unwrap();
    let original: Value = admin
        .query_one(
            "SELECT to_jsonb(j) FROM awr_team.planning_writeback_journals j",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let ddl = include_str!("../migrations/20261008000053_planning_writeback_intent.sql");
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
    let rollback=admin.query_one("SELECT (SELECT version FROM awr_team.schema_state),
        (SELECT count(*) FROM information_schema.columns WHERE table_schema='awr_team' AND table_name='planning_writeback_journals'
         AND column_name IN ('intent_hash','intent_json','dependency_work_ids'))",&[]).await.unwrap();
    assert_eq!(rollback.get::<_, i32>(0), 52);
    assert_eq!(rollback.get::<_, i64>(1), 0);
    assert_eq!(
        admin
            .query_one(
                "SELECT to_jsonb(j) FROM awr_team.planning_writeback_journals j",
                &[]
            )
            .await
            .unwrap()
            .get::<_, Value>(0),
        original
    );
    migrate(&admin).await.unwrap();
    migrate(&admin).await.unwrap();
    check_schema(&admin).await.unwrap();
    let mut upgraded: Value = admin
        .query_one(
            "SELECT to_jsonb(j) FROM awr_team.planning_writeback_journals j",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let fields = upgraded.as_object_mut().unwrap();
    assert_eq!(fields.remove("intent_hash"), Some(Value::Null));
    assert_eq!(fields.remove("intent_json"), Some(Value::Null));
    assert_eq!(fields.remove("dependency_work_ids"), Some(json!([])));
    assert_eq!(
        upgraded, original,
        "Migration must not infer original identity, request or affected dependency authority"
    );
    let rls=admin.query_one("SELECT relrowsecurity,relforcerowsecurity FROM pg_class WHERE oid='awr_team.planning_writeback_journals'::regclass",&[]).await.unwrap();
    assert!(rls.get::<_, bool>(0) && rls.get::<_, bool>(1));
    awr_team_pg::Bootstrap::grant_app(&admin, "awr_app")
        .await
        .unwrap();
    let app = common::app_client(&db).await;
    for settings in [
        "SELECT set_config('awr.tenant_id','other-tenant',false),set_config('awr.project_id','upgrade-project',false)",
        "SELECT set_config('awr.tenant_id','upgrade-tenant',false),set_config('awr.project_id','other-project',false)",
    ] {
        app.batch_execute(settings).await.unwrap();
        assert_eq!(
            app.query_one(
                "SELECT count(*) FROM awr_team.planning_writeback_journals",
                &[]
            )
            .await
            .unwrap()
            .get::<_, i64>(0),
            0
        );
        assert_eq!(app.execute("UPDATE awr_team.planning_writeback_journals SET phase='completed' WHERE request_id='legacy-request'",&[]).await.unwrap(),0);
    }
    app.batch_execute("SELECT set_config('awr.tenant_id','upgrade-tenant',false),set_config('awr.project_id','upgrade-project',false)").await.unwrap();
    assert_eq!(
        app.query_one(
            "SELECT count(*) FROM awr_team.planning_writeback_journals",
            &[]
        )
        .await
        .unwrap()
        .get::<_, i64>(0),
        1
    );
    assert_eq!(
        app.execute(
            "UPDATE awr_team.planning_writeback_journals SET intent_hash=repeat('a',64)",
            &[]
        )
        .await
        .unwrap_err()
        .code(),
        Some(&tokio_postgres::error::SqlState::CHECK_VIOLATION)
    );
    assert_eq!(
        admin
            .query_one(
                "SELECT phase,intent_hash,intent_json FROM awr_team.planning_writeback_journals",
                &[]
            )
            .await
            .unwrap()
            .get::<_, String>(0),
        "source_written"
    );
}

#[tokio::test]
async fn schema51_artifact_adoptions_upgrade_atomically_preserve_exports_and_enforce_rls() {
    let (_g, admin, db) = common::historical_team_schema(51).await;
    admin.batch_execute("INSERT INTO awr_team.tenants(id,name,status) VALUES('upgrade-tenant','Upgrade','active');
        INSERT INTO awr_team.projects(tenant_id,id,key,mode,coordinator_epoch,status)
            VALUES('upgrade-tenant','upgrade-project','upgrade','team','old-epoch','active');
        INSERT INTO awr_team.work_items(tenant_id,project_id,id,external_key) VALUES('upgrade-tenant','upgrade-project','legacy-work','legacy-work');
        INSERT INTO awr_team.completion_receipts(tenant_id,project_id,id,work_id,scope_id,contract_hash,result_digest,
            dependency_binding_hash,evidence_bundle_hash,policy,approved_by_json,independence_kind)
            VALUES('upgrade-tenant','upgrade-project','legacy-receipt','legacy-work','main','old-contract','old-result',
                'old-dependencies','old-bundle','ordinary_confirm','{}','unspecified');
        INSERT INTO awr_team.artifacts(tenant_id,project_id,id,object_key,sha256,byte_length,media_type,state,created_by)
            VALUES('upgrade-tenant','upgrade-project','legacy-artifact','fixture',repeat('a',64),0,'text/plain','finalized','fixture-author');
        INSERT INTO awr_team.workstream_artifact_exports(tenant_id,project_id,id,provider_work_id,consumer_work_id,receipt_id,artifact_id,
            disclosure_sha256,manifest_json,proof_json,published_by_actor_id,published_by_client_id)
            VALUES('upgrade-tenant','upgrade-project','legacy-export','legacy-work','consumer','legacy-receipt','legacy-artifact',
                repeat('b',64),'{\"historical\":true}','{\"original\":true}','publisher','client')").await.unwrap();
    let original: Value = admin
        .query_one(
            "SELECT to_jsonb(e) FROM awr_team.workstream_artifact_exports e",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let ddl = include_str!("../migrations/20261008000052_workstream_artifact_adoptions.sql");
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
    let rollback = admin.query_one("SELECT (SELECT version FROM awr_team.schema_state),to_regclass('awr_team.workstream_artifact_adoptions')::text", &[]).await.unwrap();
    assert_eq!(rollback.get::<_, i32>(0), 51);
    assert!(rollback.get::<_, Option<String>>(1).is_none());
    migrate(&admin).await.unwrap();
    migrate(&admin).await.unwrap();
    check_schema(&admin).await.unwrap();
    assert_eq!(
        admin
            .query_one(
                "SELECT to_jsonb(e) FROM awr_team.workstream_artifact_exports e",
                &[]
            )
            .await
            .unwrap()
            .get::<_, Value>(0),
        original
    );
    assert_eq!(
        admin
            .query_one(
                "SELECT count(*) FROM awr_team.workstream_artifact_adoptions",
                &[]
            )
            .await
            .unwrap()
            .get::<_, i64>(0),
        0,
        "Upgrade must not adopt an old export or fabricate consumer consent"
    );
    let rls = admin.query_one("SELECT relrowsecurity,relforcerowsecurity FROM pg_class WHERE oid='awr_team.workstream_artifact_adoptions'::regclass", &[]).await.unwrap();
    assert!(rls.get::<_, bool>(0) && rls.get::<_, bool>(1));
    let insert = "INSERT INTO awr_team.workstream_artifact_adoptions(tenant_id,project_id,id,consumer_work_id,provider_work_id,export_id,
        export_version,disclosure_sha256,consumer_contract_hash,consumer_ownership_version,version,adopted_by_actor_id,adopted_by_client_id)
        VALUES('upgrade-tenant','upgrade-project',$1,'consumer','legacy-work','legacy-export',1,repeat('b',64),repeat('c',64),1,1,'consumer','client')";
    admin.execute(insert, &[&"fixture-adoption"]).await.unwrap();
    awr_team_pg::Bootstrap::grant_app(&admin, "awr_app")
        .await
        .unwrap();
    let app = common::app_client(&db).await;
    for settings in [
        "SELECT set_config('awr.tenant_id','other-tenant',false),set_config('awr.project_id','upgrade-project',false)",
        "SELECT set_config('awr.tenant_id','upgrade-tenant',false),set_config('awr.project_id','other-project',false)",
    ] {
        app.batch_execute(settings).await.unwrap();
        assert_eq!(
            app.query_one(
                "SELECT count(*) FROM awr_team.workstream_artifact_adoptions",
                &[]
            )
            .await
            .unwrap()
            .get::<_, i64>(0),
            0
        );
        assert_eq!(
            app.execute(insert, &[&"forbidden-adoption"])
                .await
                .unwrap_err()
                .code(),
            Some(&tokio_postgres::error::SqlState::INSUFFICIENT_PRIVILEGE)
        );
    }
    app.batch_execute("SELECT set_config('awr.tenant_id','upgrade-tenant',false),set_config('awr.project_id','upgrade-project',false)").await.unwrap();
    assert_eq!(
        app.query_one(
            "SELECT count(*) FROM awr_team.workstream_artifact_adoptions",
            &[]
        )
        .await
        .unwrap()
        .get::<_, i64>(0),
        1
    );
    assert!(
        admin
            .execute(insert, &[&"duplicate-generation"])
            .await
            .is_err()
    );
    admin
        .batch_execute("UPDATE awr_team.workstream_artifact_adoptions SET selected=false")
        .await
        .unwrap();
    admin
        .execute(
            &insert.replace(",1,'consumer','client')", ",2,'consumer','client')"),
            &[&"next-generation"],
        )
        .await
        .unwrap();
    assert_eq!(admin.query_one("SELECT count(*),count(*) FILTER(WHERE selected) FROM awr_team.workstream_artifact_adoptions", &[]).await.unwrap().get::<_, i64>(0), 2);
}

#[tokio::test]
async fn schema50_approved_exports_upgrade_atomically_preserve_history_and_enforce_rls() {
    let (_g, admin, db) = common::historical_team_schema(50).await;
    admin.batch_execute("INSERT INTO awr_team.tenants(id,name,status) VALUES('upgrade-tenant','Upgrade','active');
        INSERT INTO awr_team.projects(tenant_id,id,key,mode,coordinator_epoch,status)
            VALUES('upgrade-tenant','upgrade-project','upgrade','team','old-epoch','active');
        INSERT INTO awr_team.work_items(tenant_id,project_id,id,external_key) VALUES('upgrade-tenant','upgrade-project','legacy-work','legacy-work');
        INSERT INTO awr_team.completion_receipts(tenant_id,project_id,id,work_id,scope_id,contract_hash,result_digest,
            dependency_binding_hash,evidence_bundle_hash,policy,approved_by_json,independence_kind)
            VALUES('upgrade-tenant','upgrade-project','legacy-receipt','legacy-work','main','old-contract','old-result',
                'old-dependencies','old-bundle','ordinary_confirm','{}','unspecified');
        INSERT INTO awr_team.artifacts(tenant_id,project_id,id,object_key,sha256,byte_length,media_type,state,created_by)
            VALUES('upgrade-tenant','upgrade-project','legacy-artifact','fixture',repeat('a',64),0,'text/plain','finalized','fixture-author')").await.unwrap();
    let original: Value = admin
        .query_one(
            "SELECT to_jsonb(r) FROM awr_team.completion_receipts r",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let ddl = include_str!("../migrations/20261008000051_workstream_artifact_exports.sql");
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
    let rolled_back=admin.query_one("SELECT (SELECT version FROM awr_team.schema_state),to_regclass('awr_team.workstream_artifact_exports')::text",&[]).await.unwrap();
    assert_eq!(rolled_back.get::<_, i32>(0), 50);
    assert!(rolled_back.get::<_, Option<String>>(1).is_none());
    migrate(&admin).await.unwrap();
    migrate(&admin).await.unwrap();
    check_schema(&admin).await.unwrap();
    assert_eq!(
        admin
            .query_one(
                "SELECT to_jsonb(r) FROM awr_team.completion_receipts r",
                &[]
            )
            .await
            .unwrap()
            .get::<_, Value>(0),
        original,
        "Migration must not invent original review references or alter historical receipts"
    );
    let isolation=admin.query_one("SELECT relrowsecurity,relforcerowsecurity FROM pg_class WHERE oid='awr_team.workstream_artifact_exports'::regclass",&[]).await.unwrap();
    assert!(isolation.get::<_, bool>(0) && isolation.get::<_, bool>(1));
    let insert="INSERT INTO awr_team.workstream_artifact_exports(tenant_id,project_id,id,provider_work_id,consumer_work_id,receipt_id,artifact_id,
        disclosure_sha256,manifest_json,proof_json,published_by_actor_id,published_by_client_id)
        VALUES('upgrade-tenant','upgrade-project',$1,'legacy-work','consumer','legacy-receipt','legacy-artifact',repeat('b',64),'{}','{}','publisher','client')";
    admin.execute(insert, &[&"fixture-export"]).await.unwrap();
    awr_team_pg::Bootstrap::grant_app(&admin, "awr_app")
        .await
        .unwrap();
    let app = common::app_client(&db).await;
    app.batch_execute("SELECT set_config('awr.tenant_id','other-tenant',false),set_config('awr.project_id','upgrade-project',false)").await.unwrap();
    assert_eq!(
        app.query_one(
            "SELECT count(*) FROM awr_team.workstream_artifact_exports",
            &[]
        )
        .await
        .unwrap()
        .get::<_, i64>(0),
        0
    );
    assert_eq!(
        app.execute(insert, &[&"forbidden-export"])
            .await
            .unwrap_err()
            .code(),
        Some(&tokio_postgres::error::SqlState::INSUFFICIENT_PRIVILEGE)
    );
    app.batch_execute("SELECT set_config('awr.tenant_id','upgrade-tenant',false),set_config('awr.project_id','other-project',false)").await.unwrap();
    assert_eq!(
        app.query_one(
            "SELECT count(*) FROM awr_team.workstream_artifact_exports",
            &[]
        )
        .await
        .unwrap()
        .get::<_, i64>(0),
        0
    );
    app.batch_execute("SELECT set_config('awr.tenant_id','upgrade-tenant',false),set_config('awr.project_id','upgrade-project',false)").await.unwrap();
    assert_eq!(
        app.query_one(
            "SELECT count(*) FROM awr_team.workstream_artifact_exports",
            &[]
        )
        .await
        .unwrap()
        .get::<_, i64>(0),
        1
    );
}

#[tokio::test]
async fn schema49_delivery_requests_upgrade_atomically_without_fabricating_legacy_bindings() {
    let (_guard, admin, db) = common::historical_team_schema(49).await;
    admin.batch_execute("INSERT INTO awr_team.tenants(id,name,status) VALUES('upgrade-tenant','Upgrade','active');
        INSERT INTO awr_team.projects(tenant_id,id,key,mode,coordinator_epoch,status)
            VALUES('upgrade-tenant','upgrade-project','upgrade','team','old-epoch','active');
        INSERT INTO awr_team.hard_delivery_dependencies(tenant_id,project_id,id,provider_work_id,provider_workstream_id,
            consumer_work_id,consumer_workstream_id,policy,status,completion_receipt,contract_sha256,artifact_sha256,created_at_ms,body_json)
            VALUES('upgrade-tenant','upgrade-project','legacy-dep','upstream','up-stream','downstream','down-stream',
                'fixed_delivery','active','legacy-completion','old-contract','old-artifact',10,'{\"legacy_fixture\":true}');
        INSERT INTO awr_team.export_authorizations(tenant_id,project_id,id,provider_work_id,status,completion_receipt,
            contract_sha256,artifact_sha256,export_scope_sha256,granted_by,created_at_ms,body_json)
            VALUES('upgrade-tenant','upgrade-project','legacy-export','upstream','granted','legacy-completion',
                'old-contract','old-artifact','old-scope','owner',20,'{\"legacy_fixture\":true}');
        INSERT INTO awr_team.adoption_credentials(tenant_id,project_id,id,dependency_id,status,completion_receipt,
            export_authorization_id,adopted_at_ms,body_json)
            VALUES('upgrade-tenant','upgrade-project','legacy-credential','legacy-dep','active','legacy-completion',
                'legacy-export',100,'{\"legacy_fixture\":true}');
        INSERT INTO awr_team.delivery_credential_receipts(tenant_id,project_id,request_key,subject_id,op,event_id,created_at_ms)
            SELECT 'upgrade-tenant','upgrade-project',op,'legacy-subject',op,'legacy-event-'||op,100
            FROM unnest(ARRAY['register_dependency','grant_export','adopt','revoke_dependency','revoke_export']) AS op").await.unwrap();
    let tables = [
        "hard_delivery_dependencies",
        "export_authorizations",
        "adoption_credentials",
        "delivery_credential_receipts",
    ];
    let mut originals = Vec::new();
    for table in tables {
        originals.push(admin.query_one(&format!("SELECT jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text) FROM awr_team.{table} t"), &[])
            .await.unwrap().get::<_,Value>(0));
    }
    let ddl = include_str!("../migrations/20261008000050_delivery_credential_requests.sql");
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
    let rolled_back = admin.query_one("SELECT (SELECT version FROM awr_team.schema_state),
        (SELECT count(*) FROM information_schema.columns WHERE table_schema='awr_team'
            AND table_name='delivery_credential_receipts' AND column_name IN ('request_hash','result_json'))", &[]).await.unwrap();
    assert_eq!(rolled_back.get::<_, i32>(0), 49);
    assert_eq!(rolled_back.get::<_, i64>(1), 0);
    migrate(&admin).await.unwrap();
    check_schema(&admin).await.unwrap();
    migrate(&admin).await.unwrap();
    for (table, original) in tables.into_iter().zip(originals) {
        let mut rows = admin.query_one(&format!("SELECT jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text) FROM awr_team.{table} t"), &[])
            .await.unwrap().get::<_,Value>(0);
        if table == "delivery_credential_receipts" {
            for row in rows.as_array_mut().unwrap() {
                assert_eq!(
                    row.as_object_mut().unwrap().remove("request_hash"),
                    Some(Value::Null)
                );
                assert_eq!(
                    row.as_object_mut().unwrap().remove("result_json"),
                    Some(Value::Null)
                );
            }
        }
        assert_eq!(rows, original);
        let policy = admin
            .query_one(
                "SELECT relrowsecurity,relforcerowsecurity FROM pg_class
            WHERE oid=to_regclass($1)",
                &[&format!("awr_team.{table}")],
            )
            .await
            .unwrap();
        assert!(policy.get::<_, bool>(0) && policy.get::<_, bool>(1));
    }
    for assignment in [
        "request_hash=repeat('a',64)",
        "result_json='{\"id\":\"legacy-subject\"}'",
        "request_hash=repeat('a',63),result_json='{\"id\":\"legacy-subject\"}'",
        "request_hash=repeat('A',64),result_json='{\"id\":\"legacy-subject\"}'",
        "request_hash=repeat('a',64),result_json='[]'",
        "request_hash=repeat('a',64),result_json='{}'",
        "request_hash=repeat('a',64),result_json='{\"id\":null}'",
        "request_hash=repeat('a',64),result_json='{\"id\":7}'",
        "request_hash=repeat('a',64),result_json='{\"id\":\"other-subject\"}'",
    ] {
        assert!(
            admin
                .batch_execute(&format!(
                    "UPDATE awr_team.delivery_credential_receipts SET {assignment}"
                ))
                .await
                .is_err(),
            "malformed request/outcome binding must be rejected: {assignment}"
        );
    }
    admin.batch_execute("UPDATE awr_team.delivery_credential_receipts SET request_hash=repeat('a',64),result_json='{\"id\":\"legacy-subject\"}';
        UPDATE awr_team.delivery_credential_receipts SET request_hash=NULL,result_json=NULL").await.unwrap();
    awr_team_pg::Bootstrap::grant_app(&admin, "awr_app")
        .await
        .unwrap();
    let app = common::app_client(&db).await;
    assert_eq!(
        app.query_one(
            "SELECT count(*) FROM awr_team.delivery_credential_receipts",
            &[]
        )
        .await
        .unwrap()
        .get::<_, i64>(0),
        0
    );
    app.batch_execute("SELECT set_config('awr.tenant_id','other-tenant',false),set_config('awr.project_id','upgrade-project',false)").await.unwrap();
    assert_eq!(
        app.query_one(
            "SELECT count(*) FROM awr_team.delivery_credential_receipts",
            &[]
        )
        .await
        .unwrap()
        .get::<_, i64>(0),
        0
    );
    app.batch_execute("SELECT set_config('awr.tenant_id','upgrade-tenant',false),set_config('awr.project_id','upgrade-project',false)").await.unwrap();
    assert_eq!(app.query_one("SELECT count(*) FROM awr_team.delivery_credential_receipts WHERE request_hash IS NULL AND result_json IS NULL", &[]).await.unwrap().get::<_,i64>(0),5);
}

#[tokio::test]
async fn schema48_acceptance_origins_upgrade_atomically_and_preserve_observer_and_legacy_records() {
    let (_guard, admin, db) = common::historical_team_schema(48).await;
    admin.batch_execute("INSERT INTO awr_team.tenants(id,name,status) VALUES('upgrade-tenant','Upgrade','active');
        INSERT INTO awr_team.projects(tenant_id,id,key,mode,coordinator_epoch,status)
            VALUES('upgrade-tenant','upgrade-project','upgrade','team','old-epoch','active');
        INSERT INTO awr_team.work_items(tenant_id,project_id,id,external_key) VALUES('upgrade-tenant','upgrade-project','legacy-work','legacy-work');
        INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status) VALUES('upgrade-tenant','legacy-observer','system','Legacy observer','active');
        INSERT INTO awr_team.completion_receipts(tenant_id,project_id,id,work_id,scope_id,contract_hash,result_digest,
            dependency_binding_hash,evidence_bundle_hash,policy,approved_by_json,independence_kind)
            VALUES('upgrade-tenant','upgrade-project','legacy-receipt','legacy-work','main','old-contract','old-result',
                'old-dependencies','old-bundle','ordinary_confirm','{}','unspecified');
        INSERT INTO awr_team.delivery_candidates(tenant_id,project_id,binding_digest,work_id,candidate_id,candidate_version,body_json)
            VALUES('upgrade-tenant','upgrade-project',repeat('a',64),'legacy-work','legacy-candidate','1','{\"legacy_fixture\":true}');
        INSERT INTO awr_team.delivery_connectors(tenant_id,project_id,id,scope_id,workstream_id,work_id,provider,resource,
            principal_actor_id,principal_client_id,fact_source,version,coordinator_epoch,enabled,configured_by_actor_id)
            VALUES('upgrade-tenant','upgrade-project','legacy-connector','main','legacy-stream','legacy-work','reference',
                'fixture://legacy','legacy-observer','legacy-client','adapter_observation',1,'old-epoch',true,'legacy-observer');
        INSERT INTO awr_team.delivery_inspections(tenant_id,project_id,id,connector_id,connector_version,generation,binding_digest,
            selection_version,source_snapshot_id,ownership_version,coordinator_epoch,actor_id,client_id,authority_binding,expires_at)
            VALUES('upgrade-tenant','upgrade-project','legacy-inspection','legacy-connector',1,1,repeat('a',64),1,
                'legacy-snapshot',1,'old-epoch','legacy-observer','legacy-client','legacy-authority',clock_timestamp()+interval '1 hour');
        INSERT INTO awr_team.delivery_inbox(tenant_id,project_id,id,connector_id,event_id,inspection_id,input_digest,state,receipt_json)
            VALUES('upgrade-tenant','upgrade-project','legacy-inbox','legacy-connector','legacy-event','legacy-inspection',repeat('b',64),'applied','{}');
        INSERT INTO awr_team.delivery_notifications(tenant_id,project_id,id,inbox_id,work_id)
            VALUES('upgrade-tenant','upgrade-project','legacy-notification','legacy-inbox','legacy-work');
        INSERT INTO awr_team.delivery_sync_intents(tenant_id,project_id,id,notification_id,kind,work_id,connector_id,
            connector_version,generation,candidate_digest,selection_version,read_set_json)
            VALUES('upgrade-tenant','upgrade-project','legacy-intent','legacy-notification','source','legacy-work',
                'legacy-connector',1,1,repeat('a',64),1,'{\"legacy_fixture\":true}')").await.unwrap();
    let mut originals = Vec::new();
    for table in [
        "delivery_notifications",
        "delivery_sync_intents",
        "completion_receipts",
    ] {
        let value: Value = admin
            .query_one(&format!("SELECT to_jsonb(t) FROM awr_team.{table} t"), &[])
            .await
            .unwrap()
            .get(0);
        originals.push(value);
    }
    let ddl = include_str!("../migrations/20261007000049_acceptance_source_sync.sql");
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
    let rolled_back = admin.query_one("SELECT (SELECT version FROM awr_team.schema_state),
        (SELECT count(*) FROM information_schema.columns WHERE table_schema='awr_team' AND column_name='origin')", &[])
        .await.unwrap();
    assert_eq!(rolled_back.get::<_, i32>(0), 48);
    assert_eq!(rolled_back.get::<_, i64>(1), 0);
    migrate(&admin).await.unwrap();
    check_schema(&admin).await.unwrap();
    migrate(&admin).await.unwrap();
    for (table, original) in [
        "delivery_notifications",
        "delivery_sync_intents",
        "completion_receipts",
    ]
    .into_iter()
    .zip(originals)
    {
        let mut value: Value = admin
            .query_one(&format!("SELECT to_jsonb(t) FROM awr_team.{table} t"), &[])
            .await
            .unwrap()
            .get(0);
        if table != "completion_receipts" {
            assert_eq!(
                value.as_object_mut().unwrap().remove("origin"),
                Some(json!("adapter_observation"))
            );
            assert_eq!(
                value
                    .as_object_mut()
                    .unwrap()
                    .remove("completion_receipt_id"),
                Some(Value::Null)
            );
        }
        assert_eq!(value, original);
    }
    for sql in [
        "UPDATE awr_team.delivery_notifications SET origin='unrecognized'",
        "UPDATE awr_team.delivery_notifications SET origin='domain_acceptance',completion_receipt_id='legacy-receipt'",
        "UPDATE awr_team.delivery_sync_intents SET origin='domain_acceptance',completion_receipt_id='legacy-receipt'",
        "UPDATE awr_team.delivery_sync_intents SET connector_id=NULL",
    ] {
        assert!(
            admin.batch_execute(sql).await.is_err(),
            "Malformed or mixed origins must be rejected"
        );
    }
    awr_team_pg::Bootstrap::grant_app(&admin, "awr_app")
        .await
        .unwrap();
    let app = common::app_client(&db).await;
    assert_eq!(
        app.query_one("SELECT count(*) FROM awr_team.delivery_sync_intents", &[])
            .await
            .unwrap()
            .get::<_, i64>(0),
        0,
        "Existing forced RLS must remain effective"
    );
    assert_eq!(admin.query_one("SELECT count(*) FROM awr_team.delivery_notifications WHERE origin='domain_acceptance'", &[])
        .await.unwrap().get::<_,i64>(0), 0, "Migration must not infer acceptance from historical completions");
}

#[tokio::test]
async fn schema47_simulated_completion_upgrade_is_atomic_and_keeps_legacy_receipts() {
    let (_g, admin, _) = common::historical_team_schema(47).await;
    admin.batch_execute("INSERT INTO awr_team.tenants(id,name,status) VALUES('upgrade-tenant','Upgrade','active');
        INSERT INTO awr_team.projects(tenant_id,id,key,mode,coordinator_epoch,status)
        VALUES('upgrade-tenant','upgrade-project','upgrade','team','old-epoch','active');
        INSERT INTO awr_team.work_items(tenant_id,project_id,id,external_key) VALUES('upgrade-tenant','upgrade-project','legacy-work','legacy-work');
        INSERT INTO awr_team.completion_receipts(tenant_id,project_id,id,work_id,scope_id,contract_hash,result_digest,
            dependency_binding_hash,evidence_bundle_hash,policy,approved_by_json,independence_kind)
        VALUES('upgrade-tenant','upgrade-project','legacy-receipt','legacy-work','main','old-contract','old-result',
            'old-dependencies','old-bundle','ordinary_confirm','{}','unspecified');").await.unwrap();
    let original: Value = admin
        .query_one(
            "SELECT to_jsonb(c) FROM awr_team.completion_receipts c",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let ddl = include_str!("../migrations/20261007000048_simulated_member_completion.sql");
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
    let row = admin
        .query_one(
            "SELECT (SELECT version FROM awr_team.schema_state),
        to_regprocedure('awr_team.keep_simulated_completion_basis()')::text,
        to_regclass('awr_team.completion_simulated_decision_once')::text",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(row.get::<_, i32>(0), 47);
    assert!(row.get::<_, Option<String>>(1).is_none());
    assert!(row.get::<_, Option<String>>(2).is_none());
    migrate(&admin).await.unwrap();
    check_schema(&admin).await.unwrap();
    migrate(&admin).await.unwrap();
    let preserved: Value = admin
        .query_one(
            "SELECT to_jsonb(c) FROM awr_team.completion_receipts c",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(preserved, original);
    assert!(admin.batch_execute("UPDATE awr_team.completion_receipts SET independence_kind='simulated_member_independent',
        policy='caller_managed_execution_and_simulated_member_review'").await.is_err());
}

#[tokio::test]
async fn schema46_member_origins_upgrade_is_atomic_and_never_backfills_legacy_records() {
    let (_g, admin, _) = common::historical_team_schema(46).await;
    admin.batch_execute("INSERT INTO awr_team.tenants(id,name,status) VALUES('upgrade-tenant','Upgrade','active');
        INSERT INTO awr_team.projects(tenant_id,id,key,mode,coordinator_epoch,status)
        VALUES('upgrade-tenant','upgrade-project','upgrade','team','old-epoch','active');
        INSERT INTO awr_team.work_items(tenant_id,project_id,id,external_key) VALUES('upgrade-tenant','upgrade-project','legacy-work','legacy-work');
        INSERT INTO awr_team.executions(tenant_id,project_id,id,work_id,fence,contract_hash,executor_actor_id,state)
        VALUES('upgrade-tenant','upgrade-project','legacy-run','legacy-work',1,'old-contract','old-executor','unknown');
        INSERT INTO awr_team.evidence(tenant_id,project_id,id,work_id,contract_hash,evidence_kind,trust_basis,digest,payload_json,created_by)
        VALUES('upgrade-tenant','upgrade-project','legacy-evidence','legacy-work','old-contract','report','caller_asserted','old-digest','{}','old-executor');
        INSERT INTO awr_team.review_rounds(tenant_id,project_id,id,work_id,round_index,bundle_hash,contract_hash,author_actor_id,state,evidence_id)
        VALUES('upgrade-tenant','upgrade-project','legacy-round','legacy-work',1,'old-digest','old-contract','old-executor','approved','legacy-evidence');
        INSERT INTO awr_team.review_decisions(tenant_id,project_id,id,review_round_id,work_id,bundle_hash,reviewer_actor_id,decision,reason)
        VALUES('upgrade-tenant','upgrade-project','legacy-decision','legacy-round','legacy-work','old-digest','old-reviewer','approve','Legacy review');").await.unwrap();
    let tables = [
        ("executions", "executor_origin_json"),
        ("evidence", "member_origins_json"),
        ("review_rounds", "member_origins_json"),
        ("review_decisions", "member_review_basis_json"),
    ];
    let mut originals = vec![];
    for (table, _) in tables {
        let row: Value = admin
            .query_one(&format!("SELECT to_jsonb(t) FROM awr_team.{table} t"), &[])
            .await
            .unwrap()
            .get(0);
        originals.push(row);
    }
    let ddl = include_str!("../migrations/20261007000047_simulated_member_review.sql");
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
    let row=admin.query_one("SELECT (SELECT version FROM awr_team.schema_state),
        (SELECT count(*) FROM information_schema.columns WHERE table_schema='awr_team' AND column_name='executor_origin_json'),
        to_regprocedure('awr_team.valid_member_origin(jsonb)')::text",&[]).await.unwrap();
    assert_eq!(row.get::<_, i32>(0), 46);
    assert_eq!(row.get::<_, i64>(1), 0);
    assert!(row.get::<_, Option<String>>(2).is_none());
    migrate(&admin).await.unwrap();
    check_schema(&admin).await.unwrap();
    migrate(&admin).await.unwrap();
    for ((table, column), original) in tables.into_iter().zip(originals) {
        let mut row: Value = admin
            .query_one(&format!("SELECT to_jsonb(t) FROM awr_team.{table} t"), &[])
            .await
            .unwrap()
            .get(0);
        assert_eq!(
            row.as_object_mut().unwrap().remove(column),
            Some(Value::Null)
        );
        // A column a later migration adds stays empty on a legacy record: it is no part of it.
        let known = original.as_object().unwrap();
        let later: Vec<String> = row
            .as_object()
            .unwrap()
            .keys()
            .filter(|key| !known.contains_key(*key))
            .cloned()
            .collect();
        for key in later {
            let expected = if table == "evidence" && key == "status" {
                // Schema v74 adds status NOT NULL DEFAULT 'active' for evidence revocation.
                Some(json!("active"))
            } else {
                Some(Value::Null)
            };
            assert_eq!(
                row.as_object_mut().unwrap().remove(&key),
                expected,
                "{table}.{key}"
            );
        }
        assert_eq!(row, original);
        assert!(
            admin
                .batch_execute(&format!("UPDATE awr_team.{table} SET {column}='{{}}'"))
                .await
                .is_err()
        );
    }
    assert!(admin.batch_execute("UPDATE awr_team.review_decisions SET independence_kind='simulated_member_independent',
        approval_basis='simulated_member_independent_review',reviewer_client_id='legacy-client'").await.is_err());
    for value in [
        json!({}),
        json!({"codec":"awr-member-origin-v1"}),
        json!({"codec":"awr-member-origin-v1","caller_identity":"forged"}),
    ] {
        let accepted: bool = admin
            .query_one("SELECT awr_team.valid_member_origin($1)", &[&value])
            .await
            .unwrap()
            .get(0);
        assert!(!accepted);
    }
}

#[tokio::test]
async fn schema45_integration_upgrade_is_atomic_and_preserves_delivery_records() {
    let (_g, admin, _) = common::historical_team_schema(45).await;
    admin.batch_execute("INSERT INTO awr_team.tenants(id,name,status) VALUES('upgrade-tenant','Upgrade','active');
        INSERT INTO awr_team.projects(tenant_id,id,key,mode,coordinator_epoch,status)
        VALUES('upgrade-tenant','upgrade-project','upgrade','team','old-epoch','active');
        INSERT INTO awr_team.work_items(tenant_id,project_id,id,external_key) VALUES('upgrade-tenant','upgrade-project','legacy-work','legacy-work');
        INSERT INTO awr_team.delivery_candidates(tenant_id,project_id,binding_digest,work_id,candidate_id,candidate_version,body_json)
        VALUES('upgrade-tenant','upgrade-project',repeat('a',64),'legacy-work','legacy-candidate','1','{\"legacy_fixture\":true}')").await.unwrap();
    let original: Value = admin
        .query_one(
            "SELECT to_jsonb(c) FROM awr_team.delivery_candidates c",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let ddl = include_str!("../migrations/20261006000046_delivery_integration.sql");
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
    let before=admin.query_one("SELECT (SELECT version FROM awr_team.schema_state),to_regclass('awr_team.delivery_integration_intents')::text,
        to_regclass('awr_team.delivery_integration_target_guards')::text",&[]).await.unwrap();
    assert_eq!(before.get::<_, i32>(0), 45);
    assert!(before.get::<_, Option<String>>(1).is_none());
    assert!(before.get::<_, Option<String>>(2).is_none());
    migrate(&admin).await.unwrap();
    check_schema(&admin).await.unwrap();
    migrate(&admin).await.unwrap();
    let after = admin
        .query_one(
            "SELECT (SELECT version FROM awr_team.schema_state),
        (SELECT count(*) FROM awr_team.delivery_integration_intents),
        (SELECT count(*) FROM awr_team.delivery_integration_target_guards)",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(after.get::<_, i32>(0), EXPECTED_SCHEMA_VERSION);
    assert_eq!(after.get::<_, i64>(1), 0);
    assert_eq!(after.get::<_, i64>(2), 0);
    let preserved: Value = admin
        .query_one(
            "SELECT to_jsonb(c) FROM awr_team.delivery_candidates c",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(preserved, original);
}

#[tokio::test]
async fn schema43_source_publication_upgrade_is_atomic_and_leaves_legacy_receipts_unbound() {
    let (_g, admin, _) = common::historical_team_schema(43).await;
    admin.batch_execute("INSERT INTO awr_team.tenants(id,name,status) VALUES('upgrade-tenant','Upgrade','active');
        INSERT INTO awr_team.projects(tenant_id,id,key,mode,coordinator_epoch,status)
        VALUES('upgrade-tenant','upgrade-project','upgrade','team','old-epoch','active');
        INSERT INTO awr_team.work_items(tenant_id,project_id,id,external_key)
        VALUES('upgrade-tenant','upgrade-project','legacy-work','legacy-work');
        INSERT INTO awr_team.completion_receipts(tenant_id,project_id,id,work_id,scope_id,contract_hash,result_digest,
            dependency_binding_hash,evidence_bundle_hash,policy,approved_by_json)
        VALUES('upgrade-tenant','upgrade-project','legacy-completion','legacy-work','main','old-contract','old-result',
            'old-dependencies','old-evidence','review','[]')").await.unwrap();
    let before: Value = admin
        .query_one(
            "SELECT to_jsonb(c) FROM awr_team.completion_receipts c",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let ddl = include_str!("../migrations/20261006000044_delivery_source_publisher.sql");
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
    let rolled_back = admin
        .query_one(
            "SELECT (SELECT version FROM awr_team.schema_state),
        to_regclass('awr_team.delivery_source_publications')::text,
        (SELECT count(*) FROM information_schema.columns WHERE table_schema='awr_team'
          AND table_name='completion_receipts' AND column_name='delivery_candidate_digest')",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(rolled_back.get::<_, i32>(0), 43);
    assert!(rolled_back.get::<_, Option<String>>(1).is_none());
    assert_eq!(rolled_back.get::<_, i64>(2), 0);
    let unchanged: Value = admin
        .query_one(
            "SELECT to_jsonb(c) FROM awr_team.completion_receipts c",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(unchanged, before);
    migrate(&admin).await.unwrap();
    check_schema(&admin).await.unwrap();
    let after: Value = admin
        .query_one(
            "SELECT to_jsonb(c) FROM awr_team.completion_receipts c",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let mut preserved = after.clone();
    assert!(preserved["delivery_candidate_digest"].is_null());
    preserved
        .as_object_mut()
        .unwrap()
        .remove("delivery_candidate_digest");
    assert_eq!(preserved, before);
    let empty = admin
        .query_one(
            "SELECT (SELECT count(*) FROM awr_team.delivery_source_cursors),
        (SELECT count(*) FROM awr_team.delivery_source_publications)",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(empty.get::<_, i64>(0), 0);
    assert_eq!(empty.get::<_, i64>(1), 0);
    migrate(&admin).await.unwrap();
    let repeated: Value = admin
        .query_one(
            "SELECT to_jsonb(c) FROM awr_team.completion_receipts c",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(repeated, after);
}

#[tokio::test]
async fn schema42_delivery_upgrade_is_atomic_preserves_legacy_rows_and_rejects_other_versions() {
    let (_g, admin, _) = common::historical_team_schema(42).await;
    assert!(matches!(
        check_schema(&admin).await,
        Err(awr_team_pg::PgError::SchemaIncompatible(_))
    ));
    admin.batch_execute("INSERT INTO awr_team.tenants(id,name,status) VALUES('upgrade-tenant','Upgrade','active');
        INSERT INTO awr_team.projects(tenant_id,id,key,mode,coordinator_epoch,status)
        VALUES('upgrade-tenant','upgrade-project','upgrade','team','old-epoch','active');
        INSERT INTO awr_team.work_items(tenant_id,project_id,id,external_key)
        VALUES('upgrade-tenant','upgrade-project','legacy-work','legacy-work')").await.unwrap();
    let before: Value = admin
        .query_one("SELECT to_jsonb(w) FROM awr_team.work_items w", &[])
        .await
        .unwrap()
        .get(0);
    let ddl = include_str!("../migrations/20261006000043_delivery_sync.sql");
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
        42
    );
    assert!(
        admin
            .query_one(
                "SELECT to_regclass('awr_team.delivery_connectors')::text",
                &[]
            )
            .await
            .unwrap()
            .get::<_, Option<String>>(0)
            .is_none()
    );
    migrate(&admin).await.unwrap();
    check_schema(&admin).await.unwrap();
    let after: Value = admin
        .query_one("SELECT to_jsonb(w) FROM awr_team.work_items w", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(after, before);
    assert_eq!(
        admin
            .query_one("SELECT count(*) FROM awr_team.delivery_candidates", &[])
            .await
            .unwrap()
            .get::<_, i64>(0),
        0
    );
    assert_eq!(
        admin
            .query_one("SELECT count(*) FROM awr_team.delivery_inbox", &[])
            .await
            .unwrap()
            .get::<_, i64>(0),
        0
    );
    migrate(&admin).await.unwrap();
    admin
        .execute(
            "UPDATE awr_team.schema_state SET version=$1",
            &[&(EXPECTED_SCHEMA_VERSION + 1)],
        )
        .await
        .unwrap();
    assert!(matches!(
        check_schema(&admin).await,
        Err(awr_team_pg::PgError::SchemaIncompatible(_))
    ));
    assert!(matches!(
        migrate(&admin).await,
        Err(awr_team_pg::PgError::SchemaIncompatible(_))
    ));
}

#[tokio::test]
async fn schema41_recovery_upgrade_does_not_infer_old_causes_and_rolls_back_atomically() {
    let (_g, admin, _) = common::historical_team_schema(41).await;
    admin.batch_execute("INSERT INTO awr_team.tenants(id,name,status) VALUES('upgrade-tenant','Upgrade','active');
        INSERT INTO awr_team.projects(tenant_id,id,key,mode,coordinator_epoch,status)
        VALUES('upgrade-tenant','upgrade-project','upgrade','team','old-epoch','active');
        INSERT INTO awr_team.work_items(tenant_id,project_id,id,external_key)
        VALUES('upgrade-tenant','upgrade-project','legacy-work','legacy-work');
        INSERT INTO awr_team.work_scopes(tenant_id,project_id,id,name,status)
        VALUES('upgrade-tenant','upgrade-project','main','Main','active');
        INSERT INTO awr_team.work_runtime(tenant_id,project_id,scope_id,work_id,state,recovery_blocked)
        VALUES('upgrade-tenant','upgrade-project','main','legacy-work','in_progress',true)").await.unwrap();
    let before: Value = admin
        .query_one("SELECT to_jsonb(w) FROM awr_team.work_runtime w", &[])
        .await
        .unwrap()
        .get(0);
    let ddl = include_str!("../migrations/20261005000042_execution_recovery_cause.sql");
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
        41
    );
    let unchanged: Value = admin
        .query_one("SELECT to_jsonb(w) FROM awr_team.work_runtime w", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(unchanged, before);
    migrate(&admin).await.unwrap();
    check_schema(&admin).await.unwrap();
    let after: Value = admin
        .query_one("SELECT to_jsonb(w) FROM awr_team.work_runtime w", &[])
        .await
        .unwrap()
        .get(0);
    let mut preserved = after.clone();
    for field in ["recovery_execution_id", "recovery_receipt_id"] {
        assert!(preserved[field].is_null());
        preserved.as_object_mut().unwrap().remove(field);
    }
    assert_eq!(preserved, before);
    migrate(&admin).await.unwrap();
    let repeated: Value = admin
        .query_one("SELECT to_jsonb(w) FROM awr_team.work_runtime w", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(repeated, after);
    assert!(admin.batch_execute("UPDATE awr_team.work_runtime SET recovery_execution_id='unbound' WHERE work_id='legacy-work'").await.is_err());
}

#[tokio::test]
async fn schema40_upgrade_preserves_legacy_provenance_and_is_atomic_and_repeatable() {
    let (_g, admin, _) = common::historical_team_schema(40).await;
    admin.batch_execute("INSERT INTO awr_team.tenants(id,name,status) VALUES('upgrade-tenant','Upgrade','active');
        INSERT INTO awr_team.projects(tenant_id,id,key,mode,coordinator_epoch,status)
        VALUES('upgrade-tenant','upgrade-project','upgrade','team','old-epoch','active');
        INSERT INTO awr_team.work_items(tenant_id,project_id,id,external_key)
        VALUES('upgrade-tenant','upgrade-project','legacy-work','legacy-work');
        INSERT INTO awr_team.executions(tenant_id,project_id,id,work_id,fence,contract_hash,executor_actor_id,state)
        VALUES('upgrade-tenant','upgrade-project','legacy-run','legacy-work',9,'old-contract','old-executor','unknown')").await.unwrap();
    let before: Value = admin
        .query_one(
            "SELECT to_jsonb(e) FROM awr_team.executions e WHERE id='legacy-run'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let ddl = include_str!("../migrations/20261005000041_execution_settlement.sql");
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
    let row=admin.query_one("SELECT (SELECT version FROM awr_team.schema_state),
        (SELECT count(*) FROM information_schema.columns WHERE table_schema='awr_team' AND table_name='executions' AND column_name='settlement_policy_json')",&[]).await.unwrap();
    assert_eq!(row.get::<_, i32>(0), 40);
    assert_eq!(row.get::<_, i64>(1), 0);
    let unchanged: Value = admin
        .query_one(
            "SELECT to_jsonb(e) FROM awr_team.executions e WHERE id='legacy-run'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(before, unchanged);
    migrate(&admin).await.unwrap();
    check_schema(&admin).await.unwrap();
    let after: Value = admin
        .query_one(
            "SELECT to_jsonb(e) FROM awr_team.executions e WHERE id='legacy-run'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let mut preserved = after.clone();
    for field in [
        "settlement_policy_json",
        "admission_mode",
        "admission_lease_version",
        "executor_origin_json",
    ] {
        assert!(preserved[field].is_null());
        preserved.as_object_mut().unwrap().remove(field);
    }
    for field in ["terminal_reported", "workspace_effects_settled"] {
        assert_eq!(preserved[field], false);
        preserved.as_object_mut().unwrap().remove(field);
    }
    assert_eq!(preserved, before);
    migrate(&admin).await.unwrap();
    let repeated: Value = admin
        .query_one(
            "SELECT to_jsonb(e) FROM awr_team.executions e WHERE id='legacy-run'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(repeated, after);
    for policy in [
        json!({}),
        json!({"mode":"independent_workspace_v1"}),
        json!({"mode":"independent_workspace_v1","workspace_id":"../unsafe"}),
        json!({"mode":"independent_workspace_v1","workspace_id":"clone-a","trusted_executor":true}),
        Value::Null,
    ] {
        assert!(admin.execute("UPDATE awr_team.executions SET settlement_policy_json=$1 WHERE id='legacy-run'",&[&policy]).await.is_err());
    }
    assert!(admin.batch_execute("UPDATE awr_team.executions SET workspace_effects_settled=true WHERE id='legacy-run'").await.is_err());
    assert!(admin.batch_execute("UPDATE awr_team.executions SET admission_mode='caller_managed' WHERE id='legacy-run'").await.is_err());
}

#[tokio::test]
async fn planning_upgrade_preserves_prior_policy_without_inventing_an_editor() {
    let (_guard, admin, _) = common::historical_team_schema(77).await;
    admin.batch_execute(r#"
        INSERT INTO awr_team.tenants(id,name,status) VALUES ('t','Team','active');
        INSERT INTO awr_team.projects(tenant_id,id,key,mode,coordinator_epoch,status)
            VALUES ('t','p','project','team','e','active');
        INSERT INTO awr_team.planning_candidates(
            tenant_id,project_id,id,author_person_id,author_actor_id,author_client_id,
            baseline_digest,baseline_epoch,draft_revision,candidate_digest,state,
            changes_json,self_approve_policy_json,delivery_completion_policy)
        VALUES ('t','p','draft','member','author','client','base','e',1,'digest','drafting',
            '[]','{"allow_self_approve_ordinary":true,"delivery_completion_policy":"independent_review"}',
            'independent_review');
        INSERT INTO awr_team.planning_candidate_history(
            tenant_id,project_id,candidate_id,draft_revision,candidate_digest,changes_json,actor_id,client_id)
        VALUES ('t','p','draft',1,'digest','[]','author','client');
    "#).await.unwrap();
    migrate(&admin).await.unwrap();
    migrate(&admin).await.unwrap();
    check_schema(&admin).await.unwrap();
    let row = admin
        .query_one(
            "SELECT c.requested_allow_self_approve_ordinary, h.editor_person_id, h.actor_id,
                c.self_approve_policy_json, h.candidate_digest
         FROM awr_team.planning_candidates c JOIN awr_team.planning_candidate_history h
           ON (c.tenant_id,c.project_id,c.id)=(h.tenant_id,h.project_id,h.candidate_id)",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(row.get::<_, Option<bool>>(0), None);
    assert_eq!(row.get::<_, Option<String>>(1), None);
    assert_eq!(row.get::<_, &str>(2), "author");
    assert_eq!(row.get::<_, Value>(3)["allow_self_approve_ordinary"], true);
    assert_eq!(row.get::<_, &str>(4), "digest");
}
