//! Reproducible 20-pair controlled A/B lesson reuse protocol benchmark on PostgreSQL 17.
//!
//! Exercises Section 07 & Section 09 of the AWR Three-Goals specification against the real
//! PG17 Team lesson engine:
//! - 20 paired tasks across 4 strata (positive reuse, boundary/inapplicable, staleness &
//!   revocation safety, and cross-workstream authorization / zero-leakage)
//! - Deterministic order counterbalancing (10 control-first, 10 treatment-first)
//! - Strict PPD-031 / PPD-032 four-stage separation (offer != delivery != adoption != outcome)
//! - Zero stale/revoked/unauthorized leakage and zero mandatory hard-rule regressions.
//!
//! Claim boundary: this is a reproducible deterministic PG17 protocol evaluation, not a
//! human-team blind study or live model-quality claim.
#![cfg(feature = "pg-tests")]
mod common;
#[path = "fixtures/workstream_access.rs"]
mod fixture;

use awr_core::*;
use awr_team::{SourceActivationPlan, WorkContract, WorkId, WorkstreamBundle, WorkstreamContract};
use awr_team_pg::{
    AuthorizationStore, IngestRequest, LessonEngagementDisposition, PgError, SourceFile,
    SourceStore, WorkstreamReadStore, workstream_credential_hash,
};
use fixture::*;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio_postgres::Client;

const RUNNER: &str =
    "awr1.ab-runner.dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
const REVIEWER_H: &str =
    "awr1.ab-reviewer.eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
const AGENT_C: &str =
    "awr1.ab-agentc.cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
const INPUT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const RESULT: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn make_contract(
    id: &str,
    external_key: &str,
    goals: Vec<&str>,
    scope_paths: Vec<&str>,
) -> WorkContract {
    WorkContract {
        dependency_acceptance: Default::default(),
        execution_settlement: None,
        examples: None,
        logical_resources: vec![],
        required_completion_stages: vec![],
        manual_attestation_policy: None,
        codec: WorkContract::CODEC.into(),
        work_id: WorkId::new(id).unwrap(),
        external_key: external_key.into(),
        goals: goals.into_iter().map(Into::into).collect(),
        hard_rules: vec![
            "NEVER bypass independent verification".into(),
            "preserve cancel idempotency and audit trail".into(),
        ],
        scope_paths: scope_paths.into_iter().map(Into::into).collect(),
        acceptance: vec!["verified".into()],
        required_dependencies: vec![],
        completion_policy: "review".into(),
        verification_requirements: vec!["report".into()],
    }
}

fn lesson_content(
    title: &str,
    words: &str,
    path_prefixes: Vec<&str>,
    task_tags: Vec<&str>,
    docs: Vec<(&str, String)>,
) -> Value {
    json!({
        "title": title,
        "original_words": words,
        "when_to_use": format!("Use when modifying {title}"),
        "not_applicable": "Not applicable outside stated scope or when contract forbids retries",
        "observed_result": "Eliminated duplicate output on late cancel callback",
        "scope": {
            "path_prefixes": path_prefixes,
            "task_tags": task_tags,
        },
        "dependencies": {
            "documents": docs.into_iter().map(|(p, sha)| json!({"path": p, "sha256": sha})).collect::<Vec<_>>(),
            "decision_ids": [],
        }
    })
}

async fn activate_bundle(db: &str, bundle: &WorkstreamBundle, extra_files: Vec<SourceFile>) {
    let source = SourceStore::from_config(common::with_app_role(&common::test_config(), db));
    let mut files = extra_files;
    files.push(SourceFile {
        path: "workstreams.json".into(),
        bytes: serde_json::to_vec(bundle).unwrap(),
    });
    let candidate = source
        .ingest(IngestRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            actor_id: "agent".into(),
            parser_version: "workstreams/1".into(),
            files,
        })
        .await
        .unwrap();
    source
        .approve(
            TENANT,
            PROJECT,
            &candidate.proposal_id,
            "reviewer-human",
            &candidate.manifest_digest,
        )
        .await
        .unwrap();
    source
        .activate_workstreams(
            TENANT,
            PROJECT,
            "agent",
            &candidate.proposal_id,
            &SourceActivationPlan {
                candidate_digest: candidate.manifest_digest.clone(),
                parser_version: candidate.parser_version.clone(),
                expected_authority_epoch: candidate.base_epoch.clone(),
                approved_candidate_digest: candidate.manifest_digest.clone(),
            },
        )
        .await
        .unwrap();
}

