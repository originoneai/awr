use awr_store::{
    CreatePersonalLessonRequest, PersonalLessonDependencies, PersonalLessonDocumentDep,
    PersonalLessonError, PersonalLessonScope, PersonalLessonStatus, PersonalLessonStore,
    SCHEMA_VERSION, Store,
};
use std::path::PathBuf;

fn sample_request(project_id: &str, work_id: &str) -> CreatePersonalLessonRequest {
    CreatePersonalLessonRequest {
        project_id: project_id.into(),
        work_id: work_id.into(),
        title: "Keep retry keys stable across reconnects".into(),
        original_words: "Reuse the original idempotency key after a timeout.".into(),
        when_to_use: "When a write request timed out before receiving a response".into(),
        not_applicable: "When submitting a brand-new user intent".into(),
        observed_result: "Zero duplicate mutations during reconnect storm".into(),
        scope: PersonalLessonScope {
            path_prefixes: vec!["src/client".into()],
            task_tags: vec!["retry".into(), "idempotency".into()],
        },
        dependencies: PersonalLessonDependencies {
            documents: vec![PersonalLessonDocumentDep {
                path: "docs/retry-contract.md".into(),
                sha256: "a".repeat(64),
            }],
            decision_ids: vec!["dec-retry-1".into()],
        },
    }
}

fn temp_db_path(label: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "awr-personal-lessons-{label}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("state.db")
}

#[test]
fn personal_drafts_are_private_by_default_and_require_explicit_share_authorization() {
    let mut store = PersonalLessonStore::open_in_memory().unwrap();
    let req = sample_request("proj-1", "W-1");

    // Draft starts strictly private (`share_authorized = false`).
    let draft = store.create_draft(&req).unwrap();
    assert_eq!(draft.status, PersonalLessonStatus::Draft);
    assert!(!draft.share_authorized);
    assert_eq!(draft.share_authorized_by, None);
    assert_eq!(draft.share_authorized_at, None);
    assert_eq!(draft.version, 1);

    // Preparing upload without explicit share authorization is refused.
    assert_eq!(
        store.prepare_upload("proj-1", &draft.lesson_id),
        Err(PersonalLessonError::ShareAuthorizationRequired {
            lesson_id: draft.lesson_id.clone()
        })
    );

    // Authorizing share on an unconfirmed draft is also refused.
    assert_eq!(
        store.authorize_share("proj-1", &draft.lesson_id, "member-local"),
        Err(PersonalLessonError::LessonNotConfirmed {
            lesson_id: draft.lesson_id.clone()
        })
    );

    // Local confirmation keeps the lesson private until share is explicitly authorized.
    let confirmed = store.confirm("proj-1", &draft.lesson_id, None).unwrap();
    assert_eq!(confirmed.status, PersonalLessonStatus::Confirmed);
    assert!(!confirmed.share_authorized);
    assert_eq!(confirmed.version, 2);
    assert_eq!(
        store.prepare_upload("proj-1", &draft.lesson_id),
        Err(PersonalLessonError::ShareAuthorizationRequired {
            lesson_id: draft.lesson_id.clone()
        })
    );

    // Explicit share authorization unlocks upload payload preparation.
    let authorized = store
        .authorize_share("proj-1", &draft.lesson_id, "member-local")
        .unwrap();
    assert!(authorized.share_authorized);
    assert_eq!(
        authorized.share_authorized_by.as_deref(),
        Some("member-local")
    );
    assert!(authorized.share_authorized_at.is_some());

    let upload = store.prepare_upload("proj-1", &draft.lesson_id).unwrap();
    assert_eq!(upload.lesson_id, draft.lesson_id);
    assert_eq!(upload.version, 2);
    assert_eq!(upload.share_authorized_by, "member-local");
    assert_eq!(upload.content["title"], req.title);
    assert_eq!(upload.content["original_words"], req.original_words);

    // Updating wording via confirm resets share_authorized so new text cannot upload implicitly.
    let mut edited = req.clone();
    edited.when_to_use = "When an HTTP 504 occurs on an idempotent write".into();
    let reconfirmed = store
        .confirm("proj-1", &draft.lesson_id, Some(&edited))
        .unwrap();
    assert_eq!(reconfirmed.version, 3);
    assert!(!reconfirmed.share_authorized);
    assert_eq!(
        store.prepare_upload("proj-1", &draft.lesson_id),
        Err(PersonalLessonError::ShareAuthorizationRequired {
            lesson_id: draft.lesson_id.clone()
        })
    );

    // Re-authorize then revoke share authorization -> upload refused again.
    store
        .authorize_share("proj-1", &draft.lesson_id, "member-local")
        .unwrap();
    let deauthorized = store
        .revoke_share_authorization("proj-1", &draft.lesson_id)
        .unwrap();
    assert!(!deauthorized.share_authorized);
    assert_eq!(
        store.prepare_upload("proj-1", &draft.lesson_id),
        Err(PersonalLessonError::ShareAuthorizationRequired {
            lesson_id: draft.lesson_id.clone()
        })
    );

    // Local revocation is terminal, clears share authorization, and excludes from default list.
    let revoked = store
        .revoke("proj-1", &draft.lesson_id, Some("Superseded by v2 spec"))
        .unwrap();
    assert_eq!(revoked.status, PersonalLessonStatus::Revoked);
    assert!(!revoked.share_authorized);
    assert_eq!(
        revoked.revocation_reason.as_deref(),
        Some("Superseded by v2 spec")
    );
    assert_eq!(
        store.prepare_upload("proj-1", &draft.lesson_id),
        Err(PersonalLessonError::LessonRevoked {
            lesson_id: draft.lesson_id.clone()
        })
    );
    assert_eq!(
        store.authorize_share("proj-1", &draft.lesson_id, "member-local"),
        Err(PersonalLessonError::LessonRevoked {
            lesson_id: draft.lesson_id.clone()
        })
    );
    assert_eq!(
        store.confirm("proj-1", &draft.lesson_id, None),
        Err(PersonalLessonError::LessonRevoked {
            lesson_id: draft.lesson_id.clone()
        })
    );
    assert!(store.list("proj-1", false).unwrap().is_empty());
    assert_eq!(store.list("proj-1", true).unwrap().len(), 1);
}

