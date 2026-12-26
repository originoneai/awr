#![cfg(feature = "pg-tests")]

mod common;
#[path = "fixtures/workstream_access.rs"]
mod fixture;

use awr_team_pg::{
    BootstrapProjectRequest, PgError, SourceStore, SyncPersonalRequest, WorkstreamReadStore,
};
use fixture::{A, TENANT, setup};
use serde_json::{Value, json};
use std::{fs, path::PathBuf};

struct Sources(PathBuf);

impl Drop for Sources {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

async fn create_project(store: &WorkstreamReadStore) -> (String, Sources) {
    let path = std::env::temp_dir().join(format!("awr-replay-{}", common::nonce(0)));
    fs::create_dir(&path).unwrap();
    let sources = Sources(path);
    let created = store
        .project_registry()
        .create_project_with_source_dir(
            TENANT,
            A,
            &serde_json::from_value(json!({
                "protocol_version": 1, "key": "billing", "title": "Billing"
            }))
            .unwrap(),
            Some(&sources.0),
        )
        .await
        .unwrap();
    (created.project.project_id, sources)
}

fn bundle(id: &str, status: &str) -> Value {
    json!({
        "protocol_version": 1, "request_id": id,
        "works": [{"key": "rates", "title": "Confirm rates", "personal_status": status}]
    })
}

#[tokio::test]
async fn sync_without_a_source_ledger_keeps_team_contract_rules() {
    let (_guard, admin, _db, store) = setup().await;
    // The existing project was activated from a workstream bundle, without YAML.
    let mut request: SyncPersonalRequest =
        serde_json::from_value(bundle("rates", "ready")).unwrap();
    request.works[0].key = "a".into();
    let receipt = store
        .source()
        .sync_personal_ledger(TENANT, fixture::PROJECT, A, &request, None)
        .await
        .unwrap();
    let row = admin
        .query_one(
            "SELECT contract_json->'hard_rules' FROM awr_team.work_contracts
             WHERE tenant_id=$1 AND project_id=$2 AND snapshot_id=$3 AND work_id='a'",
            &[&TENANT, &fixture::PROJECT, &receipt.snapshot_id],
        )
        .await
        .unwrap();
    assert_eq!(row.get::<_, Value>(0), json!(["preserve compatibility"]));
}

#[tokio::test]
async fn historical_personal_retries_leave_newer_team_state_and_ledger_intact() {
    let (_guard, admin, db, store) = setup().await;
    let (project, sources) = create_project(&store).await;
    let ledger = sources.0.join(TENANT).join(&project).join("ledger.yaml");
    // Bootstrap and sync have independent request namespaces.
    let mut bootstrap: BootstrapProjectRequest =
        serde_json::from_value(bundle("first", "planned")).unwrap();
    let mut first: SyncPersonalRequest = serde_json::from_value(bundle("first", "ready")).unwrap();
    let mut second: SyncPersonalRequest =
        serde_json::from_value(bundle("second", "blocked")).unwrap();
    second.works[0].title = "Confirm revised rates".into();
    let mut initial = store
        .source()
        .bootstrap_initial_ledger(TENANT, &project, A, &bootstrap, None)
        .await
        .unwrap();
    let mut ready = store
        .source()
        .sync_personal_ledger(TENANT, &project, A, &first, None)
        .await
        .unwrap();
    let blocked = store
        .source()
        .sync_personal_ledger(TENANT, &project, A, &second, None)
        .await
        .unwrap();
    assert!(!initial.replayed && !ready.replayed && !blocked.replayed);
    let before = fs::read(&ledger).unwrap();

    // A fresh pool must recover the original receipt without activating its snapshot.
    let source = SourceStore::from_config(common::with_app_role(&common::test_config(), &db));
    ready.replayed = true;
    assert_eq!(
        source
            .sync_personal_ledger(TENANT, &project, A, &first, None)
            .await
            .unwrap(),
        ready
    );
    initial.replayed = true;
    assert_eq!(
        source
            .bootstrap_initial_ledger(TENANT, &project, A, &bootstrap, None)
            .await
            .unwrap(),
        initial
    );
    first.works[0].personal_status = "planned".into();
    bootstrap.works[0].title = "Different proposal".into();
    assert!(matches!(
        source
            .sync_personal_ledger(TENANT, &project, A, &first, None)
            .await,
        Err(PgError::IdempotencyConflict)
    ));
    assert!(matches!(
        source
            .bootstrap_initial_ledger(TENANT, &project, A, &bootstrap, None)
            .await,
        Err(PgError::IdempotencyConflict)
    ));

    let current = admin.query_one(
        "SELECT p.active_snapshot_id, p.project_revision::text, p.authority_epoch::text, r.state,
                (SELECT count(*) FROM awr_team.source_snapshots WHERE tenant_id=$1 AND project_id=$2),
                (SELECT count(*) FROM awr_team.events WHERE tenant_id=$1 AND project_id=$2 AND event_type='source.activated')
           FROM awr_team.projects p JOIN awr_team.work_runtime r
             ON p.tenant_id=r.tenant_id AND p.id=r.project_id
          WHERE p.tenant_id=$1 AND p.id=$2 AND r.work_id='rates'",
        &[&TENANT, &project],
    ).await.unwrap();
    assert_eq!(current.get::<_, String>(0), blocked.snapshot_id);
    assert_eq!(current.get::<_, String>(1), blocked.project_revision);
    assert_eq!(current.get::<_, String>(2), blocked.authority_epoch);
    assert_eq!(current.get::<_, String>(3), "blocked");
    assert_eq!(current.get::<_, i64>(4), 4);
    assert_eq!(current.get::<_, i64>(5), 3);
    assert_eq!(fs::read(ledger).unwrap(), before);

    // Replaying a committed request still requires current project access.
    admin
        .execute(
            "UPDATE awr_team.credentials SET revoked_at=clock_timestamp()
             WHERE tenant_id=$1 AND id='reader-a'",
            &[&TENANT],
        )
        .await
        .unwrap();
    assert!(matches!(
        source
            .sync_personal_ledger(TENANT, &project, A, &second, None)
            .await,
        Err(PgError::Forbidden)
    ));
}

#[tokio::test]
async fn legacy_duplicate_request_ids_resolve_to_the_first_activation() {
    let (_guard, admin, _db, store) = setup().await;
    let (project, _sources) = create_project(&store).await;
    let source = store.source();
    let first = serde_json::from_value(bundle("first", "ready")).unwrap();
    let mut receipt = source
        .sync_personal_ledger(TENANT, &project, A, &first, None)
        .await
        .unwrap();
    for (id, state) in [("second", "blocked"), ("duplicate", "ready")] {
        let request = serde_json::from_value(bundle(id, state)).unwrap();
        source
            .sync_personal_ledger(TENANT, &project, A, &request, None)
            .await
            .unwrap();
    }
    // Reconstruct the pre-fix history where a retry activated a second snapshot.
    let changed = admin.execute(
        "WITH duplicate AS (
             UPDATE awr_team.events SET payload_json=payload_json || '{\"sync_request_id\":\"first\"}'::jsonb
             WHERE tenant_id=$1 AND project_id=$2 AND payload_json->>'sync_request_id'='duplicate'
             RETURNING payload_json->>'snapshot_id' AS snapshot_id
         )
         UPDATE awr_team.source_snapshots SET source_ref_json=
             jsonb_set(source_ref_json, '{sync_receipt,request_id}', '\"first\"')
             || jsonb_build_object('sync_request_id','first','sync_payload_digest',$3::text)
         WHERE tenant_id=$1 AND project_id=$2 AND id=(SELECT snapshot_id FROM duplicate)",
        &[&TENANT, &project, &first.payload_digest().unwrap()],
    ).await.unwrap();
    assert_eq!(changed, 1);
    receipt.replayed = true;
    assert_eq!(
        source
            .sync_personal_ledger(TENANT, &project, A, &first, None)
            .await
            .unwrap(),
        receipt
    );
}

#[tokio::test]
async fn concurrent_personal_syncs_commit_each_request_id_once() {
    let (_guard, _admin, _db, store) = setup().await;
    let (project, _sources) = create_project(&store).await;
    let source = store.source();
    let request: SyncPersonalRequest = serde_json::from_value(bundle("first", "ready")).unwrap();
    let (a, b) = tokio::join!(
        source.sync_personal_ledger(TENANT, &project, A, &request, None),
        source.sync_personal_ledger(TENANT, &project, A, &request, None),
    );
    let (mut a, b) = (a.unwrap(), b.unwrap());
    assert_ne!(a.replayed, b.replayed);
    a.replayed = b.replayed;
    assert_eq!(a, b);

    let one = serde_json::from_value(bundle("second", "blocked")).unwrap();
    let two = serde_json::from_value(bundle("second", "in_progress")).unwrap();
    let contenders = tokio::join!(
        source.sync_personal_ledger(TENANT, &project, A, &one, None),
        source.sync_personal_ledger(TENANT, &project, A, &two, None),
    );
    assert!(matches!(
        contenders,
        (Ok(_), Err(PgError::IdempotencyConflict)) | (Err(PgError::IdempotencyConflict), Ok(_))
    ));
}