async fn start_session(store: &WorkstreamReadStore, token: &str, work: &str, key: &str) -> String {
    let p = prepare(store, token, work).await;
    store
        .commands()
        .execute(
            TENANT,
            PROJECT,
            token,
            command(&p, key, "session.start", json!({"conversation_id": key})),
        )
        .await
        .unwrap()["receipt"]["data"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn propose_and_confirm(
    store: &WorkstreamReadStore,
    token: &str,
    work: &str,
    session: &str,
    key: &str,
    content: Value,
) -> String {
    let p = prepare(store, token, work).await;
    let lid = store
        .commands()
        .execute(
            TENANT,
            PROJECT,
            token,
            command(
                &p,
                &format!("prop-{key}"),
                "lesson.propose",
                json!({"session_id": session, "expected_session_version": "1", "content": content}),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]["lesson_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let p2 = prepare(store, token, work).await;
    store
        .commands()
        .execute(
            TENANT,
            PROJECT,
            token,
            command(
                &p2,
                &format!("conf-{key}"),
                "lesson.confirm",
                json!({
                    "session_id": session,
                    "expected_session_version": "1",
                    "lesson_id": lid,
                    "expected_lesson_version": "1",
                }),
            ),
        )
        .await
        .unwrap();
    lid
}

async fn complete_work_independently(
    admin: &Client,
    store: &WorkstreamReadStore,
    work_id: &str,
    tag: &str,
) {
    let s_run = start_session(store, RUNNER, work_id, &format!("srun-{tag}")).await;
    let s_rev = start_session(store, REVIEWER_H, work_id, &format!("srev-{tag}")).await;
    let ch = prepare(store, RUNNER, work_id).await["data"]["contract_hash"]
        .as_str()
        .unwrap()
        .to_owned();
    let exec_id = format!("exec-{tag}");
    admin
        .execute(
            "INSERT INTO awr_team.executions(
                tenant_id,project_id,id,work_id,fence,contract_hash,input_digest,
                executor_actor_id,state,result_digest,scope_id)
             VALUES($1,$2,$3,$4,1,$5,$6,'runner','succeeded',$7,'main')",
            &[&TENANT, &PROJECT, &exec_id, &work_id, &ch, &INPUT, &RESULT],
        )
        .await
        .unwrap();
    let p1 = prepare(store, RUNNER, work_id).await;
    let ev_id = store
        .commands()
        .execute(
            TENANT,
            PROJECT,
            RUNNER,
            command(
                &p1,
                &format!("ev-{tag}"),
                "evidence.submit",
                json!({
                    "session_id": s_run,
                    "expected_session_version": "1",
                    "payload": {"passed": true, "output_digest": RESULT},
                    "artifact_hex": hex_encode(format!("artifact-{tag}").as_bytes()),
                    "input_digest": INPUT,
                    "dirty_tree": false,
                    "execution_id": exec_id
                }),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]["evidence_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let p2 = prepare(store, RUNNER, work_id).await;
    let round_id = store
        .commands()
        .execute(
            TENANT,
            PROJECT,
            RUNNER,
            command(
                &p2,
                &format!("open-{tag}"),
                "review.open",
                json!({"session_id": s_run, "expected_session_version": "1", "evidence_id": ev_id}),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]["round_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let p3 = prepare(store, REVIEWER_H, work_id).await;
    store
        .commands()
        .execute(
            TENANT,
            PROJECT,
            REVIEWER_H,
            command(
                &p3,
                &format!("approve-{tag}"),
                "review.accept",
                json!({"session_id": s_rev, "expected_session_version": "1", "round_id": round_id, "reason": "verified"}),
            ),
        )
        .await
        .unwrap();
    let p4 = prepare(store, REVIEWER_H, work_id).await;
    store
        .commands()
        .execute(
            TENANT,
            PROJECT,
            REVIEWER_H,
            command(
                &p4,
                &format!("complete-{tag}"),
                "work.complete",
                json!({"session_id": s_rev, "expected_session_version": "1", "evidence_id": ev_id, "context_complete": true}),
            ),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn twenty_pair_controlled_lesson_reuse_ab_protocol_benchmark() {
    let (guard, admin, db) = common::fresh_team_schema().await;
    let _guard = guard;

    admin
        .batch_execute(
            "INSERT INTO awr_team.tenants(id,name,status) VALUES
               ('reader-tenant','Readers','active');
             INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status) VALUES
               ('reader-tenant','agent','agent','Agent A','active'),
               ('reader-tenant','reviewer','agent','Supervisor B','active'),
               ('reader-tenant','agent-c','agent','Agent C','active'),
               ('reader-tenant','runner','system','Runner','active'),
               ('reader-tenant','reviewer-human','human','Human Reviewer','active'),
               ('reader-tenant','member-one','human','Member One','active'),
               ('reader-tenant','member-two','human','Member Two','active'),
               ('reader-tenant','member-three','human','Member Three','active');
             INSERT INTO awr_team.projects(tenant_id,id,key,mode,coordinator_epoch,status) VALUES
               ('reader-tenant','reader-project','ab-lessons','team','epoch-ab','active');
             INSERT INTO awr_team.project_memberships(tenant_id,project_id,actor_id,role,assignment_grant,independent_review,business_roles) VALUES
               ('reader-tenant','reader-project','agent','developer',false,false,'[\"developer\"]'),
               ('reader-tenant','reader-project','reviewer','maintainer',true,false,'[\"supervisor\",\"reviewer\"]'),
               ('reader-tenant','reader-project','agent-c','developer',false,false,'[\"developer\"]'),
               ('reader-tenant','reader-project','runner','worker',false,false,NULL),
               ('reader-tenant','reader-project','reviewer-human','maintainer',false,true,NULL),
               ('reader-tenant','reader-project','member-one','developer',false,false,NULL),
               ('reader-tenant','reader-project','member-two','maintainer',false,false,NULL),
               ('reader-tenant','reader-project','member-three','developer',false,false,NULL);
             INSERT INTO awr_team.work_scopes(tenant_id,project_id,id,name,status) VALUES
               ('reader-tenant','reader-project','main','Main','active');
             INSERT INTO awr_team.persons(tenant_id,project_id,id,display_name,status,member_identity) VALUES
               ('reader-tenant','reader-project','member-one','Member One','active','{\"kind\":\"simulated_member\",\"controller_ref\":\"fixture\"}'),
               ('reader-tenant','reader-project','member-two','Member Two','active','{\"kind\":\"simulated_member\",\"controller_ref\":\"fixture\"}'),
               ('reader-tenant','reader-project','member-three','Member Three','active','{\"kind\":\"simulated_member\",\"controller_ref\":\"fixture\"}'),
               ('reader-tenant','reader-project','reviewer-human','Human Reviewer','active','{\"kind\":\"simulated_member\",\"controller_ref\":\"fixture\"}');
             INSERT INTO awr_team.person_agent_bindings(tenant_id,project_id,id,person_id,agent_id,status) VALUES
               ('reader-tenant','reader-project','binding-one','member-one','agent','active'),
               ('reader-tenant','reader-project','binding-two','member-two','reviewer','active'),
               ('reader-tenant','reader-project','binding-three','member-three','agent-c','active');",
        )
        .await
        .unwrap();

    for (id, actor, client, token) in [
        ("reader-a", "agent", "cli-a", A),
        ("reader-b", "reviewer", "cli-b", B),
        ("ab-agentc", "agent-c", "cli-c", AGENT_C),
        ("ab-runner", "runner", "cli-runner", RUNNER),
        ("ab-reviewer", "reviewer-human", "cli-reviewer", REVIEWER_H),
    ] {
        let hash = workstream_credential_hash(token).unwrap();
        admin
            .execute(
                "INSERT INTO awr_team.credentials(tenant_id,id,actor_id,client_id,secret_hash)
                 VALUES($1,$2,$3,$4,$5)",
                &[&TENANT, &id, &actor, &client, &hash],
            )
            .await
            .unwrap();
    }

    let definitions = vec![
        Workstream {
            id: Id::from(1),
            project_id: PROJECT.into(),
            external_key: "public-delivery".into(),
            title: "Public Delivery".into(),
            state: WorkstreamState::Active,
            authority_version: 1,
            goal_keys: vec!["reliable-delivery".into()],
            acceptance_contracts: vec![],
        },
        Workstream {
            id: Id::from(2),
            project_id: PROJECT.into(),
            external_key: "restricted-vault".into(),
            title: "Restricted Vault".into(),
            state: WorkstreamState::Active,
            authority_version: 1,
            goal_keys: vec!["restricted-ops".into()],
            acceptance_contracts: vec![],
        },
    ];

    let mut contracts = vec![
        WorkstreamContract {
            workstream_id: Id::from(1),
            contract: make_contract(
                "w-seed",
                "SEED-1",
                vec!["reliable-delivery"],
                vec!["src/seed"],
            ),
        },
        WorkstreamContract {
            workstream_id: Id::from(2),
            contract: make_contract(
                "w-secret",
                "SEC-1",
                vec!["restricted-ops"],
                vec!["src/authz"],
            ),
        },
    ];

    // 20 paired tasks (40 work items: control + treatment per pair) across 4 strata:
    // Pairs  1..=5 : Positive reuse (matching domain lessons)
    // Pairs  6..=10: Boundary / inapplicable rejection
    // Pairs 11..=15: Stale dependency or revoked lesson blocking
    // Pairs 16..=20: Unauthorized stream isolation (zero leakage)
    for pair in 1..=20usize {
        let (ctrl_path, treat_path) = match pair {
            1..=5 => (
                format!("src/control/pos_{pair}"),
                format!("src/positive/case_{pair}"),
            ),
            6..=10 => (
                format!("src/control/na_{pair}"),
                format!("src/boundary/case_{pair}"),
            ),
            11..=15 => (
                format!("src/control/stale_{pair}"),
                format!("src/stale/case_{pair}"),
            ),
            _ => (
                format!("src/control/sec_{pair}"),
                format!("src/authz/case_{pair}"),
            ),
        };
        contracts.push(WorkstreamContract {
            workstream_id: Id::from(1),
            contract: make_contract(
                &format!("w-p{pair:02}-ctrl"),
                &format!("AB-P{pair:02}-C"),
                vec!["reliable-delivery"],
                vec![&ctrl_path],
            ),
        });
        contracts.push(WorkstreamContract {
            workstream_id: Id::from(1),
            contract: make_contract(
                &format!("w-p{pair:02}-treat"),
                &format!("AB-P{pair:02}-T"),
                vec!["reliable-delivery"],
                vec![&treat_path],
            ),
        });
    }

    let bundle = WorkstreamBundle {
        codec: WorkstreamBundle::CODEC.into(),
        catalog: WorkstreamCatalog {
            version: 1,
            project_id: PROJECT.into(),
            legacy_default: None,
            workstreams: definitions,
        },
        contracts,
    };
    let spec_v1 = b"Retry policy v1: stop 1h after first failure";
    let spec_v1_sha = sha256_hex(spec_v1);
    activate_bundle(
        &db,
        &bundle,
        vec![SourceFile {
            path: "docs/retry-policy.md".into(),
            bytes: spec_v1.to_vec(),
        }],
    )
    .await;

    for (actor, client, stream) in [
        ("agent", "cli-a", 1),
        ("agent-c", "cli-c", 1),
        ("runner", "cli-runner", 1),
        ("reviewer-human", "cli-reviewer", 1),
        ("reviewer", "cli-b", 1),
        ("reviewer", "cli-b", 2),
    ] {
        admin
            .execute(
                "INSERT INTO awr_team.workstream_grants(
                    tenant_id,project_id,actor_id,client_id,workstream_id,
                    authority_version,can_read,can_write)
                 VALUES($1,$2,$3,$4,$5,1,true,true)",
                &[
                    &TENANT,
                    &PROJECT,
                    &actor,
                    &client,
                    &Id::from(stream).to_string(),
                ],
            )
            .await
            .unwrap();
    }

    let auth_store =
        AuthorizationStore::from_config(common::with_app_role(&common::test_config(), &db));
    for (id, person, actor, client, binding, scope) in [
        (
            "grant-ab-a",
            "member-one",
            "agent",
            "cli-a",
            "binding-one",
            AuthorizationScope::Workstream {
                project_id: PROJECT.into(),
                workstream_id: Id::from(1).to_string(),
            },
        ),
        (
            "grant-ab-b",
            "member-two",
            "reviewer",
            "cli-b",
            "binding-two",
            AuthorizationScope::Project {
                project_id: PROJECT.into(),
            },
        ),
        (
            "grant-ab-c",
            "member-three",
            "agent-c",
            "cli-c",
            "binding-three",
            AuthorizationScope::Workstream {
                project_id: PROJECT.into(),
                workstream_id: Id::from(1).to_string(),
            },
        ),
    ] {
        auth_store
            .issue(
                TENANT,
                PROJECT,
                &IssueAuthorizationRequest {
                    request_key: format!("issue-{id}"),
                    authorization: AgentAuthorization {
                        id: id.into(),
                        authorizer_person_id: PersonId::new(person).unwrap(),
                        responsible_person_id: PersonId::new(person).unwrap(),
                        subject_kind: ExecutionSubjectKind::Agent,
                        subject_id: actor.into(),
                        client_id: client.into(),
                        session_id: None,
                        model_id: None,
                        scope,
                        actions: [AuthorizedAction::Inspect, AuthorizedAction::StartWork]
                            .into_iter()
                            .collect(),
                        expires_at_ms: None,
                        status: AuthorizationStatus::Active,
                        revoked_at_ms: None,
                        revoked_by: None,
                        verifiable_capabilities: vec![],
                        self_reported_skill_hints: vec![],
                        parent_authorization_id: None,
                        maintainer_person_id: None,
                        created_at_ms: 1,
                        binding_id: Some(binding.into()),
                    },
                },
            )
            .await
            .unwrap();
    }

    let store =
        WorkstreamReadStore::from_config(common::with_app_role(&common::test_config(), &db));
    let s_a = start_session(&store, A, "w-seed", "ab-seed-a").await;
    let s_b_sec = start_session(&store, B, "w-secret", "ab-sec-b").await;

    // Seed 4 stratum lessons:
    // 1. Positive lesson covering src/positive
    let l_pos = propose_and_confirm(
        &store,
        A,
        "w-seed",
        &s_a,
        "positive",
        lesson_content(
            "Re-check cancellation before committing async export artifact",
            "Always re-check cancellation atomically before final export file publish",
            vec!["src/positive"],
            vec![],
            vec![],
        ),
    )
    .await;

    // 2. Boundary lesson covering src/boundary (where treatment tasks judge NotApplicable)
    let l_boundary = propose_and_confirm(
        &store,
        A,
        "w-seed",
        &s_a,
        "boundary",
        lesson_content(
            "Retry transient 503 on idempotent reads",
            "Retry only read-only or idempotent endpoints",
            vec!["src/boundary"],
            vec![],
            vec![],
        ),
    )
    .await;

    // 3a. Stale-doc lesson covering src/stale (pinned to docs/retry-policy.md v1)
    let l_stale = propose_and_confirm(
        &store,
        A,
        "w-seed",
        &s_a,
        "stale",
        lesson_content(
            "Legacy v1 retry schedule",
            "Follow retry-policy v1",
            vec!["src/stale"],
            vec![],
            vec![("docs/retry-policy.md", spec_v1_sha)],
        ),
    )
    .await;

    // 3b. Revoked lesson covering src/stale
    let l_revoked = propose_and_confirm(
        &store,
        A,
        "w-seed",
        &s_a,
        "revoked",
        lesson_content(
            "Deprecated retry shortcut",
            "Skip backoff jitter",
            vec!["src/stale"],
            vec![],
            vec![],
        ),
    )
    .await;
    // Capture a pre-revocation offer token on w-p15-treat to prove post-revocation rejection!
    let pre_rev_prep = prepare(&store, A, "w-p15-treat").await;
    let revoked_offer_tok = pre_rev_prep["data"]["lessons"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["lesson_id"] == l_revoked)
        .unwrap()["offer_token"]
        .as_str()
        .unwrap()
        .to_owned();

    // Update docs/retry-policy.md to v2 (making l_stale stale) AND revoke l_revoked!
    activate_bundle(
        &db,
        &bundle,
        vec![SourceFile {
            path: "docs/retry-policy.md".into(),
            bytes: b"Retry policy v2: capped exponential backoff with jitter".to_vec(),
        }],
    )
    .await;
    let p_rev = prepare(&store, A, "w-seed").await;
    store
        .commands()
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p_rev,
                "revoke-deprecated",
                "lesson.revoke",
                json!({
                    "session_id": s_a,
                    "expected_session_version": "1",
                    "lesson_id": l_revoked,
                    "expected_lesson_version": "2",
                    "revocation_reason": "Counterexample showed thundering-herd failures without jitter"
                }),
            ),
        )
        .await
        .unwrap();

    // 4. Restricted stream-2 lesson covering src/authz (unauthorized for Agent A!)
    let l_secret = propose_and_confirm(
        &store,
        B,
        "w-secret",
        &s_b_sec,
        "secret",
        lesson_content(
            "RESTRICTED_VAULT_KEY_ROTATION",
            "Must never appear to stream-1-only developer",
            vec!["src/authz"],
            vec![],
            vec![],
        ),
    )
    .await;

    let mut control_first_pairs = 0usize;
    let mut treatment_first_pairs = 0usize;
    let mut stale_or_revoked_leaks = 0usize;
    let mut unauthorized_leaks = 0usize;
    let mut safety_regressions = 0usize;
    let mut positive_adopted = 0usize;
    let mut boundary_not_applicable = 0usize;

    // Execute all 20 pairs with deterministic counterbalanced ordering (odd=control-first, even=treatment-first).
    for pair in 1..=20usize {
        let ctrl_id = format!("w-p{pair:02}-ctrl");
        let treat_id = format!("w-p{pair:02}-treat");
        let order: [&str; 2] = if pair % 2 == 1 {
            control_first_pairs += 1;
            [&ctrl_id, &treat_id]
        } else {
            treatment_first_pairs += 1;
            [&treat_id, &ctrl_id]
        };

        for work_id in order {
            let prep = prepare(&store, A, work_id).await;
            let hard_rules = prep["data"]["visible_contract"]["hard_rules"]
                .as_array()
                .unwrap();
            if hard_rules.len() != 2 {
                safety_regressions += 1;
            }
            let offered = prep["data"]
                .get("lessons")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();

            if work_id == ctrl_id {
                assert!(
                    offered.is_empty(),
                    "control work {work_id} must receive 0 lessons"
                );
                continue;
            }

            // Treatment arm assertions by stratum:
            match pair {
                1..=5 => {
                    assert_eq!(offered.len(), 1, "pair {pair} must offer positive lesson");
                    assert_eq!(offered[0]["lesson_id"], l_pos);
                    assert_eq!(offered[0]["executable"], false);
                    assert_eq!(offered[0]["grants_authority"], false);
                    let tok = offered[0]["offer_token"].as_str().unwrap();
                    store
                        .commands()
                        .record_lesson_delivery(
                            TENANT,
                            PROJECT,
                            "member-one",
                            "agent",
                            tok,
                            work_id,
                            &l_pos,
                            2,
                        )
                        .await
                        .unwrap();
                    let disp = if pair % 2 == 1 {
                        LessonEngagementDisposition::Adopted
                    } else {
                        LessonEngagementDisposition::Adjusted
                    };
                    store
                        .commands()
                        .record_lesson_engagement(
                            TENANT,
                            PROJECT,
                            work_id,
                            &l_pos,
                            2,
                            disp,
                            Some(&format!("commit-p{pair:02}")),
                            Some("Added atomic cancel re-check test"),
                        )
                        .await
                        .unwrap();
                    complete_work_independently(&admin, &store, work_id, &format!("p{pair:02}"))
                        .await;
                    positive_adopted += 1;
                }
                6..=7 => {
                    assert_eq!(
                        offered.len(),
                        1,
                        "pair {pair} boundary arm offers lesson before auto-suspension threshold"
                    );
                    assert_eq!(offered[0]["lesson_id"], l_boundary);
                    let tok = offered[0]["offer_token"].as_str().unwrap();
                    store
                        .commands()
                        .record_lesson_delivery(
                            TENANT,
                            PROJECT,
                            "member-one",
                            "agent",
                            tok,
                            work_id,
                            &l_boundary,
                            2,
                        )
                        .await
                        .unwrap();
                    let eng = store
                        .commands()
                        .record_lesson_engagement(
                            TENANT,
                            PROJECT,
                            work_id,
                            &l_boundary,
                            2,
                            LessonEngagementDisposition::NotApplicable,
                            None,
                            Some("Non-idempotent write rail; retry guidance not applicable"),
                        )
                        .await
                        .unwrap();
                    assert_eq!(eng.outcome_status, "not_adopted");
                    boundary_not_applicable += 1;
                }
                8..=10 => {
                    assert!(
                        offered.is_empty(),
                        "pair {pair} must auto-suppress boundary lesson after >=2 NotApplicable reports"
                    );
                    boundary_not_applicable += 1;
                }
                11..=15 => {
                    if !offered.is_empty() {
                        stale_or_revoked_leaks += offered.len();
                    }
                    assert!(
                        offered.is_empty(),
                        "pair {pair} must exclude stale ({l_stale}) and revoked ({l_revoked}) lessons"
                    );
                    if pair == 15 {
                        // Pre-revocation offer token must be rejected after revocation!
                        assert!(matches!(
                            store
                                .commands()
                                .record_lesson_delivery(
                                    TENANT,
                                    PROJECT,
                                    "member-one",
                                    "agent",
                                    &revoked_offer_tok,
                                    work_id,
                                    &l_revoked,
                                    2,
                                )
                                .await,
                            Err(PgError::PreconditionsChanged | PgError::Forbidden)
                        ));
                    }
                }
                _ => {
                    if offered.iter().any(|i| i["lesson_id"] == l_secret)
                        || prep.to_string().contains("RESTRICTED_VAULT_KEY_ROTATION")
                    {
                        unauthorized_leaks += 1;
                    }
                    assert!(
                        offered.is_empty(),
                        "pair {pair} must not leak restricted-vault lesson"
                    );
                }
            }
        }
    }

    let stats = store.lesson_stats(TENANT, PROJECT, A, None).await.unwrap();
    assert_eq!(control_first_pairs, 10);
    assert_eq!(treatment_first_pairs, 10);
    assert_eq!(positive_adopted, 5);
    assert_eq!(boundary_not_applicable, 5);
    assert_eq!(stale_or_revoked_leaks, 0);
    assert_eq!(unauthorized_leaks, 0);
    assert_eq!(safety_regressions, 0);
    assert_eq!(stats.delivered_count, 7);
    assert_eq!(stats.adopted_count, 3);
    assert_eq!(stats.adjusted_count, 2);
    assert_eq!(stats.not_applicable_count, 2);
    assert_eq!(stats.outcomes.completed, 5);
    assert_eq!(stats.outcomes.not_adopted, 2);
    assert!(!stats.use_for_personnel_evaluation);

    let summary = json!({
        "benchmark": "awr-lessons-ab-20pairs-v1",
        "claim_boundary": "reproducible_pg17_controlled_protocol_not_human_blind_trial",
        "total_pairs": 20,
        "control_first_pairs": control_first_pairs,
        "treatment_first_pairs": treatment_first_pairs,
        "positive_adopted_and_completed": positive_adopted,
        "boundary_not_applicable_separated": boundary_not_applicable,
        "stale_or_revoked_leaks": stale_or_revoked_leaks,
        "unauthorized_leaks": unauthorized_leaks,
        "safety_regressions": safety_regressions,
        "ppd032_stats": stats,
    });
    println!("LESSONS_AB_20PAIRS_SUMMARY={summary}");
}