#[test]
fn personal_lessons_preserve_sqlite_schema_v14_and_doctor_integrity() {
    let db_path = temp_db_path("schema14");
    let mut store = Store::open(&db_path).unwrap();
    let req = sample_request("proj-local", "W-10");

    // Read-only helper works before table exists without mutating schema.
    assert!(
        store
            .list_confirmed_personal_lessons_if_present("proj-local")
            .unwrap()
            .is_empty()
    );

    let created = store.create_personal_lesson_draft(&req).unwrap();
    assert_eq!(
        store.prepare_personal_lesson_upload("proj-local", &created.lesson_id),
        Err(PersonalLessonError::ShareAuthorizationRequired {
            lesson_id: created.lesson_id.clone()
        })
    );
    store
        .confirm_personal_lesson("proj-local", &created.lesson_id, None)
        .unwrap();
    store
        .authorize_personal_lesson_share("proj-local", &created.lesson_id, "local-user")
        .unwrap();
    let upload = store
        .prepare_personal_lesson_upload("proj-local", &created.lesson_id)
        .unwrap();
    assert_eq!(upload.lesson_id, created.lesson_id);

    // Schema version stays strictly 14 and doctor reports zero schema issues.
    let report = store.doctor().unwrap();
    assert!(report.ok, "doctor failed: {report:?}");
    assert_eq!(report.schema_version, SCHEMA_VERSION);
    assert_eq!(report.schema_version, 14);
    assert!(
        report.schema_issues.is_empty(),
        "{:?}",
        report.schema_issues
    );
    assert_eq!(report.foreign_key_violations, 0);
    drop(store);

    // Both open_readonly and open_existing accept the v14 database with the additive table.
    let ro = Store::open_readonly(&db_path).unwrap();
    let confirmed = ro
        .list_confirmed_personal_lessons_if_present("proj-local")
        .unwrap();
    assert_eq!(confirmed.len(), 1);
    assert_eq!(confirmed[0].lesson_id, created.lesson_id);
    drop(ro);

    let mut rw = Store::open_existing(&db_path).unwrap();
    rw.revoke_personal_lesson("proj-local", &created.lesson_id, Some("Retired"))
        .unwrap();
    assert!(
        rw.list_confirmed_personal_lessons_if_present("proj-local")
            .unwrap()
            .is_empty()
    );

    let _ = std::fs::remove_dir_all(db_path.parent().unwrap());
}

#[test]
fn personal_lessons_reject_invalid_inputs_and_isolate_projects() {
    let mut store = PersonalLessonStore::open_in_memory().unwrap();

    let mut bad_scope = sample_request("proj-a", "W-1");
    bad_scope.scope.path_prefixes.clear();
    bad_scope.scope.task_tags.clear();
    assert!(matches!(
        store.create_draft(&bad_scope),
        Err(PersonalLessonError::InvalidInput(_))
    ));

    let mut bad_path = sample_request("proj-a", "W-1");
    bad_path.scope.path_prefixes = vec!["../secret".into()];
    assert!(matches!(
        store.create_draft(&bad_path),
        Err(PersonalLessonError::InvalidInput(_))
    ));

    let mut bad_sha = sample_request("proj-a", "W-1");
    bad_sha.dependencies.documents[0].sha256 = "not-a-sha256".into();
    assert!(matches!(
        store.create_draft(&bad_sha),
        Err(PersonalLessonError::InvalidInput(_))
    ));

    let draft_a = store
        .create_draft(&sample_request("proj-a", "W-1"))
        .unwrap();
    let draft_b = store
        .create_draft(&sample_request("proj-b", "W-1"))
        .unwrap();
    assert_eq!(store.list("proj-a", true).unwrap().len(), 1);
    assert_eq!(
        store.list("proj-a", true).unwrap()[0].lesson_id,
        draft_a.lesson_id
    );
    assert_eq!(store.list("proj-b", true).unwrap().len(), 1);
    assert_eq!(
        store.list("proj-b", true).unwrap()[0].lesson_id,
        draft_b.lesson_id
    );
    assert_eq!(store.get("proj-a", &draft_b.lesson_id).unwrap(), None);
}
