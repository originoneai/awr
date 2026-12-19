//! WAVE 5 Comprehensive End-to-End & Stress Verification Suite for AWR Three Goals.
//!
//! Covers all 4 implementation batches against real PostgreSQL:
//! 1. `order_export_retry_full_e2e_walkthrough`: Full "Order Export Retry" walkthrough
//!    spanning unified dispatch + free-pool claim, lost-receipt inspection & replay,
//!    cross-client handoff & stale-fence rejection, API V1 -> V2 selective invalidation,
//!    independent review return + file-level re-review + rework escalation + 5-fact
//!    delivery separation (`merged != released`), and revocable lesson reuse.
//! 2. `continuity_30_stratified_handoff_scenarios`: 30 distinct stratified continuity,
//!    isolation, task-switch guard, expiration, freeze, and rollback scenarios (asserts 30/30).
//! 3. `concurrency_100_round_dual_client_contention`: 100 real concurrent `tokio::join!`
//!    contention rounds across same-work claims, overlapping scopes, disjoint scopes, and
//!    batch sharding generation fencing + aggregator verification (asserts 100/100).
#![cfg(feature = "pg-tests")]

mod common;

use awr_core::{
    AcceptHandoffRequest, AgentAuthorization, AuthorizationScope, AuthorizationStatus,
    AuthorizedAction, DeliveryVersionPolicy, ExecutionInstance, Id, IssueAuthorizationRequest,
    PersonId, Workstream, WorkstreamCatalog, WorkstreamState,
};
use awr_team::delivery::{
    ArtifactEntry, ArtifactManifest, CandidateBinding, DELIVERY_PROTOCOL,
    DELIVERY_PROTOCOL_VERSION, DeliveryCandidate, DeliveryEnvelope, DeliveryRecord, DeliveryTarget,
    FactProvenance, FactSource, IntegrationObservation, IntegrationOutcome, RevisionFormat,
    RevisionRef, TargetPrecondition,
};
use awr_team::{
    CompletionStage, CrossWorkstreamDependencyPolicy, CrossWorkstreamReviewAssurance,
    DeclaredResource, DependencyAcceptanceMode, DraftChange, DraftDefinitionState, DraftOpKind,
    OrdinaryPlanningSelfApprovePolicy, ProjectId, RequestId, ScopeId, SourceActivationPlan,
    TaskDraft, TenantId, WorkContract, WorkId, WorkstreamBundle, WorkstreamContract,
};
use awr_team_pg::{
    ApprovedFactStatus, AuthorizationStore, BatchShardingStore, BatchStopCondition,
    ClaimShardRequest, CreateBatchRequest, DeliveryReleaseStore, FreezeScopeKind, FreezeStatus,
    FreezeTriggerKind, HandoffStore, ImplementedFactStatus, IngestRequest, LessonOfferTokenClaims,
    MergedFactStatus, PgError, PlanningDraftRequest, PlanningSuggestRequest,
    PostReleaseCheckStatus, RecordReleaseRequest, ReleaseTrustLevel, ReleasedFactStatus,
    ReportShardRequest, ShardBoundarySpec, ShardOutcome, ShardState, SourceFile, SourceStore,
    UnfreezeRequest, VerificationReceipt, VerifiedFactStatus, VerifyAggregationRequest,
    WorkstreamCommand, WorkstreamQuery, WorkstreamReadStore, WriteFreezeRequest, WriteFreezeStore,
    compute_input_manifest_digest, mint_lesson_offer_token, workstream_credential_hash,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::sync::{Arc, MutexGuard};
use std::time::Instant;
use tokio::sync::Barrier;
use tokio_postgres::Client;

// ---------------------------------------------------------------------------
// Shared Helpers
// ---------------------------------------------------------------------------

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex_encode(&h.finalize())
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn make_query(op: &str) -> WorkstreamQuery {
    serde_json::from_value(json!({"protocol_version": 1, "op": op})).unwrap()
}

fn make_command(prepared: &Value, request_id: &str, op: &str, args: Value) -> WorkstreamCommand {
    serde_json::from_value(json!({
        "protocol_version": 1,
        "request_id": request_id,
        "op": op,
        "workstream_id": prepared["workstream_id"],
        "work_id": prepared["data"]["work_id"],
        "coordinator_epoch": prepared["coordinator_epoch"],
        "expected_project_revision": prepared["project_revision"],
        "expected_authority_version": prepared["authority_version"],
        "expected_ownership_version": prepared["data"]["ownership_version"],
        "expected_contract_hash": prepared["data"]["contract_hash"],
        "args": args,
    }))
    .unwrap()
}

async fn prepare_work(
    store: &WorkstreamReadStore,
    tenant: &str,
    project: &str,
    token: &str,
    work_id: &str,
) -> Value {
    let mut q = make_query("work.prepare");
    q.work_id = Some(work_id.into());
    store.query(tenant, project, token, q).await.unwrap()
}

async fn start_session(
    store: &WorkstreamReadStore,
    tenant: &str,
    project: &str,
    token: &str,
    work_id: &str,
    request_id: &str,
) -> String {
    let p = prepare_work(store, tenant, project, token, work_id).await;
    store
        .commands()
        .execute(
            tenant,
            project,
            token,
            make_command(
                &p,
                request_id,
                "session.start",
                json!({"conversation_id": request_id}),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[allow(clippy::too_many_arguments)]
async fn issue_agent_grant(
    db: &str,
    tenant: &str,
    project: &str,
    grant_id: &str,
    authorizer_person: &str,
    responsible_person: &str,
    agent_id: &str,
    client_id: &str,
    binding_id: &str,
    scope: AuthorizationScope,
    actions: &[AuthorizedAction],
) {
    let authorization = AgentAuthorization {
        id: grant_id.into(),
        authorizer_person_id: PersonId::new(authorizer_person).unwrap(),
        responsible_person_id: PersonId::new(responsible_person).unwrap(),
        subject_kind: awr_core::ExecutionSubjectKind::Agent,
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
        created_at_ms: 1_000,
        binding_id: Some(binding_id.into()),
    };
    AuthorizationStore::from_config(common::with_app_role(&common::test_config(), db))
        .issue(
            tenant,
            project,
            &IssueAuthorizationRequest {
                request_key: format!("issue-{grant_id}"),
                authorization,
            },
        )
        .await
        .unwrap();
}

async fn insert_credential(
    admin: &Client,
    tenant: &str,
    cred_id: &str,
    actor_id: &str,
    client_id: &str,
    token: &str,
) {
    let hash = workstream_credential_hash(token).unwrap();
    admin
        .execute(
            "INSERT INTO awr_team.credentials(tenant_id, id, actor_id, client_id, secret_hash)
             VALUES ($1, $2, $3, $4, $5)",
            &[&tenant, &cred_id, &actor_id, &client_id, &hash],
        )
        .await
        .unwrap();
}

#[allow(clippy::too_many_arguments)]
async fn insert_stream_grant(
    admin: &Client,
    tenant: &str,
    project: &str,
    actor_id: &str,
    client_id: &str,
    stream_num: u128,
    can_read: bool,
    can_write: bool,
    can_manage: bool,
    can_attest_execution: bool,
) {
    admin
        .execute(
            "INSERT INTO awr_team.workstream_grants(
                tenant_id, project_id, actor_id, client_id, workstream_id,
                authority_version, can_read, can_write, can_manage, can_attest_execution, active
             ) VALUES ($1, $2, $3, $4, $5, 1, $6, $7, $8, $9, true)
             ON CONFLICT (tenant_id, project_id, actor_id, client_id, workstream_id)
             DO UPDATE SET
                can_read = EXCLUDED.can_read,
                can_write = EXCLUDED.can_write,
                can_manage = EXCLUDED.can_manage,
                can_attest_execution = EXCLUDED.can_attest_execution,
                active = true,
                grant_version = awr_team.workstream_grants.grant_version + 1",
            &[
                &tenant,
                &project,
                &actor_id,
                &client_id,
                &Id::from(stream_num).to_string(),
                &can_read,
                &can_write,
                &can_manage,
                &can_attest_execution,
            ],
        )
        .await
        .unwrap();
}

#[allow(clippy::too_many_arguments)]
async fn ingest_approve_activate_bundle(
    sources: &SourceStore,
    tenant: &str,
    project: &str,
    ingester_actor: &str,
    approver_actor: &str,
    activator_actor: &str,
    bundle: &WorkstreamBundle,
    parser_version: &str,
) {
    let cand = sources
        .ingest(IngestRequest {
            tenant_id: tenant.into(),
            project_id: project.into(),
            actor_id: ingester_actor.into(),
            parser_version: parser_version.into(),
            files: vec![SourceFile {
                path: "workstreams.json".into(),
                bytes: serde_json::to_vec(bundle).unwrap(),
            }],
        })
        .await
        .unwrap();
    sources
        .approve(
            tenant,
            project,
            &cand.proposal_id,
            approver_actor,
            &cand.manifest_digest,
        )
        .await
        .unwrap();
    sources
        .activate_workstreams(
            tenant,
            project,
            activator_actor,
            &cand.proposal_id,
            &SourceActivationPlan {
                candidate_digest: cand.manifest_digest.clone(),
                approved_candidate_digest: cand.manifest_digest.clone(),
                parser_version: cand.parser_version.clone(),
                expected_authority_epoch: cand.base_epoch.clone(),
            },
        )
        .await
        .unwrap();
}

async fn server_now_ms(admin: &Client) -> i64 {
    admin
        .query_one(
            "SELECT (extract(epoch FROM clock_timestamp()) * 1000)::bigint",
            &[],
        )
        .await
        .unwrap()
        .get(0)
}

// ===========================================================================
// SUITE 1: Order Export Retry Full E2E Walkthrough
// ===========================================================================

mod order_export_env {
    use super::*;

    pub const TENANT: &str = "order-export-tenant";
    pub const PROJECT: &str = "order-export-project";
    pub const GOAL_KEY: &str = "order-export-retry";

    pub const SUPERVISOR_TOKEN: &str =
        "awr1.oer-sup.1000000000000000000000000000000000000000000000000000000000000001";
    pub const REVIEWER_TOKEN: &str =
        "awr1.oer-rev.2000000000000000000000000000000000000000000000000000000000000002";
    pub const DEV_A_GROK_TOKEN: &str =
        "awr1.oer-a1.3000000000000000000000000000000000000000000000000000000000000003";
    pub const DEV_A_CODEX_TOKEN: &str =
        "awr1.oer-a2.4000000000000000000000000000000000000000000000000000000000000004";
    pub const DEV_B_TOKEN: &str =
        "awr1.oer-b1.5000000000000000000000000000000000000000000000000000000000000005";
    pub const RUNNER_BACKEND_TOKEN: &str =
        "awr1.oer-r1.6000000000000000000000000000000000000000000000000000000000000006";
    pub const RUNNER_INTEGRATION_TOKEN: &str =
        "awr1.oer-r2.7000000000000000000000000000000000000000000000000000000000000007";
    pub const RUNNER_PINNED_TOKEN: &str =
        "awr1.oer-r3.8000000000000000000000000000000000000000000000000000000000000008";
    pub const RUNNER_ASYNC2_TOKEN: &str =
        "awr1.oer-r4.9000000000000000000000000000000000000000000000000000000000000009";

    pub const INPUT_DIGEST: &str =
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    pub const ENV_DIGEST: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    pub struct OrderExportFixture {
        pub _guard: MutexGuard<'static, ()>,
        pub admin: Client,
        pub db: String,
        pub app_cfg: tokio_postgres::Config,
        pub reads: WorkstreamReadStore,
        pub sources: SourceStore,
        pub releases: DeliveryReleaseStore,
        pub bundle: WorkstreamBundle,
    }

    pub fn make_order_export_contract(
        work_id: &str,
        scope_path: &str,
        acceptance: Vec<&str>,
        hard_rules: Vec<&str>,
        verification_requirements: Vec<&str>,
        deps: Vec<(&str, DeliveryVersionPolicy)>,
        required_stages: Vec<CompletionStage>,
    ) -> WorkContract {
        let mut required_dependencies = Vec::new();
        let mut dependency_acceptance = std::collections::BTreeMap::new();
        for (dep, policy) in deps {
            required_dependencies.push(dep.to_owned());
            dependency_acceptance.insert(
                dep.to_owned(),
                DependencyAcceptanceMode::CrossWorkstream(CrossWorkstreamDependencyPolicy {
                    review_assurance: CrossWorkstreamReviewAssurance::TeamIndependent,
                    version_policy: policy,
                }),
            );
        }
        WorkContract {
            codec: if dependency_acceptance.is_empty() {
                WorkContract::CODEC.into()
            } else {
                WorkContract::CODEC_V6.into()
            },
            work_id: WorkId::new(work_id).unwrap(),
            external_key: work_id.into(),
            goals: vec![GOAL_KEY.into()],
            hard_rules: hard_rules.into_iter().map(str::to_owned).collect(),
            scope_paths: vec![scope_path.into()],
            acceptance: acceptance.into_iter().map(str::to_owned).collect(),
            required_dependencies,
            completion_policy: "review".into(),
            verification_requirements: verification_requirements
                .into_iter()
                .map(str::to_owned)
                .collect(),
            dependency_acceptance,
            execution_settlement: None,
            examples: None,
            logical_resources: vec![],
            required_completion_stages: required_stages,
            manual_attestation_policy: None,
        }
    }

    pub fn make_order_export_bundle() -> WorkstreamBundle {
        let workstreams = vec![
            (1u128, "ws-backend", "Backend Order Export Retry"),
            (2u128, "ws-frontend", "Frontend Export Retry UI"),
            (3u128, "ws-integration", "Order Export E2E Integration"),
            (4u128, "ws-pinned", "Pinned V1 Export Consumer"),
            (5u128, "ws-async2", "Async Export V2 Pipeline"),
        ]
        .into_iter()
        .map(|(num, key, title)| Workstream {
            id: Id::from(num),
            project_id: PROJECT.into(),
            external_key: key.into(),
            title: title.into(),
            state: WorkstreamState::Active,
            authority_version: 1,
            goal_keys: vec![GOAL_KEY.into()],
            acceptance_contracts: vec![],
        })
        .collect();

        let contracts = vec![
            WorkstreamContract {
                workstream_id: Id::from(1),
                contract: make_order_export_contract(
                    "backend-retry",
                    "src/export/retry",
                    vec![
                        "1h retry window measured from first failure",
                        "cancel immediately stops file generation even on late callback",
                        "idempotent single artifact per export request",
                    ],
                    vec![
                        "cancel must prevent irreversible file write",
                        "preserve compatibility",
                    ],
                    vec!["cargo.test.export_retry"],
                    vec![],
                    vec![
                        CompletionStage::Implemented,
                        CompletionStage::Verified,
                        CompletionStage::Approved,
                        CompletionStage::Merged,
                        CompletionStage::ReleasedOrDelivered,
                    ],
                ),
            },
            WorkstreamContract {
                workstream_id: Id::from(2),
                contract: make_order_export_contract(
                    "frontend-ui",
                    "src/ui/export",
                    vec!["retry button enabled within 1h failure window"],
                    vec!["preserve compatibility"],
                    vec!["ui.test.export_retry"],
                    vec![],
                    vec![],
                ),
            },
            WorkstreamContract {
                workstream_id: Id::from(3),
                contract: make_order_export_contract(
                    "integration-verify",
                    "tests/export_e2e",
                    vec!["end-to-end retry, cancellation and idempotent artifact verified"],
                    vec!["preserve compatibility"],
                    vec!["e2e.test.export_retry"],
                    vec![("backend-retry", DeliveryVersionPolicy::CurrentContract)],
                    vec![],
                ),
            },
            WorkstreamContract {
                workstream_id: Id::from(4),
                contract: make_order_export_contract(
                    "pinned-consumer",
                    "tests/export_pinned",
                    vec!["pinned V1 export schema stays stable"],
                    vec!["preserve compatibility"],
                    vec!["pinned.test.export_v1"],
                    vec![("backend-retry", DeliveryVersionPolicy::FixedDelivery)],
                    vec![],
                ),
            },
            WorkstreamContract {
                workstream_id: Id::from(5),
                contract: make_order_export_contract(
                    "async-export-v2",
                    "src/export/retry",
                    vec!["async export v2 respects cancellation state before writing"],
                    vec!["cancel must prevent irreversible file write"],
                    vec!["cargo.test.async_export_v2"],
                    vec![],
                    vec![],
                ),
            },
        ];

        let bundle = WorkstreamBundle {
            codec: WorkstreamBundle::CODEC_V6.into(),
            catalog: WorkstreamCatalog {
                version: awr_core::WORKSTREAM_CATALOG_VERSION,
                project_id: PROJECT.into(),
                legacy_default: None,
                workstreams,
            },
            contracts,
        };
        bundle.validate(PROJECT).unwrap();
        bundle
    }

    #[expect(
        clippy::await_holding_lock,
        reason = "Keep the process-owned database fixture exclusive until the fixture drops."
    )]
    pub async fn setup() -> OrderExportFixture {
        let (guard, admin, db) = common::fresh_team_schema().await;
        admin
            .batch_execute(
                "INSERT INTO awr_team.tenants(id, name, status)
                    VALUES ('order-export-tenant', 'Order Export Tenant', 'active');
                 INSERT INTO awr_team.projects(tenant_id, id, key, mode, coordinator_epoch, status)
                    VALUES ('order-export-tenant', 'order-export-project', 'oer', 'team', 'epoch-1', 'active');
                 INSERT INTO awr_team.work_scopes(tenant_id, project_id, id, name, status)
                    VALUES ('order-export-tenant', 'order-export-project', 'main', 'Main', 'active');
                 INSERT INTO awr_team.actors(tenant_id, id, kind, display_name, status) VALUES
                    ('order-export-tenant', 'supervisor', 'human', 'Supervisor Lead', 'active'),
                    ('order-export-tenant', 'reviewer-human', 'human', 'Independent Reviewer', 'active'),
                    ('order-export-tenant', 'dev-a', 'human', 'Developer A', 'active'),
                    ('order-export-tenant', 'dev-b', 'human', 'Developer B', 'active'),
                    ('order-export-tenant', 'dev-a-grok', 'agent', 'Developer A Grok CLI', 'active'),
                    ('order-export-tenant', 'dev-a-codex', 'agent', 'Developer A Codex CLI', 'active'),
                    ('order-export-tenant', 'runner-backend', 'system', 'Backend Trusted Runner', 'active'),
                    ('order-export-tenant', 'runner-integration', 'system', 'Integration Trusted Runner', 'active'),
                    ('order-export-tenant', 'runner-pinned', 'system', 'Pinned Trusted Runner', 'active'),
                    ('order-export-tenant', 'runner-async2', 'system', 'Async2 Trusted Runner', 'active');
                 INSERT INTO awr_team.project_memberships(
                    tenant_id, project_id, actor_id, role, independent_review, assignment_grant, business_roles
                 ) VALUES
                    ('order-export-tenant', 'order-export-project', 'supervisor', 'admin', false, true, NULL),
                    ('order-export-tenant', 'order-export-project', 'reviewer-human', 'developer', true, false, '[\"reviewer\"]'),
                    ('order-export-tenant', 'order-export-project', 'dev-a', 'developer', false, false, '[\"developer\"]'),
                    ('order-export-tenant', 'order-export-project', 'dev-b', 'developer', false, false, '[\"developer\"]'),
                    ('order-export-tenant', 'order-export-project', 'dev-a-grok', 'developer', false, false, '[\"developer\"]'),
                    ('order-export-tenant', 'order-export-project', 'dev-a-codex', 'developer', false, false, '[\"developer\"]'),
                    ('order-export-tenant', 'order-export-project', 'runner-backend', 'worker', false, false, NULL),
                    ('order-export-tenant', 'order-export-project', 'runner-integration', 'worker', false, false, NULL),
                    ('order-export-tenant', 'order-export-project', 'runner-pinned', 'worker', false, false, NULL),
                    ('order-export-tenant', 'order-export-project', 'runner-async2', 'worker', false, false, NULL);
                 INSERT INTO awr_team.persons(tenant_id, project_id, id, display_name, status) VALUES
                    ('order-export-tenant', 'order-export-project', 'supervisor', 'Supervisor Lead', 'active'),
                    ('order-export-tenant', 'order-export-project', 'reviewer-human', 'Independent Reviewer', 'active'),
                    ('order-export-tenant', 'order-export-project', 'dev-a', 'Developer A', 'active'),
                    ('order-export-tenant', 'order-export-project', 'dev-b', 'Developer B', 'active'),
                    ('order-export-tenant', 'order-export-project', 'integrator', 'Integration Owner', 'active'),
                    ('order-export-tenant', 'order-export-project', 'pinned-owner', 'Pinned Consumer Owner', 'active');
                 INSERT INTO awr_team.person_agent_bindings(tenant_id, project_id, id, person_id, agent_id, status) VALUES
                    ('order-export-tenant', 'order-export-project', 'bind-dev-a-grok', 'dev-a', 'dev-a-grok', 'active'),
                    ('order-export-tenant', 'order-export-project', 'bind-dev-a-codex', 'dev-a', 'dev-a-codex', 'active'),
                    ('order-export-tenant', 'order-export-project', 'bind-runner-backend', 'dev-a', 'runner-backend', 'active'),
                    ('order-export-tenant', 'order-export-project', 'bind-runner-integration', 'integrator', 'runner-integration', 'active'),
                    ('order-export-tenant', 'order-export-project', 'bind-runner-pinned', 'pinned-owner', 'runner-pinned', 'active'),
                    ('order-export-tenant', 'order-export-project', 'bind-runner-async2', 'dev-a', 'runner-async2', 'active');",
            )
            .await
            .unwrap();

        for (cred_id, actor, client, token) in [
            ("oer-sup", "supervisor", "cli-supervisor", SUPERVISOR_TOKEN),
            ("oer-rev", "reviewer-human", "cli-reviewer", REVIEWER_TOKEN),
            ("oer-a1", "dev-a-grok", "grok-cli", DEV_A_GROK_TOKEN),
            ("oer-a2", "dev-a-codex", "codex-cli", DEV_A_CODEX_TOKEN),
            ("oer-b1", "dev-b", "cli-dev-b", DEV_B_TOKEN),
            (
                "oer-r1",
                "runner-backend",
                "ci-backend",
                RUNNER_BACKEND_TOKEN,
            ),
            (
                "oer-r2",
                "runner-integration",
                "ci-integration",
                RUNNER_INTEGRATION_TOKEN,
            ),
            ("oer-r3", "runner-pinned", "ci-pinned", RUNNER_PINNED_TOKEN),
            ("oer-r4", "runner-async2", "ci-async2", RUNNER_ASYNC2_TOKEN),
        ] {
            insert_credential(&admin, TENANT, cred_id, actor, client, token).await;
        }

        let app_cfg = common::with_app_role(&common::test_config(), &db);
        let sources = SourceStore::from_config(app_cfg.clone());
        let bundle = make_order_export_bundle();
        ingest_approve_activate_bundle(
            &sources,
            TENANT,
            PROJECT,
            "supervisor",
            "reviewer-human",
            "supervisor",
            &bundle,
            "workstreams/6",
        )
        .await;

        // Per-stream grants:
        // - supervisor & reviewer-human: all 5 streams
        // - dev-a-grok & dev-a-codex: ws-backend (1), ws-frontend (2 read-only test for lesson non-match), ws-async2 (5)
        // - dev-b: ws-frontend (2)
        // - trusted runners: their respective streams with can_attest_execution=true
        for stream in 1u128..=5 {
            insert_stream_grant(
                &admin,
                TENANT,
                PROJECT,
                "supervisor",
                "cli-supervisor",
                stream,
                true,
                true,
                true,
                false,
            )
            .await;
            insert_stream_grant(
                &admin,
                TENANT,
                PROJECT,
                "reviewer-human",
                "cli-reviewer",
                stream,
                true,
                true,
                false,
                false,
            )
            .await;
        }
        for (actor, client) in [("dev-a-grok", "grok-cli"), ("dev-a-codex", "codex-cli")] {
            for stream in [1u128, 2, 5] {
                insert_stream_grant(
                    &admin, TENANT, PROJECT, actor, client, stream, true, true, false, false,
                )
                .await;
            }
        }
        insert_stream_grant(
            &admin,
            TENANT,
            PROJECT,
            "dev-b",
            "cli-dev-b",
            2,
            true,
            true,
            false,
            false,
        )
        .await;
        for (actor, client, stream) in [
            ("runner-backend", "ci-backend", 1u128),
            ("runner-integration", "ci-integration", 3),
            ("runner-pinned", "ci-pinned", 4),
            ("runner-async2", "ci-async2", 5),
        ] {
            insert_stream_grant(
                &admin, TENANT, PROJECT, actor, client, stream, true, true, false, true,
            )
            .await;
        }

        // Issue active AgentAuthorizations for Developer A's two agent clients.
        let project_scope = AuthorizationScope::Project {
            project_id: PROJECT.into(),
        };
        let dev_actions = &[
            AuthorizedAction::Inspect,
            AuthorizedAction::ClaimCoordination,
            AuthorizedAction::StartWork,
        ];
        issue_agent_grant(
            &db,
            TENANT,
            PROJECT,
            "grant-dev-a-grok",
            "supervisor",
            "dev-a",
            "dev-a-grok",
            "grok-cli",
            "bind-dev-a-grok",
            project_scope.clone(),
            dev_actions,
        )
        .await;
        issue_agent_grant(
            &db,
            TENANT,
            PROJECT,
            "grant-dev-a-codex",
            "supervisor",
            "dev-a",
            "dev-a-codex",
            "codex-cli",
            "bind-dev-a-codex",
            project_scope,
            dev_actions,
        )
        .await;

        OrderExportFixture {
            _guard: guard,
            admin,
            db,
            app_cfg: app_cfg.clone(),
            reads: WorkstreamReadStore::from_config(app_cfg.clone()),
            sources,
            releases: DeliveryReleaseStore::from_config(app_cfg),
            bundle,
        }
    }

    impl OrderExportFixture {
        pub async fn prepare(&self, token: &str, work_id: &str) -> Value {
            prepare_work(&self.reads, TENANT, PROJECT, token, work_id).await
        }

        pub async fn exec(
            &self,
            token: &str,
            work_id: &str,
            request_id: &str,
            op: &str,
            args: Value,
        ) -> Result<Value, PgError> {
            let p = self.prepare(token, work_id).await;
            self.reads
                .commands()
                .execute(
                    TENANT,
                    PROJECT,
                    token,
                    make_command(&p, request_id, op, args),
                )
                .await
        }

        pub async fn exec_ok(
            &self,
            token: &str,
            work_id: &str,
            request_id: &str,
            op: &str,
            args: Value,
        ) -> Value {
            self.exec(token, work_id, request_id, op, args)
                .await
                .unwrap_or_else(|e| {
                    panic!("command {op} ({request_id}) on {work_id} failed: {e:?}")
                })["receipt"]["data"]
                .clone()
        }

        pub async fn start_sess(&self, token: &str, work_id: &str, key: &str) -> String {
            start_session(&self.reads, TENANT, PROJECT, token, work_id, key).await
        }

        /// Execute a work item via a trusted `system` runner (`claim` -> `prepare` -> `start` ->
        /// `attest` -> `evidence.submit`), leaving the claim released after evidence submission.
        #[allow(clippy::too_many_arguments)]
        pub async fn run_trusted_execution_and_submit_evidence(
            &self,
            runner_token: &str,
            work_id: &str,
            declared_scope: &[&str],
            observed_paths: &[&str],
            verified_checks: &[&str],
            artifact_text: &str,
            tag: &str,
        ) -> (String, String, String, String) {
            let runner_sess = self
                .start_sess(runner_token, work_id, &format!("{tag}-runner-sess"))
                .await;
            let p = self.prepare(runner_token, work_id).await;
            let claim = if p["data"]["responsibility"]["relation"] == "pool" {
                self.exec_ok(
                    runner_token,
                    work_id,
                    &format!("{tag}-claim"),
                    "task.claim_available",
                    json!({
                        "session_id": runner_sess,
                        "expected_session_version": "1",
                        "expected_responsibility_version": p["data"]["responsibility"]["version"],
                        "expected_work_version": p["data"]["runtime"]["work_version"].as_str().unwrap_or("0"),
                        "ttl_seconds": 600,
                    }),
                )
                .await
            } else {
                self.exec_ok(
                    runner_token,
                    work_id,
                    &format!("{tag}-claim"),
                    "claim.acquire",
                    json!({
                        "session_id": runner_sess,
                        "expected_session_version": "1",
                        "expected_work_version": p["data"]["runtime"]["work_version"].as_str().unwrap_or("0"),
                        "ttl_seconds": 600,
                    }),
                )
                .await
            };

            let p = self.prepare(runner_token, work_id).await;
            let intent = self
                .exec_ok(
                    runner_token,
                    work_id,
                    &format!("{tag}-exec-prep"),
                    "execution.prepare",
                    json!({
                        "session_id": runner_sess,
                        "expected_session_version": "1",
                        "claim_id": claim["claim_id"],
                        "expected_fence": claim["fence"],
                        "expected_lease_version": claim["lease_version"],
                        "expected_work_version": p["data"]["runtime"]["work_version"],
                        "input_digest": INPUT_DIGEST,
                        "declared_scope": declared_scope,
                    }),
                )
                .await;

            let p = self.prepare(runner_token, work_id).await;
            let started = self
                .exec(
                    runner_token,
                    work_id,
                    &format!("{tag}-exec-start"),
                    "execution.start",
                    json!({
                        "session_id": runner_sess,
                        "expected_session_version": "1",
                        "claim_id": claim["claim_id"],
                        "expected_fence": claim["fence"],
                        "expected_lease_version": claim["lease_version"],
                        "expected_work_version": p["data"]["runtime"]["work_version"],
                        "execution_id": intent["execution_id"],
                        "expected_execution_version": intent["execution_version"],
                        "execution_mode": "caller_managed",
                    }),
                )
                .await
                .unwrap();
            assert_eq!(started["execution_authorized"], true);
            let exec_version = started["receipt"]["data"]["execution_version"].clone();

            let output_digest = sha256_hex(artifact_text.as_bytes());
            self.exec_ok(
                runner_token,
                work_id,
                &format!("{tag}-exec-attest"),
                "execution.attest",
                json!({
                    "session_id": runner_sess,
                    "expected_session_version": "1",
                    "execution_id": intent["execution_id"],
                    "expected_execution_version": exec_version,
                    "facts": {
                        "outcome": "succeeded",
                        "input_digest": INPUT_DIGEST,
                        "output_digest": output_digest,
                        "environment_digest": ENV_DIGEST,
                        "observed_paths": observed_paths,
                        "executor_stopped": true,
                        "note": format!("Trusted execution succeeded for {work_id} ({tag})"),
                    }
                }),
            )
            .await;

            let evidence = self
                .exec_ok(
                    runner_token,
                    work_id,
                    &format!("{tag}-evidence"),
                    "evidence.submit",
                    json!({
                        "session_id": runner_sess,
                        "expected_session_version": "1",
                        "execution_id": intent["execution_id"],
                        "input_digest": INPUT_DIGEST,
                        "dirty_tree": false,
                        "artifact_text": artifact_text,
                        "payload": {
                            "passed": true,
                            "output_digest": output_digest,
                            "verified_checks": verified_checks,
                        },
                    }),
                )
                .await;

            // Release the claim cleanly so later re-runs / handoffs are unobstructed.
            self.exec_ok(
                runner_token,
                work_id,
                &format!("{tag}-release"),
                "claim.release",
                json!({
                    "session_id": runner_sess,
                    "expected_session_version": "1",
                    "claim_id": claim["claim_id"],
                    "expected_fence": claim["fence"],
                    "expected_lease_version": claim["lease_version"],
                }),
            )
            .await;

            (
                runner_sess,
                evidence["evidence_id"].as_str().unwrap().to_owned(),
                output_digest,
                claim["fence"].as_str().unwrap().to_owned(),
            )
        }

        /// Full trusted execution + independent human review + `work.complete`.
        #[allow(clippy::too_many_arguments)]
        pub async fn complete_work_independently(
            &self,
            runner_token: &str,
            work_id: &str,
            declared_scope: &[&str],
            observed_paths: &[&str],
            verified_checks: &[&str],
            artifact_text: &str,
            tag: &str,
        ) -> (Value, String) {
            let (runner_sess, evidence_id, output_digest, _) = self
                .run_trusted_execution_and_submit_evidence(
                    runner_token,
                    work_id,
                    declared_scope,
                    observed_paths,
                    verified_checks,
                    artifact_text,
                    tag,
                )
                .await;
            let reviewer_sess = self
                .start_sess(REVIEWER_TOKEN, work_id, &format!("{tag}-rev-sess"))
                .await;
            let sup_sess = self
                .start_sess(SUPERVISOR_TOKEN, work_id, &format!("{tag}-sup-sess"))
                .await;
            let round = self
                .exec_ok(
                    runner_token,
                    work_id,
                    &format!("{tag}-review-open"),
                    "review.open",
                    json!({
                        "session_id": runner_sess,
                        "expected_session_version": "1",
                        "evidence_id": evidence_id,
                    }),
                )
                .await;
            let approved = self
                .exec_ok(
                    REVIEWER_TOKEN,
                    work_id,
                    &format!("{tag}-review-accept"),
                    "review.accept",
                    json!({
                        "session_id": reviewer_sess,
                        "expected_session_version": "1",
                        "round_id": round["round_id"],
                        "reason": format!("Independent human approval for {work_id} ({tag})"),
                    }),
                )
                .await;
            assert_eq!(approved["independence_kind"], "team_independent");
            assert_eq!(approved["team_independent_acceptance"], true);

            let receipt = self
                .exec_ok(
                    SUPERVISOR_TOKEN,
                    work_id,
                    &format!("{tag}-complete"),
                    "work.complete",
                    json!({
                        "session_id": sup_sess,
                        "expected_session_version": "1",
                        "evidence_id": evidence_id,
                        "context_complete": true,
                    }),
                )
                .await;
            (receipt, output_digest)
        }

        pub async fn publish_export(
            &self,
            sup_session: &str,
            consumer_work_id: &str,
            receipt_id: &str,
            artifact_sha256: &str,
            key: &str,
        ) -> Value {
            let consumer_prep = self.prepare(SUPERVISOR_TOKEN, consumer_work_id).await;
            self.exec_ok(
                SUPERVISOR_TOKEN,
                "backend-retry",
                key,
                "delivery.export.publish",
                json!({
                    "session_id": sup_session,
                    "expected_session_version": "1",
                    "consumer_work_id": consumer_work_id,
                    "expected_consumer_contract_hash": consumer_prep["data"]["contract_hash"],
                    "expected_consumer_ownership_version": consumer_prep["data"]["ownership_version"],
                    "receipt_id": receipt_id,
                    "expected_artifact_sha256": artifact_sha256,
                }),
            )
            .await
        }

        pub async fn adopt_export(
            &self,
            token: &str,
            consumer_work_id: &str,
            session_id: &str,
            export: &Value,
            key: &str,
        ) -> Value {
            let p = self.prepare(token, consumer_work_id).await;
            self.exec(
                token,
                consumer_work_id,
                key,
                "delivery.adopt",
                json!({
                    "session_id": session_id,
                    "expected_session_version": "1",
                    "expected_responsibility_version": p["data"]["responsibility"]["version"],
                    "expected_adoption_version": p["data"]["adopted_dependencies"][0]["adoption_version"].as_str().unwrap_or("0"),
                    "export_id": export["export_id"],
                    "expected_export_version": export["export_version"],
                    "expected_disclosure_sha256": export["disclosure_sha256"],
                }),
            )
            .await
            .unwrap()
        }

        pub async fn work_runtime(&self, work_id: &str) -> (String, Option<String>, i64) {
            let row = self
                .admin
                .query_one(
                    "SELECT state, selected_completion_id, work_version
                     FROM awr_team.work_runtime
                     WHERE tenant_id = $1 AND project_id = $2 AND scope_id = 'main' AND work_id = $3",
                    &[&TENANT, &PROJECT, &work_id],
                )
                .await
                .unwrap();
            (row.get(0), row.get(1), row.get(2))
        }

        pub async fn latest_invalidation_event(&self, provider_work_id: &str) -> Value {
            let row = self
                .admin
                .query_one(
                    "SELECT change_kind, reevaluate_json, leave_valid_json, unaffected_json, body_json
                     FROM awr_team.selective_invalidation_events
                     WHERE tenant_id = $1 AND project_id = $2 AND provider_work_id = $3
                     ORDER BY created_at_ms DESC, id DESC LIMIT 1",
                    &[&TENANT, &PROJECT, &provider_work_id],
                )
                .await
                .unwrap();
            json!({
                "change_kind": row.get::<_, String>(0),
                "reevaluate": row.get::<_, Value>(1),
                "leave_valid": row.get::<_, Value>(2),
                "unaffected": row.get::<_, Value>(3),
                "body": row.get::<_, Value>(4),
            })
        }

        pub async fn record_adapter_merge_observation(
            &self,
            work_id: &str,
            contract_hash: &str,
            required_checks: Vec<String>,
            commit_sha: &str,
        ) {
            let active_snapshot: String = self
                .admin
                .query_one(
                    "SELECT active_snapshot_id FROM awr_team.projects WHERE tenant_id = $1 AND id = $2",
                    &[&TENANT, &PROJECT],
                )
                .await
                .unwrap()
                .get(0);
            let ownership_version: i64 = self
                .admin
                .query_one(
                    "SELECT ownership_version FROM awr_team.workstream_snapshot_ownership
                     WHERE tenant_id = $1 AND project_id = $2 AND snapshot_id = $3 AND work_id = $4",
                    &[&TENANT, &PROJECT, &active_snapshot, &work_id],
                )
                .await
                .unwrap()
                .get(0);

            let base_rev = "1".repeat(40);
            let manifest = ArtifactManifest {
                entries: vec![ArtifactEntry {
                    artifact_id: "export-retry-bin".into(),
                    sha256: "a".repeat(64),
                    byte_length: "42".into(),
                    locator: "git-blob:src/export/retry/cancel.rs".into(),
                }],
            };
            let binding = CandidateBinding {
                tenant_id: TenantId::new(TENANT).unwrap(),
                project_id: ProjectId::new(PROJECT).unwrap(),
                scope_id: ScopeId::new("main").unwrap(),
                workstream_id: Id::from(1).to_string(),
                work_id: WorkId::new(work_id).unwrap(),
                candidate_id: RequestId::new(format!("cand-{work_id}-v2")).unwrap(),
                candidate_version: "1".into(),
                contract_hash: contract_hash.to_owned(),
                manifest_digest: manifest.digest().unwrap(),
                source_revision: Some(RevisionRef {
                    resource: "repo:order-export".into(),
                    format: RevisionFormat::GitSha1,
                    value: commit_sha.to_owned(),
                }),
                source_fetch_ref: None,
                required_checks,
                target: DeliveryTarget {
                    resource: "repo:order-export".into(),
                    reference: Some("refs/heads/main".into()),
                    precondition: TargetPrecondition::Exact(RevisionRef {
                        resource: "repo:order-export".into(),
                        format: RevisionFormat::GitSha1,
                        value: base_rev,
                    }),
                },
            };
            let candidate = DeliveryCandidate {
                binding: binding.clone(),
                manifest,
            };
            let binding_digest = binding.digest().unwrap();
            let connector_id = format!("conn-{work_id}");
            let inspection_id = format!("insp-{work_id}");
            let inbox_id = format!("inbox-{work_id}");
            let obs_fact_id = format!("fact-obs-{work_id}");

            self.admin
                .execute(
                    "INSERT INTO awr_team.delivery_connectors(
                        tenant_id, project_id, id, scope_id, workstream_id, work_id,
                        provider, resource, principal_actor_id, principal_client_id,
                        fact_source, version, coordinator_epoch, enabled, inspection_generation, configured_by_actor_id
                     ) VALUES ($1, $2, $3, 'main', $4, $5, 'github', 'repo:order-export',
                               'runner-backend', 'ci-backend', 'adapter_observation', 1, 'epoch-1', true, 1, 'supervisor')",
                    &[&TENANT, &PROJECT, &connector_id, &Id::from(1).to_string(), &work_id],
                )
                .await
                .unwrap();
            self.admin
                .execute(
                    "INSERT INTO awr_team.delivery_candidates(
                        tenant_id, project_id, binding_digest, work_id, candidate_id, candidate_version, body_json
                     ) VALUES ($1, $2, $3, $4, $5, '1', $6)",
                    &[
                        &TENANT,
                        &PROJECT,
                        &binding_digest,
                        &work_id,
                        &format!("cand-{work_id}-v2"),
                        &serde_json::to_value(&candidate).unwrap(),
                    ],
                )
                .await
                .unwrap();
            self.admin
                .execute(
                    "INSERT INTO awr_team.delivery_inspections(
                        tenant_id, project_id, id, connector_id, connector_version, generation,
                        binding_digest, selection_version, source_snapshot_id, ownership_version,
                        coordinator_epoch, actor_id, client_id, authority_binding, expires_at
                     ) VALUES ($1, $2, $3, $4, 1, 1, $5, 1, $6, $7, 'epoch-1',
                               'runner-backend', 'ci-backend', repeat('f', 64), clock_timestamp() + interval '1 hour')",
                    &[
                        &TENANT,
                        &PROJECT,
                        &inspection_id,
                        &connector_id,
                        &binding_digest,
                        &active_snapshot,
                        &ownership_version,
                    ],
                )
                .await
                .unwrap();
            self.admin
                .execute(
                    "INSERT INTO awr_team.delivery_inbox(
                        tenant_id, project_id, id, connector_id, event_id, inspection_id,
                        input_digest, state, receipt_json
                     ) VALUES ($1, $2, $3, $4, 'evt-merge-v2', $5, repeat('e', 64), 'applied', '{}'::jsonb)",
                    &[&TENANT, &PROJECT, &inbox_id, &connector_id, &inspection_id],
                )
                .await
                .unwrap();

            let obs_env = DeliveryEnvelope {
                protocol: DELIVERY_PROTOCOL.into(),
                protocol_version: DELIVERY_PROTOCOL_VERSION,
                record: DeliveryRecord::IntegrationObservation(IntegrationObservation {
                    binding: binding.clone(),
                    request_id: None,
                    external_reference: format!("pr:order-export:{work_id}"),
                    outcome: IntegrationOutcome::Applied,
                    result_revision: Some(RevisionRef {
                        resource: "repo:order-export".into(),
                        format: RevisionFormat::GitSha1,
                        value: commit_sha.to_owned(),
                    }),
                    contains_manifest_digest: Some(binding.manifest_digest.clone()),
                    provenance: FactProvenance {
                        source: FactSource::AdapterObservation,
                        reference: format!("github:merge:{commit_sha}"),
                        observed_at_unix_ms: Some(1_700_000_000_000),
                        recorded_at_unix_ms: 1_700_000_000_000,
                    },
                }),
            };
            self.admin
                .execute(
                    "INSERT INTO awr_team.delivery_facts(tenant_id, project_id, id, inbox_id, slot, envelope_json)
                     VALUES ($1, $2, $3, $4, 'slot-merge', $5)",
                    &[
                        &TENANT,
                        &PROJECT,
                        &obs_fact_id,
                        &inbox_id,
                        &serde_json::to_value(&obs_env).unwrap(),
                    ],
                )
                .await
                .unwrap();
            self.admin
                .execute(
                    "INSERT INTO awr_team.delivery_fact_heads(
                        tenant_id, project_id, connector_id, work_id, slot, generation, fact_id
                     ) VALUES ($1, $2, $3, $4, 'slot-merge', 1, $5)",
                    &[&TENANT, &PROJECT, &connector_id, &work_id, &obs_fact_id],
                )
                .await
                .unwrap();
        }
    }
}

async fn order_export_phase_1_2(f: &order_export_env::OrderExportFixture) -> (String, Value) {
    use order_export_env::*;

    // -----------------------------------------------------------------------
    // Step 1 & 2: Unified Dispatch + Free-Pool Claim + Dependency Blocking
    // -----------------------------------------------------------------------
    let p_backend_sup = f.prepare(SUPERVISOR_TOKEN, "backend-retry").await;
    assert_eq!(
        p_backend_sup["data"]["visible_contract"]["acceptance"],
        json!([
            "1h retry window measured from first failure",
            "cancel immediately stops file generation even on late callback",
            "idempotent single artifact per export request"
        ])
    );

    // Supervisor actively assigns `backend-retry` to Developer A (`dev-a`).
    let assigned = f
        .exec(
            SUPERVISOR_TOKEN,
            "backend-retry",
            "oer-assign-backend",
            "task.assign",
            json!({
                "assignee_person_id": "dev-a",
                "expected_responsibility_version": p_backend_sup["data"]["responsibility"]["version"],
            }),
        )
        .await
        .unwrap();
    assert_eq!(
        assigned["receipt"]["data"]["coordination_claim_acquired"],
        false
    );
    assert_eq!(assigned["current_responsibility"]["owner"], "dev-a");

    // Developer A accepts assignment via Client 1 (`grok-cli`).
    let grok_sess = f
        .start_sess(DEV_A_GROK_TOKEN, "backend-retry", "oer-grok-sess")
        .await;
    let p_grok = f.prepare(DEV_A_GROK_TOKEN, "backend-retry").await;
    let grok_claim = f
        .exec(
            DEV_A_GROK_TOKEN,
            "backend-retry",
            "oer-accept-backend",
            "task.accept_assignment",
            json!({
                "session_id": grok_sess,
                "expected_session_version": "1",
                "expected_responsibility_version": p_grok["data"]["responsibility"]["version"],
                "expected_work_version": p_grok["data"]["runtime"]["work_version"].as_str().unwrap_or("0"),
                "assignment_request_key": p_grok["data"]["responsibility"]["pending"]["transfer_request_key"],
                "ttl_seconds": 600,
            }),
        )
        .await
        .unwrap();
    assert!(grok_claim["current_responsibility"]["pending"].is_null());
    assert_eq!(
        grok_claim["current_responsibility"]["current_executor"]["agent_id"],
        "dev-a-grok"
    );
    let grok_claim_data = grok_claim["receipt"]["data"].clone();
    assert_eq!(grok_claim_data["fence"], "1");

    // Developer B claims `frontend-ui` from the free pool in parallel (disjoint scope succeeds!).
    let dev_b_sess = f
        .start_sess(DEV_B_TOKEN, "frontend-ui", "oer-devb-sess")
        .await;
    let p_front = f.prepare(DEV_B_TOKEN, "frontend-ui").await;
    let front_claim = f
        .exec_ok(
            DEV_B_TOKEN,
            "frontend-ui",
            "oer-claim-frontend",
            "task.claim_available",
            json!({
                "session_id": dev_b_sess,
                "expected_session_version": "1",
                "expected_responsibility_version": p_front["data"]["responsibility"]["version"],
                "expected_work_version": p_front["data"]["runtime"]["work_version"].as_str().unwrap_or("0"),
                "ttl_seconds": 600,
            }),
        )
        .await;
    assert_eq!(front_claim["state"], "active");

    // Verify `integration-verify` is blocked waiting on `backend-retry` dependency.
    let mut dep_q = make_query("dependencies.list");
    dep_q.work_id = Some("integration-verify".into());
    let dep_before = f
        .reads
        .query(TENANT, PROJECT, RUNNER_INTEGRATION_TOKEN, dep_q.clone())
        .await
        .unwrap()["data"]["items"][0]
        .clone();
    assert!(dep_before["adopted_version"].is_null());
    assert!(dep_before["adoption_valid"].is_null());
    assert_eq!(dep_before["validity"], "unavailable");

    // Attempting to claim `integration-verify` before `backend-retry` V1 adoption fails
    // right at claim admission (`MissingDependency`).
    let int_block_sess = f
        .start_sess(
            RUNNER_INTEGRATION_TOKEN,
            "integration-verify",
            "oer-int-blocked-sess",
        )
        .await;
    let p_int_blk = f
        .prepare(RUNNER_INTEGRATION_TOKEN, "integration-verify")
        .await;
    let blocked_claim = f
        .exec(
            RUNNER_INTEGRATION_TOKEN,
            "integration-verify",
            "oer-int-blk-claim",
            "claim.acquire",
            json!({
                "session_id": int_block_sess,
                "expected_session_version": "1",
                "expected_work_version": p_int_blk["data"]["runtime"]["work_version"].as_str().unwrap_or("0"),
                "ttl_seconds": 600,
            }),
        )
        .await;
    assert!(
        matches!(blocked_claim, Err(PgError::MissingDependency)),
        "integration-verify claim.acquire must fail with MissingDependency before adoption, got {blocked_claim:?}"
    );
    let blocked_pool = f
        .exec(
            RUNNER_INTEGRATION_TOKEN,
            "integration-verify",
            "oer-int-blk-pool",
            "task.claim_available",
            json!({
                "session_id": int_block_sess,
                "expected_session_version": "1",
                "expected_responsibility_version": p_int_blk["data"]["responsibility"]["version"],
                "expected_work_version": p_int_blk["data"]["runtime"]["work_version"].as_str().unwrap_or("0"),
                "ttl_seconds": 600,
            }),
        )
        .await;
    assert!(
        matches!(blocked_pool, Err(PgError::MissingDependency)),
        "integration-verify task.claim_available must fail with MissingDependency before adoption, got {blocked_pool:?}"
    );

    (grok_sess, grok_claim_data)
}

async fn order_export_phase_3(
    f: &order_export_env::OrderExportFixture,
    grok_sess: &str,
    grok_claim_data: &Value,
) {
    use order_export_env::*;

    // -----------------------------------------------------------------------
    // Step 3: Lost Receipt Injection + Cross-Agent Handoff + Stale Fence
    // -----------------------------------------------------------------------
    let p_ckpt = f.prepare(DEV_A_GROK_TOKEN, "backend-retry").await;
    let ckpt_cmd = make_command(
        &p_ckpt,
        "export-retry-ckpt-1",
        "session.checkpoint",
        json!({
            "session_id": grok_sess,
            "expected_session_version": "1",
            "context_hash": p_ckpt["data"]["context_hash"],
            "next_action": "Implement 1h retry window and cancel guard",
            "open_loops": ["Verify late callback cancellation"],
            "claim_id": grok_claim_data["claim_id"],
            "expected_fence": grok_claim_data["fence"],
            "expected_lease_version": grok_claim_data["lease_version"],
        }),
    );
    let ckpt_committed = f
        .reads
        .commands()
        .execute(TENANT, PROJECT, DEV_A_GROK_TOKEN, ckpt_cmd.clone())
        .await
        .unwrap();
    assert_eq!(ckpt_committed["replayed"], false);
    let ckpt_count_after: i64 = f
        .admin
        .query_one("SELECT count(*) FROM awr_team.checkpoints", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(ckpt_count_after, 1);

    // Client 2 (`codex-cli`, bound to the SAME person `dev-a`) inspects `"export-retry-ckpt-1"`.
    let mut inspect_q = make_query("command.inspect");
    inspect_q.work_id = Some("backend-retry".into());
    inspect_q.request_id = Some("export-retry-ckpt-1".into());
    let cross_inspect = f
        .reads
        .query(TENANT, PROJECT, DEV_A_CODEX_TOKEN, inspect_q)
        .await
        .unwrap();
    assert_eq!(cross_inspect["data"]["state"], "committed_by_other_client");
    assert_eq!(cross_inspect["data"]["replayable_by_caller"], false);
    assert!(cross_inspect["data"].get("receipt").is_none());
    assert!(
        !cross_inspect
            .to_string()
            .contains("Implement 1h retry window")
    );
    let ckpt_count_after_inspect: i64 = f
        .admin
        .query_one("SELECT count(*) FROM awr_team.checkpoints", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(
        ckpt_count_after_inspect, 1,
        "cross-client inspect must create ZERO duplicate checkpoints"
    );

    // Exact replay on Client 1 returns `replayed: true` with zero duplicate rows.
    let ckpt_replayed = f
        .reads
        .commands()
        .execute(TENANT, PROJECT, DEV_A_GROK_TOKEN, ckpt_cmd.clone())
        .await
        .unwrap();
    assert_eq!(ckpt_replayed["replayed"], true);
    assert_eq!(ckpt_replayed["receipt"], ckpt_committed["receipt"]);
    let ckpt_count_after_replay: i64 = f
        .admin
        .query_one("SELECT count(*) FROM awr_team.checkpoints", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(ckpt_count_after_replay, 1);

    // Mutated payload with same `request_id` on Client 1 returns `IdempotencyConflict`.
    let mut mutated_ckpt = ckpt_cmd.clone();
    mutated_ckpt.args["next_action"] = json!("Mutated payload must conflict");
    assert!(matches!(
        f.reads
            .commands()
            .execute(TENANT, PROJECT, DEV_A_GROK_TOKEN, mutated_ckpt)
            .await,
        Err(PgError::IdempotencyConflict)
    ));

    // Formal two-phase handoff from Client 1 (`grok-cli`) to Client 2 (`codex-cli`).
    let codex_sess = f
        .start_sess(DEV_A_CODEX_TOKEN, "backend-retry", "oer-codex-sess")
        .await;
    let now_ms = server_now_ms(&f.admin).await;
    let ho_proposed = f
        .exec_ok(
            DEV_A_GROK_TOKEN,
            "backend-retry",
            "oer-ho-propose-1",
            "handoff.propose",
            json!({
                "session_id": grok_sess,
                "expected_session_version": "2",
                "handoff_id": "ho-grok-to-codex",
                "kind": "execution",
                "to_person_id": "dev-a",
                "proposed_successor": {
                    "kind": "agent_run",
                    "person_id": "dev-a",
                    "agent_id": "dev-a-codex",
                    "binding_id": "bind-dev-a-codex"
                },
                "proposer_fence": grok_claim_data["fence"],
                "now_ms": now_ms,
            }),
        )
        .await;
    assert_eq!(ho_proposed["status"], "proposed");

    let ho_inspected = f
        .exec_ok(
            DEV_A_CODEX_TOKEN,
            "backend-retry",
            "oer-ho-inspect-1",
            "handoff.inspect",
            json!({
                "session_id": codex_sess,
                "expected_session_version": "1",
                "handoff_id": "ho-grok-to-codex",
                "expected_handoff_version": ho_proposed["version"],
                "inspector_person_id": "dev-a",
                "now_ms": now_ms,
            }),
        )
        .await;
    assert_eq!(ho_inspected["status"], "inspected");
    assert_eq!(ho_inspected["inspection_request_id"], "oer-ho-inspect-1");

    let ho_accepted = f
        .exec_ok(
            DEV_A_CODEX_TOKEN,
            "backend-retry",
            "oer-ho-accept-1",
            "handoff.accept",
            json!({
                "session_id": codex_sess,
                "expected_session_version": "1",
                "handoff_id": "ho-grok-to-codex",
                "expected_handoff_version": ho_inspected["version"],
                "acceptor_person_id": "dev-a",
                "successor_execution": {
                    "kind": "agent_run",
                    "person_id": "dev-a",
                    "agent_id": "dev-a-codex",
                    "binding_id": "bind-dev-a-codex"
                },
                "expected_current_fence": grok_claim_data["fence"],
                "inspection_request_id": "oer-ho-inspect-1",
                "now_ms": now_ms,
            }),
        )
        .await;
    assert_eq!(ho_accepted["status"], "accepted");

    // Old Client 1 (`grok-cli`) trying to checkpoint with its stale fence MUST fail with `StaleFence`!
    let p_stale = f.prepare(DEV_A_GROK_TOKEN, "backend-retry").await;
    let stale_explicit = f
        .exec(
            DEV_A_GROK_TOKEN,
            "backend-retry",
            "oer-grok-stale-explicit",
            "session.checkpoint",
            json!({
                "session_id": grok_sess,
                "expected_session_version": "2",
                "context_hash": p_stale["data"]["context_hash"],
                "next_action": "stale write after handoff",
                "open_loops": [],
                "claim_id": grok_claim_data["claim_id"],
                "expected_fence": grok_claim_data["fence"],
                "expected_lease_version": grok_claim_data["lease_version"],
            }),
        )
        .await;
    assert!(
        matches!(stale_explicit, Err(PgError::StaleFence)),
        "expected StaleFence on old Client 1 explicit checkpoint, got {stale_explicit:?}"
    );
    let stale_implicit = f
        .exec(
            DEV_A_GROK_TOKEN,
            "backend-retry",
            "oer-grok-stale-implicit",
            "session.checkpoint",
            json!({
                "session_id": grok_sess,
                "expected_session_version": "2",
                "context_hash": p_stale["data"]["context_hash"],
                "next_action": "implicit stale write after handoff",
                "open_loops": [],
            }),
        )
        .await;
    assert!(
        matches!(stale_implicit, Err(PgError::StaleFence)),
        "expected StaleFence on old Client 1 implicit checkpoint, got {stale_implicit:?}"
    );

    // Client 2 (`codex-cli`) claims at the new fence, checkpoints, and hands off execution
    // to Developer A's trusted CI runner (`runner-backend`) for attested V1 build & verification.
    let p_codex = f.prepare(DEV_A_CODEX_TOKEN, "backend-retry").await;
    let codex_claim = f
        .exec_ok(
            DEV_A_CODEX_TOKEN,
            "backend-retry",
            "oer-codex-claim",
            "claim.acquire",
            json!({
                "session_id": codex_sess,
                "expected_session_version": "1",
                "expected_work_version": p_codex["data"]["runtime"]["work_version"].as_str().unwrap_or("0"),
                "ttl_seconds": 600,
            }),
        )
        .await;
    let p_codex = f.prepare(DEV_A_CODEX_TOKEN, "backend-retry").await;
    f.exec_ok(
        DEV_A_CODEX_TOKEN,
        "backend-retry",
        "oer-codex-ckpt",
        "session.checkpoint",
        json!({
            "session_id": codex_sess,
            "expected_session_version": "1",
            "context_hash": p_codex["data"]["context_hash"],
            "next_action": "Hand off to trusted CI runner for V1 verification",
            "open_loops": [],
            "claim_id": codex_claim["claim_id"],
            "expected_fence": codex_claim["fence"],
            "expected_lease_version": codex_claim["lease_version"],
        }),
    )
    .await;
    let runner_be_ho_sess = f
        .start_sess(RUNNER_BACKEND_TOKEN, "backend-retry", "oer-rbe-ho-sess")
        .await;
    let now_ms = server_now_ms(&f.admin).await;
    let ho_ci_prop = f
        .exec_ok(
            DEV_A_CODEX_TOKEN,
            "backend-retry",
            "oer-ho-to-ci-propose",
            "handoff.propose",
            json!({
                "session_id": codex_sess,
                "expected_session_version": "2",
                "handoff_id": "ho-codex-to-ci",
                "kind": "execution",
                "to_person_id": "dev-a",
                "proposed_successor": {
                    "kind": "agent_run",
                    "person_id": "dev-a",
                    "agent_id": "runner-backend",
                    "binding_id": "bind-runner-backend"
                },
                "proposer_fence": codex_claim["fence"],
                "now_ms": now_ms,
            }),
        )
        .await;
    let ho_ci_insp = f
        .exec_ok(
            RUNNER_BACKEND_TOKEN,
            "backend-retry",
            "oer-ho-to-ci-inspect",
            "handoff.inspect",
            json!({
                "session_id": runner_be_ho_sess,
                "expected_session_version": "1",
                "handoff_id": "ho-codex-to-ci",
                "expected_handoff_version": ho_ci_prop["version"],
                "inspector_person_id": "dev-a",
                "now_ms": now_ms,
            }),
        )
        .await;
    f.exec_ok(
        RUNNER_BACKEND_TOKEN,
        "backend-retry",
        "oer-ho-to-ci-accept",
        "handoff.accept",
        json!({
            "session_id": runner_be_ho_sess,
            "expected_session_version": "1",
            "handoff_id": "ho-codex-to-ci",
            "expected_handoff_version": ho_ci_insp["version"],
            "acceptor_person_id": "dev-a",
            "successor_execution": {
                "kind": "agent_run",
                "person_id": "dev-a",
                "agent_id": "runner-backend",
                "binding_id": "bind-runner-backend"
            },
            "expected_current_fence": codex_claim["fence"],
            "inspection_request_id": "oer-ho-to-ci-inspect",
            "now_ms": now_ms,
        }),
    )
    .await;
}

async fn order_export_phase_4(f: &order_export_env::OrderExportFixture) {
    use order_export_env::*;

    // -----------------------------------------------------------------------
    // Step 4: API V1 Delivery -> Adoption -> V2 Selective Invalidation
    // -----------------------------------------------------------------------
    let (v1_receipt, v1_sha) = f
        .complete_work_independently(
            RUNNER_BACKEND_TOKEN,
            "backend-retry",
            &["src/export/retry"],
            &["src/export/retry/worker.rs", "src/export/retry/cancel.rs"],
            &["cargo.test.export_retry"],
            "order-export-retry-api-v1-artifact",
            "v1-backend",
        )
        .await;
    let v1_receipt_id = v1_receipt["receipt_id"].as_str().unwrap().to_owned();

    // Publish approved V1 exports to both `integration-verify` (CurrentContract)
    // and `pinned-consumer` (FixedDelivery).
    let pub_sess = f
        .start_sess(SUPERVISOR_TOKEN, "backend-retry", "oer-pub-v1-sess")
        .await;
    let export_int = f
        .publish_export(
            &pub_sess,
            "integration-verify",
            &v1_receipt_id,
            &v1_sha,
            "oer-export-v1-int",
        )
        .await;
    let export_pin = f
        .publish_export(
            &pub_sess,
            "pinned-consumer",
            &v1_receipt_id,
            &v1_sha,
            "oer-export-v1-pin",
        )
        .await;

    // Both consumers adopt V1 and complete V1 cleanly.
    let adopt_int_sess = f
        .start_sess(
            RUNNER_INTEGRATION_TOKEN,
            "integration-verify",
            "oer-adopt-int-v1-sess",
        )
        .await;
    let adopt_int = f
        .adopt_export(
            RUNNER_INTEGRATION_TOKEN,
            "integration-verify",
            &adopt_int_sess,
            &export_int,
            "oer-adopt-int-v1",
        )
        .await;
    assert_eq!(adopt_int["execution_authorized"], false);

    let adopt_pin_sess = f
        .start_sess(
            RUNNER_PINNED_TOKEN,
            "pinned-consumer",
            "oer-adopt-pin-v1-sess",
        )
        .await;
    let adopt_pin = f
        .adopt_export(
            RUNNER_PINNED_TOKEN,
            "pinned-consumer",
            &adopt_pin_sess,
            &export_pin,
            "oer-adopt-pin-v1",
        )
        .await;
    assert_eq!(adopt_pin["execution_authorized"], false);

    f.complete_work_independently(
        RUNNER_INTEGRATION_TOKEN,
        "integration-verify",
        &["tests/export_e2e"],
        &["tests/export_e2e/retry_test.rs"],
        &["e2e.test.export_retry"],
        "integration-verify-v1-passed",
        "v1-integration",
    )
    .await;
    f.complete_work_independently(
        RUNNER_PINNED_TOKEN,
        "pinned-consumer",
        &["tests/export_pinned"],
        &["tests/export_pinned/v1_compat.rs"],
        &["pinned.test.export_v1"],
        "pinned-consumer-v1-passed",
        "v1-pinned",
    )
    .await;

    let pinned_before_v2 = f.work_runtime("pinned-consumer").await;
    let frontend_before_v2 = f.work_runtime("frontend-ui").await;
    assert_eq!(pinned_before_v2.0, "completed");
    assert_eq!(frontend_before_v2.0, "claimed");

    // Upstream updates `backend-retry` contract V1 -> V2 (adding status field contract criterion).
    let mut v2_bundle = f.bundle.clone();
    v2_bundle
        .contracts
        .iter_mut()
        .find(|c| c.contract.work_id.as_str() == "backend-retry")
        .unwrap()
        .contract
        .acceptance
        .push("export status payload includes cancel_state and retry_deadline".into());
    v2_bundle.validate(PROJECT).unwrap();
    ingest_approve_activate_bundle(
        &f.sources,
        TENANT,
        PROJECT,
        "supervisor",
        "reviewer-human",
        "supervisor",
        &v2_bundle,
        "workstreams/6",
    )
    .await;

    // Verify selective invalidation:
    // - `integration-verify` (CurrentContract) is selectively reopened (`unclaimed`) with exact reason.
    // - `pinned-consumer` (FixedDelivery) remains `completed` & valid.
    // - `frontend-ui` (independent workstream) is completely untouched.
    let (int_state, int_sel, _) = f.work_runtime("integration-verify").await;
    assert_eq!(int_state, "unclaimed");
    assert!(int_sel.is_none());
    let int_prep_after = f
        .prepare(RUNNER_INTEGRATION_TOKEN, "integration-verify")
        .await;
    assert_eq!(
        int_prep_after["data"]["adopted_dependencies"][0]["valid"],
        false
    );
    assert_eq!(
        int_prep_after["data"]["adopted_dependencies"][0]["needs_readoption"],
        true
    );
    assert_eq!(
        int_prep_after["data"]["adopted_dependencies"][0]["invalidation_reason"],
        "upstream_contract_changed"
    );

    assert_eq!(f.work_runtime("pinned-consumer").await, pinned_before_v2);
    let pin_prep_after = f.prepare(RUNNER_PINNED_TOKEN, "pinned-consumer").await;
    assert_eq!(
        pin_prep_after["data"]["adopted_dependencies"][0]["valid"],
        true
    );
    assert_eq!(
        pin_prep_after["data"]["adopted_dependencies"][0]["invalidation_reason"],
        Value::Null
    );

    assert_eq!(f.work_runtime("frontend-ui").await, frontend_before_v2);

    let invalidation_audit = f.latest_invalidation_event("backend-retry").await;
    assert_eq!(
        invalidation_audit["body"]["reason"],
        "upstream_contract_changed"
    );
    assert_eq!(
        invalidation_audit["reevaluate"],
        json!(["integration-verify"])
    );
    assert_eq!(
        invalidation_audit["leave_valid"],
        json!(["pinned-consumer"])
    );
    assert!(
        invalidation_audit["unaffected"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "frontend-ui"),
        "frontend-ui must appear in unaffected list: {invalidation_audit}"
    );
}

async fn order_export_phase_5(f: &order_export_env::OrderExportFixture) {
    use order_export_env::*;

    // -----------------------------------------------------------------------
    // Step 5: Independent Review Return -> File-Level Re-Review -> 5 Separate Facts
    // -----------------------------------------------------------------------
    // Confirm old V1 approval is invalidated/archived relative to V2's new contract hash.
    let five_before_v2 = f
        .releases
        .five_fact_projection(TENANT, PROJECT, "backend-retry")
        .await
        .unwrap();
    assert_eq!(
        five_before_v2.approved.status,
        ApprovedFactStatus::Invalidated,
        "V1 approval must be invalidated under V2 contract hash"
    );

    // V2 Round 1: touches both `src/export/retry/cancel.rs` and `src/export/retry/worker.rs`.
    let (r1_runner_sess, ev_v2_r1, _, _) = f
        .run_trusted_execution_and_submit_evidence(
            RUNNER_BACKEND_TOKEN,
            "backend-retry",
            &["src/export/retry"],
            &["src/export/retry/cancel.rs", "src/export/retry/worker.rs"],
            &["cargo.test.export_retry"],
            "backend-retry-v2-attempt-1",
            "v2-r1",
        )
        .await;
    let round_v2_1 = f
        .exec_ok(
            RUNNER_BACKEND_TOKEN,
            "backend-retry",
            "v2-r1-open",
            "review.open",
            json!({
                "session_id": r1_runner_sess,
                "expected_session_version": "1",
                "evidence_id": ev_v2_r1,
            }),
        )
        .await;
    let rev_v2_sess = f
        .start_sess(REVIEWER_TOKEN, "backend-retry", "v2-rev-sess")
        .await;
    let sup_v2_sess = f
        .start_sess(SUPERVISOR_TOKEN, "backend-retry", "v2-sup-sess")
        .await;

    // Independent Reviewer rejects with a blocking finding ("File still generated after cancellation").
    let ret_v2_1 = f
        .exec_ok(
            REVIEWER_TOKEN,
            "backend-retry",
            "v2-r1-return",
            "review.return",
            json!({
                "session_id": rev_v2_sess,
                "expected_session_version": "1",
                "round_id": round_v2_1["round_id"],
                "reason": "File still generated after cancellation on late callback",
                "findings": [{
                    "finding_key": "F-CANCEL-LATE",
                    "summary": "File still generated after cancellation",
                    "criterion": "cancel immediately stops file generation even on late callback",
                    "counterexample": {
                        "given": "an export job is cancelled before the async worker finishes",
                        "when": "the late retry callback fires",
                        "then": "the worker still writes the output CSV artifact"
                    }
                }]
            }),
        )
        .await;
    assert_eq!(ret_v2_1["state"], "rejected");
    assert_eq!(ret_v2_1["findings"]["recorded"][0]["severity"], "blocking");

    // Completing V2 with rejected evidence must fail (old V1 approval cannot satisfy V2).
    let prem_complete = f
        .exec(
            SUPERVISOR_TOKEN,
            "backend-retry",
            "v2-premature-complete",
            "work.complete",
            json!({
                "session_id": sup_v2_sess,
                "expected_session_version": "1",
                "evidence_id": ev_v2_r1,
                "context_complete": true,
            }),
        )
        .await;
    assert!(
        matches!(
            prem_complete,
            Err(PgError::ReviewRequired | PgError::FindingsBlock { .. })
        ),
        "V2 completion must be rejected while blocking finding is open: {prem_complete:?}"
    );

    // Rework Round 1 -> Developer A fixes ONLY `src/export/retry/cancel.rs`.
    f.exec_ok(
        RUNNER_BACKEND_TOKEN,
        "backend-retry",
        "v2-rework-1",
        "work.rework",
        json!({
            "session_id": r1_runner_sess,
            "expected_session_version": "1",
            "round_id": round_v2_1["round_id"],
            "note": "Re-check cancellation state atomically in src/export/retry/cancel.rs",
        }),
    )
    .await;

    let (r2_runner_sess, ev_v2_r2, _, _) = f
        .run_trusted_execution_and_submit_evidence(
            RUNNER_BACKEND_TOKEN,
            "backend-retry",
            &["src/export/retry"],
            &["src/export/retry/cancel.rs"],
            &["cargo.test.export_retry"],
            "backend-retry-v2-attempt-2-cancel-fixed",
            "v2-r2",
        )
        .await;
    let round_v2_2 = f
        .exec_ok(
            RUNNER_BACKEND_TOKEN,
            "backend-retry",
            "v2-r2-open",
            "review.open",
            json!({
                "session_id": r2_runner_sess,
                "expected_session_version": "1",
                "evidence_id": ev_v2_r2,
            }),
        )
        .await;
    assert_eq!(
        round_v2_2["re_review"]["changed_files"],
        json!(["src/export/retry/cancel.rs"])
    );

    // File-level re-review scope check:
    // - Non-security Delta finding on untouched `src/export/retry/worker.rs` is downgraded to `deferred`.
    // - Security finding on untouched `src/export/retry/worker.rs` ALWAYS remains `blocking`.
    let ret_v2_2 = f
        .exec_ok(
            REVIEWER_TOKEN,
            "backend-retry",
            "v2-r2-return-scope-check",
            "review.return",
            json!({
                "session_id": rev_v2_sess,
                "expected_session_version": "1",
                "round_id": round_v2_2["round_id"],
                "reason": "Untouched worker.rs security check required; style suggestion deferred",
                "findings": [
                    {
                        "finding_key": "F-UNTOUCHED-STYLE",
                        "summary": "Extract retry delay helper in untouched worker.rs",
                        "criterion": "1h retry window measured from first failure",
                        "counterexample": {
                            "given": "worker.rs was untouched in round 2",
                            "when": "reviewing delta scope",
                            "then": "non-security finding on untouched file must be deferred"
                        },
                        "scope": {"kind": "delta", "path": "src/export/retry/worker.rs"}
                    },
                    {
                        "finding_key": "F-SEC-EXPORT-PATH",
                        "summary": "Unvalidated export filename allows path traversal in worker.rs",
                        "risk": {
                            "kind": "security",
                            "reasoning": "Export job name interpolated into output file path without sanitization"
                        },
                        "scope": {"kind": "delta", "path": "src/export/retry/worker.rs"}
                    }
                ]
            }),
        )
        .await;
    assert_eq!(ret_v2_2["state"], "rejected");
    assert_eq!(
        ret_v2_2["findings"]["recorded"][0]["finding_key"],
        "F-UNTOUCHED-STYLE"
    );
    assert_eq!(
        ret_v2_2["findings"]["recorded"][0]["severity"],
        "non_blocking"
    );
    assert_eq!(
        ret_v2_2["findings"]["recorded"][0]["disposition"],
        "deferred"
    );
    assert_eq!(
        ret_v2_2["findings"]["recorded"][1]["finding_key"],
        "F-SEC-EXPORT-PATH"
    );
    assert_eq!(ret_v2_2["findings"]["recorded"][1]["severity"], "blocking");
    assert_eq!(
        ret_v2_2["findings"]["recorded"][1]["disposition"],
        "returns_work"
    );

    // Reaching 2 returns triggers the rework escalation; authorized Supervisor resolves it
    // with `increase_budget` to allow Round 3 fix for the security finding.
    let escalation_id = ret_v2_2["rework_escalation"]["escalation_id"]
        .as_str()
        .expect("2nd rejection must create a rework escalation")
        .to_owned();
    let esc_resolved = f
        .reads
        .commands()
        .resolve_rework_escalation(
            TENANT,
            PROJECT,
            SUPERVISOR_TOKEN,
            &escalation_id,
            "increase_budget",
            "Approved extra round to fix security path traversal finding",
        )
        .await
        .unwrap();
    assert_eq!(esc_resolved.status, "resolved");

    // Round 3: apply security fix, submit evidence, open review, Independent Reviewer approves.
    f.exec_ok(
        RUNNER_BACKEND_TOKEN,
        "backend-retry",
        "v2-rework-2",
        "work.rework",
        json!({
            "session_id": r2_runner_sess,
            "expected_session_version": "1",
            "round_id": round_v2_2["round_id"],
            "note": "Sanitize export path in worker.rs and verify cancel.rs guard",
        }),
    )
    .await;
    let (r3_runner_sess, ev_v2_r3, _, _) = f
        .run_trusted_execution_and_submit_evidence(
            RUNNER_BACKEND_TOKEN,
            "backend-retry",
            &["src/export/retry"],
            &["src/export/retry/cancel.rs", "src/export/retry/worker.rs"],
            &["cargo.test.export_retry"],
            "backend-retry-v2-final-verified",
            "v2-r3",
        )
        .await;
    let round_v2_3 = f
        .exec_ok(
            RUNNER_BACKEND_TOKEN,
            "backend-retry",
            "v2-r3-open",
            "review.open",
            json!({
                "session_id": r3_runner_sess,
                "expected_session_version": "1",
                "evidence_id": ev_v2_r3,
            }),
        )
        .await;
    let approved_v2 = f
        .exec_ok(
            REVIEWER_TOKEN,
            "backend-retry",
            "v2-r3-accept",
            "review.accept",
            json!({
                "session_id": rev_v2_sess,
                "expected_session_version": "1",
                "round_id": round_v2_3["round_id"],
                "reason": "Cancellation guard and path sanitization verified",
                "resolutions": [
                    {
                        "finding_key": "F-CANCEL-LATE",
                        "resolution": "cancel.rs re-checks cancellation state under lock before file write"
                    },
                    {
                        "finding_key": "F-SEC-EXPORT-PATH",
                        "resolution": "worker.rs validates export artifact key against safe path allowlist"
                    }
                ]
            }),
        )
        .await;
    assert_eq!(approved_v2["state"], "approved");
    assert_eq!(approved_v2["independence_kind"], "team_independent");

    let v2_complete = f
        .exec_ok(
            SUPERVISOR_TOKEN,
            "backend-retry",
            "v2-complete",
            "work.complete",
            json!({
                "session_id": sup_v2_sess,
                "expected_session_version": "1",
                "evidence_id": ev_v2_r3,
                "context_complete": true,
            }),
        )
        .await;
    let v2_contract_hash = v2_complete["contract_hash"].as_str().unwrap().to_owned();
    let v2_receipt_id = v2_complete["receipt_id"].as_str().unwrap().to_owned();

    // Verify 5 separate facts: record adapter merge observation -> Merged == Satisfied,
    // ReleasedOrDelivered == Pending, goal_closable == false!
    f.record_adapter_merge_observation(
        "backend-retry",
        &v2_contract_hash,
        vec!["cargo.test.export_retry".into()],
        &"2".repeat(40),
    )
    .await;
    let five_merged_not_released = f
        .releases
        .five_fact_projection(TENANT, PROJECT, "backend-retry")
        .await
        .unwrap();
    assert_eq!(
        five_merged_not_released.implemented.status,
        ImplementedFactStatus::Satisfied
    );
    assert_eq!(
        five_merged_not_released.verified.status,
        VerifiedFactStatus::Satisfied
    );
    assert_eq!(
        five_merged_not_released.approved.status,
        ApprovedFactStatus::Satisfied
    );
    assert_eq!(
        five_merged_not_released.merged.status,
        MergedFactStatus::Satisfied
    );
    assert_eq!(
        five_merged_not_released.released_or_delivered.status,
        ReleasedFactStatus::Pending,
        "merged must NEVER imply released_or_delivered"
    );
    assert!(!five_merged_not_released.goal_closable);
    assert_eq!(
        five_merged_not_released.missing_required_stages,
        vec![CompletionStage::ReleasedOrDelivered]
    );

    // Record production release -> ReleasedOrDelivered == Satisfied & goal_closable == true!
    f.releases
        .record_release(&RecordReleaseRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            work_id: "backend-retry".into(),
            completion_receipt_id: Some(v2_receipt_id),
            target_environment: "production".into(),
            recipient: Some("order-export-service".into()),
            release_version: "v2.0.0".into(),
            artifact_digest: sha256_hex(b"backend-retry-v2-final-verified"),
            delivery_receipt_ref: "deploy://prod/order-export/v2.0.0".into(),
            post_release_check_status: PostReleaseCheckStatus::Passed,
            trust_level: ReleaseTrustLevel::AdapterObservation,
            automatically_verified: true,
            recorded_by_actor_id: "runner-backend".into(),
            reason: None,
        })
        .await
        .unwrap();
    let five_after_release = f
        .releases
        .five_fact_projection(TENANT, PROJECT, "backend-retry")
        .await
        .unwrap();
    assert_eq!(
        five_after_release.released_or_delivered.status,
        ReleasedFactStatus::Satisfied
    );
    assert_eq!(
        five_after_release
            .released_or_delivered
            .current_effective_version
            .as_deref(),
        Some("v2.0.0")
    );
    assert!(five_after_release.goal_closable);
    assert!(five_after_release.missing_required_stages.is_empty());
}

async fn order_export_phase_6(f: &order_export_env::OrderExportFixture) {
    use order_export_env::*;

    // -----------------------------------------------------------------------
    // Step 6: Revocable Lesson Reuse (Hit / Unrelated / Inapplicable / Revoked)
    // -----------------------------------------------------------------------
    let lesson_sess = f
        .start_sess(DEV_A_CODEX_TOKEN, "backend-retry", "oer-lesson-sess")
        .await;
    let lesson_id = f
        .exec_ok(
            DEV_A_CODEX_TOKEN,
            "backend-retry",
            "oer-lesson-propose",
            "lesson.propose",
            json!({
                "session_id": lesson_sess,
                "expected_session_version": "1",
                "content": {
                    "title": "Re-check cancellation state before irreversible file write",
                    "original_words": "Re-check cancellation state before irreversible file write",
                    "when_to_use": "Before flushing export files in async retry workers",
                    "not_applicable": "Read-only export status queries or pure UI components",
                    "observed_result": "Zero orphan CSV files generated after late cancellation callbacks",
                    "scope": {
                        "path_prefixes": ["src/export/retry"],
                        "task_tags": [],
                    },
                    "dependencies": {
                        "documents": [],
                        "decision_ids": [],
                    },
                }
            }),
        )
        .await["lesson_id"]
        .as_str()
        .unwrap()
        .to_owned();
    f.exec_ok(
        DEV_A_CODEX_TOKEN,
        "backend-retry",
        "oer-lesson-confirm",
        "lesson.confirm",
        json!({
            "session_id": lesson_sess,
            "expected_session_version": "1",
            "lesson_id": lesson_id,
            "expected_lesson_version": "1",
        }),
    )
    .await;

    // Also propose & confirm a second lesson to verify the `not_applicable` disposition path cleanly.
    let na_lesson_id = f
        .exec_ok(
            DEV_A_CODEX_TOKEN,
            "backend-retry",
            "oer-lesson-na-propose",
            "lesson.propose",
            json!({
                "session_id": lesson_sess,
                "expected_session_version": "1",
                "content": {
                    "title": "Use legacy sync export lock file",
                    "original_words": "Legacy sync export lock file pattern",
                    "when_to_use": "Only for synchronous export jobs",
                    "not_applicable": "Async export v2 pipelines",
                    "observed_result": "Serializes legacy sync jobs",
                    "scope": {
                        "path_prefixes": ["src/export/retry"],
                        "task_tags": [],
                    },
                    "dependencies": {
                        "documents": [],
                        "decision_ids": [],
                    },
                }
            }),
        )
        .await["lesson_id"]
        .as_str()
        .unwrap()
        .to_owned();
    f.exec_ok(
        DEV_A_CODEX_TOKEN,
        "backend-retry",
        "oer-lesson-na-confirm",
        "lesson.confirm",
        json!({
            "session_id": lesson_sess,
            "expected_session_version": "1",
            "lesson_id": na_lesson_id,
            "expected_lesson_version": "1",
        }),
    )
    .await;

    // On isolated task `async-export-v2` (scope `src/export/retry`): call `work.prepare` TWICE.
    let prep_async_1 = f.prepare(DEV_A_CODEX_TOKEN, "async-export-v2").await;
    let prep_async_2 = f.prepare(DEV_A_CODEX_TOKEN, "async-export-v2").await;
    for prep in [&prep_async_1, &prep_async_2] {
        let matched = prep["data"]["lessons"]
            .as_array()
            .expect("lessons array must be present on work.prepare");
        let item = matched
            .iter()
            .find(|l| l["lesson_id"] == lesson_id)
            .expect("confirmed lesson must match async-export-v2");
        assert_eq!(item["executable"], false);
        assert_eq!(item["grants_authority"], false);
        assert!(
            item["offer_token"]
                .as_str()
                .is_some_and(|tok| !tok.is_empty()),
            "valid offer_token must be minted on work.prepare"
        );
    }
    let engagements_after_prepare: i64 = f
        .admin
        .query_one("SELECT count(*) FROM awr_team.lesson_engagements", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(
        engagements_after_prepare, 0,
        "work.prepare MUST create ZERO DB rows"
    );

    // On unrelated `frontend-ui` (scope `src/ui/export`): `work.prepare` injects 0 matching lessons!
    let prep_frontend = f.prepare(DEV_A_CODEX_TOKEN, "frontend-ui").await;
    assert_eq!(
        prep_frontend["data"]
            .get("lessons")
            .and_then(Value::as_array)
            .map_or(0, Vec::len),
        0,
        "unrelated frontend-ui must receive 0 matching lessons"
    );

    // Capture a second offer token on `backend-retry` before revocation to test stale token rejection.
    let prep_backend_for_stale = f.prepare(DEV_A_CODEX_TOKEN, "backend-retry").await;
    let stale_offer_token = prep_backend_for_stale["data"]["lessons"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["lesson_id"] == lesson_id)
        .unwrap()["offer_token"]
        .as_str()
        .unwrap()
        .to_owned();

    // Deliver & adopt primary lesson on `async-export-v2`; mark secondary lesson `not_applicable`.
    let async_offer_token = prep_async_2["data"]["lessons"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["lesson_id"] == lesson_id)
        .unwrap()["offer_token"]
        .as_str()
        .unwrap()
        .to_owned();
    let na_offer_token = prep_async_2["data"]["lessons"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["lesson_id"] == na_lesson_id)
        .unwrap()["offer_token"]
        .as_str()
        .unwrap()
        .to_owned();

    // Adopt primary lesson on `async-export-v2` and mark secondary lesson `not_applicable`
    // strictly through the authorized command entrypoint (`WorkstreamCommandStore::execute` ->
    // `lesson.adopt` / `lesson.mark_not_applicable`) with verifiable `offer_token`s.
    let na_async_sess = f
        .start_sess(DEV_A_CODEX_TOKEN, "async-export-v2", "oer-na-async-sess")
        .await;
    let adopt_receipt = f
        .exec_ok(
            DEV_A_CODEX_TOKEN,
            "async-export-v2",
            "oer-adopt-primary-async",
            "lesson.adopt",
            json!({
                "session_id": na_async_sess,
                "expected_session_version": "1",
                "lesson_id": lesson_id,
                "expected_lesson_version": "2",
                "offer_token": async_offer_token,
                "action_ref": "commit-async-v2-cancel-check",
                "note": "Re-checked cancellation state before writing async export file",
            }),
        )
        .await;
    assert_eq!(adopt_receipt["lesson_version"], "2");
    assert_eq!(adopt_receipt["disposition"], "adopted");
    assert_eq!(adopt_receipt["duplicate_engagement"], false);

    // Repeating `lesson.adopt` with a fresh request_id deduplicates cleanly without inflating counts.
    let dup_adopt = f
        .exec_ok(
            DEV_A_CODEX_TOKEN,
            "async-export-v2",
            "oer-adopt-primary-async-dup",
            "lesson.adopt",
            json!({
                "session_id": na_async_sess,
                "expected_session_version": "1",
                "lesson_id": lesson_id,
                "expected_lesson_version": "2",
                "offer_token": async_offer_token,
            }),
        )
        .await;
    assert_eq!(dup_adopt["disposition"], "adopted");
    assert_eq!(dup_adopt["duplicate_engagement"], true);

    let na_receipt = f
        .exec_ok(
            DEV_A_CODEX_TOKEN,
            "async-export-v2",
            "oer-na-mark-async",
            "lesson.mark_not_applicable",
            json!({
                "session_id": na_async_sess,
                "expected_session_version": "1",
                "lesson_id": na_lesson_id,
                "expected_lesson_version": "2",
                "reason": "Async export v2 uses distributed lease instead of legacy sync lock file",
                "offer_token": na_offer_token,
            }),
        )
        .await;
    assert_eq!(na_receipt["lesson_version"], "2");
    assert_eq!(na_receipt["duplicate_feedback"], false);

    // Complete `async-export-v2` via real execution + independent review + `work.complete`.
    f.complete_work_independently(
        RUNNER_ASYNC2_TOKEN,
        "async-export-v2",
        &["src/export/retry"],
        &["src/export/retry/async_v2.rs"],
        &["cargo.test.async_export_v2"],
        "async-export-v2-verified",
        "async-v2",
    )
    .await;

    // Verify `lesson_stats` for primary lesson: delivered=1, adopted=1, completed=1, no HR scoring.
    let stats = f
        .reads
        .lesson_stats(TENANT, PROJECT, DEV_A_CODEX_TOKEN, Some(&lesson_id))
        .await
        .unwrap();
    assert_eq!(stats.delivered_count, 1);
    assert_eq!(stats.adopted_count, 1);
    assert_eq!(stats.outcomes.completed, 1);
    assert!(!stats.use_for_personnel_evaluation);

    let na_stats = f
        .reads
        .lesson_stats(TENANT, PROJECT, DEV_A_CODEX_TOKEN, Some(&na_lesson_id))
        .await
        .unwrap();
    assert_eq!(na_stats.not_applicable_count, 1);
    assert_eq!(na_stats.outcomes.not_adopted, 1);
    assert_eq!(na_stats.outcomes.completed, 0);

    Box::pin(order_export_phase_6_adjust_and_revoke(
        f,
        &lesson_sess,
        &na_async_sess,
        &lesson_id,
        &stale_offer_token,
    ))
    .await;
}

async fn order_export_phase_6_adjust_and_revoke(
    f: &order_export_env::OrderExportFixture,
    lesson_sess: &str,
    na_async_sess: &str,
    lesson_id: &str,
    stale_offer_token: &str,
) {
    use order_export_env::*;
    // Confirm `lesson.adjust` works via the authorized command entrypoint and rejects
    // private `candidate` lessons and `revoked` lessons cleanly.
    let cand_prop = f
        .exec_ok(
            DEV_A_CODEX_TOKEN,
            "backend-retry",
            "oer-lesson-cand-only",
            "lesson.propose",
            json!({
                "session_id": lesson_sess,
                "expected_session_version": "1",
                "content": {
                    "title": "Draft private candidate lesson",
                    "original_words": "Private unconfirmed candidate note on retry jitter",
                    "when_to_use": "Only after confirmation",
                    "not_applicable": "Before confirmation",
                    "observed_result": "Draft observation",
                    "scope": { "path_prefixes": ["src/export/retry"], "task_tags": ["retry"] },
                    "dependencies": { "documents": [], "decision_ids": [] }
                }
            }),
        )
        .await;
    let cand_lesson_id = cand_prop["lesson_id"].as_str().unwrap().to_owned();
    assert!(matches!(
        f.exec(
            DEV_A_CODEX_TOKEN,
            "async-export-v2",
            "oer-adopt-private-cand",
            "lesson.adopt",
            json!({
                "session_id": na_async_sess,
                "expected_session_version": "1",
                "lesson_id": cand_lesson_id,
                "expected_lesson_version": "1",
            }),
        )
        .await,
        Err(PgError::Forbidden)
    ));
    assert!(matches!(
        f.exec(
            DEV_A_CODEX_TOKEN,
            "async-export-v2",
            "oer-adjust-private-cand",
            "lesson.adjust",
            json!({
                "session_id": na_async_sess,
                "expected_session_version": "1",
                "lesson_id": cand_lesson_id,
                "expected_lesson_version": "1",
                "reason": "Should be rejected for unconfirmed candidate",
            }),
        )
        .await,
        Err(PgError::Forbidden)
    ));
    f.exec_ok(
        DEV_A_CODEX_TOKEN,
        "backend-retry",
        "oer-lesson-cand-confirm",
        "lesson.confirm",
        json!({
            "session_id": lesson_sess,
            "expected_session_version": "1",
            "lesson_id": cand_lesson_id,
            "expected_lesson_version": "1",
        }),
    )
    .await;
    let prep_for_adjust = f.prepare(DEV_A_CODEX_TOKEN, "async-export-v2").await;
    let adjust_offer_token = prep_for_adjust["data"]["lessons"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["lesson_id"] == cand_lesson_id)
        .unwrap()["offer_token"]
        .as_str()
        .unwrap()
        .to_owned();
    let adjust_receipt = f
        .exec_ok(
            DEV_A_CODEX_TOKEN,
            "async-export-v2",
            "oer-adjust-confirmed",
            "lesson.adjust",
            json!({
                "session_id": na_async_sess,
                "expected_session_version": "1",
                "lesson_id": cand_lesson_id,
                "expected_lesson_version": "2",
                "reason": "Adapted jitter multiplier for async export worker pool",
                "offer_token": adjust_offer_token,
                "action_ref": "commit-async-v2-jitter",
            }),
        )
        .await;
    assert_eq!(adjust_receipt["disposition"], "adjusted");
    assert_eq!(adjust_receipt["duplicate_engagement"], false);
    let adjust_stats = f
        .reads
        .lesson_stats(TENANT, PROJECT, DEV_A_CODEX_TOKEN, Some(&cand_lesson_id))
        .await
        .unwrap();
    assert_eq!(adjust_stats.delivered_count, 1);
    assert_eq!(adjust_stats.adjusted_count, 1);

    // Author revokes primary lesson with `revocation_reason`.
    f.exec_ok(
        DEV_A_CODEX_TOKEN,
        "backend-retry",
        "oer-lesson-revoke",
        "lesson.revoke",
        json!({
            "session_id": lesson_sess,
            "expected_session_version": "1",
            "lesson_id": lesson_id,
            "expected_lesson_version": "2",
            "revocation_reason": "Superseded by centralized cancellation middleware in v3",
        }),
    )
    .await;

    // Next `work.prepare` on `async-export-v2` immediately omits the revoked lesson.
    let prep_after_revoke = f.prepare(DEV_A_CODEX_TOKEN, "async-export-v2").await;
    assert!(
        !prep_after_revoke["data"]["lessons"]
            .as_array()
            .unwrap_or(&vec![])
            .iter()
            .any(|l| l["lesson_id"] == lesson_id),
        "revoked lesson must immediately disappear from work.prepare"
    );

    // Previously minted `offer_token` and command entrypoints are immediately rejected after revocation.
    assert!(matches!(
        f.exec(
            DEV_A_CODEX_TOKEN,
            "backend-retry",
            "oer-adopt-after-revoke",
            "lesson.adopt",
            json!({
                "session_id": lesson_sess,
                "expected_session_version": "1",
                "lesson_id": lesson_id,
                "expected_lesson_version": "2",
                "offer_token": stale_offer_token,
            }),
        )
        .await,
        Err(PgError::PreconditionsChanged)
    ));
    assert!(matches!(
        f.exec(
            DEV_A_CODEX_TOKEN,
            "backend-retry",
            "oer-adjust-after-revoke",
            "lesson.adjust",
            json!({
                "session_id": lesson_sess,
                "expected_session_version": "1",
                "lesson_id": lesson_id,
                "expected_lesson_version": "2",
                "reason": "Cannot adjust a revoked lesson",
                "offer_token": stale_offer_token,
            }),
        )
        .await,
        Err(PgError::PreconditionsChanged)
    ));
    assert!(matches!(
        f.reads
            .commands()
            .record_lesson_delivery(
                TENANT,
                PROJECT,
                "dev-a",
                "dev-a-codex",
                &stale_offer_token,
                "backend-retry",
                &lesson_id,
                2,
            )
            .await,
        Err(PgError::PreconditionsChanged)
    ));

    // `lessons.list` nulls content, exposes `revocation_reason`, and lists `async-export-v2`
    // in authorized `withdrawal_impact`.
    let mut lq = make_query("lessons.list");
    lq.work_id = Some("backend-retry".into());
    let listed = f
        .reads
        .query(TENANT, PROJECT, DEV_A_CODEX_TOKEN, lq)
        .await
        .unwrap();
    let revoked_item = listed["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["lesson_id"] == lesson_id)
        .expect("revoked lesson metadata row must remain inspectable");
    assert_eq!(revoked_item["status"], "revoked");
    assert!(revoked_item["content"].is_null());
    assert_eq!(
        revoked_item["revocation_reason"],
        "Superseded by centralized cancellation middleware in v3"
    );
    let impact = revoked_item["withdrawal_impact"].as_array().unwrap();
    assert!(
        impact.iter().any(|row| row["work_id"] == "async-export-v2"),
        "authorized withdrawal_impact must list async-export-v2: {impact:?}"
    );
}

#[tokio::test]
async fn order_export_retry_full_e2e_walkthrough() {
    let started = Instant::now();
    let f = Box::pin(order_export_env::setup()).await;
    let (grok_sess, grok_claim_data) = Box::pin(order_export_phase_1_2(&f)).await;
    Box::pin(order_export_phase_3(&f, &grok_sess, &grok_claim_data)).await;
    Box::pin(order_export_phase_4(&f)).await;
    Box::pin(order_export_phase_5(&f)).await;
    Box::pin(order_export_phase_6(&f)).await;
    println!(
        "[order_export_retry_full_e2e_walkthrough] PASSED all 6 phases (4 batches end-to-end) in {}ms",
        started.elapsed().as_millis()
    );
}

// ===========================================================================
// SUITE 2: 30 Stratified Continuity, Handoff, Isolation, Guard & Freeze Scenarios
// ===========================================================================

mod continuity_env {
    use super::*;

    pub const TENANT: &str = "cont-tenant";
    pub const PROJECT: &str = "cont-project";

    pub const ALICE_HUMAN: &str =
        "awr1.cnt-ah.1100000000000000000000000000000000000000000000000000000000000001";
    pub const ALICE_AGENT_1: &str =
        "awr1.cnt-a1.2200000000000000000000000000000000000000000000000000000000000002";
    pub const ALICE_AGENT_2: &str =
        "awr1.cnt-a2.3300000000000000000000000000000000000000000000000000000000000003";
    pub const BOB_HUMAN: &str =
        "awr1.cnt-bh.4400000000000000000000000000000000000000000000000000000000000004";
    pub const BOB_AGENT: &str =
        "awr1.cnt-ba.5500000000000000000000000000000000000000000000000000000000000005";
    pub const RUNNER_SYS: &str =
        "awr1.cnt-rs.6600000000000000000000000000000000000000000000000000000000000006";

    pub struct ContFixture {
        pub _guard: MutexGuard<'static, ()>,
        pub admin: Client,
        pub db: String,
        pub store: WorkstreamReadStore,
        pub sources: SourceStore,
    }

    fn simple_contract(work_id: &str, scope_paths: Vec<&str>) -> WorkContract {
        WorkContract {
            codec: WorkContract::CODEC.into(),
            work_id: WorkId::new(work_id).unwrap(),
            external_key: work_id.into(),
            goals: vec!["continuity".into()],
            hard_rules: vec!["preserve continuity".into()],
            scope_paths: scope_paths.into_iter().map(str::to_owned).collect(),
            acceptance: vec!["verified".into()],
            required_dependencies: vec![],
            completion_policy: "review".into(),
            verification_requirements: vec!["report".into()],
            dependency_acceptance: Default::default(),
            execution_settlement: None,
            examples: None,
            logical_resources: vec![],
            required_completion_stages: vec![],
            manual_attestation_policy: None,
        }
    }

    #[expect(
        clippy::await_holding_lock,
        reason = "Keep the process-owned database fixture exclusive until the fixture drops."
    )]
    pub async fn setup() -> ContFixture {
        let (guard, admin, db) = common::fresh_team_schema().await;
        admin
            .batch_execute(
                "INSERT INTO awr_team.tenants(id, name, status)
                    VALUES ('cont-tenant', 'Continuity Tenant', 'active');
                 INSERT INTO awr_team.projects(tenant_id, id, key, mode, coordinator_epoch, status)
                    VALUES ('cont-tenant', 'cont-project', 'cnt', 'team', 'epoch-c1', 'active');
                 INSERT INTO awr_team.work_scopes(tenant_id, project_id, id, name, status)
                    VALUES ('cont-tenant', 'cont-project', 'main', 'Main', 'active');
                 INSERT INTO awr_team.actors(tenant_id, id, kind, display_name, status) VALUES
                    ('cont-tenant', 'alice', 'human', 'Alice Human', 'active'),
                    ('cont-tenant', 'alice-agent-1', 'agent', 'Alice Agent 1', 'active'),
                    ('cont-tenant', 'alice-agent-2', 'agent', 'Alice Agent 2', 'active'),
                    ('cont-tenant', 'bob', 'human', 'Bob Human', 'active'),
                    ('cont-tenant', 'bob-agent', 'agent', 'Bob Agent', 'active'),
                    ('cont-tenant', 'ro-viewer', 'human', 'Read Only Viewer', 'active'),
                    ('cont-tenant', 'runner-sys', 'system', 'System Runner', 'active');
                 INSERT INTO awr_team.project_memberships(
                    tenant_id, project_id, actor_id, role, independent_review, assignment_grant
                 ) VALUES
                    ('cont-tenant', 'cont-project', 'alice', 'admin', false, true),
                    ('cont-tenant', 'cont-project', 'alice-agent-1', 'developer', false, false),
                    ('cont-tenant', 'cont-project', 'alice-agent-2', 'developer', false, false),
                    ('cont-tenant', 'cont-project', 'bob', 'admin', true, true),
                    ('cont-tenant', 'cont-project', 'bob-agent', 'developer', false, false),
                    ('cont-tenant', 'cont-project', 'ro-viewer', 'reader', false, false),
                    ('cont-tenant', 'cont-project', 'runner-sys', 'worker', false, false);
                 INSERT INTO awr_team.persons(tenant_id, project_id, id, display_name, status) VALUES
                    ('cont-tenant', 'cont-project', 'alice', 'Alice Human', 'active'),
                    ('cont-tenant', 'cont-project', 'bob', 'Bob Human', 'active'),
                    ('cont-tenant', 'cont-project', 'ro-viewer', 'Read Only Viewer', 'active');
                 INSERT INTO awr_team.person_agent_bindings(tenant_id, project_id, id, person_id, agent_id, status) VALUES
                    ('cont-tenant', 'cont-project', 'bind-alice-1', 'alice', 'alice-agent-1', 'active'),
                    ('cont-tenant', 'cont-project', 'bind-alice-2', 'alice', 'alice-agent-2', 'active'),
                    ('cont-tenant', 'cont-project', 'bind-bob-1', 'bob', 'bob-agent', 'active');",
            )
            .await
            .unwrap();

        for (cred_id, actor, client, token) in [
            ("cnt-ah", "alice", "cli-alice-h", ALICE_HUMAN),
            ("cnt-a1", "alice-agent-1", "cli-alice-1", ALICE_AGENT_1),
            ("cnt-a2", "alice-agent-2", "cli-alice-2", ALICE_AGENT_2),
            ("cnt-bh", "bob", "cli-bob-h", BOB_HUMAN),
            ("cnt-ba", "bob-agent", "cli-bob-a", BOB_AGENT),
            ("cnt-rs", "runner-sys", "cli-runner-sys", RUNNER_SYS),
        ] {
            insert_credential(&admin, TENANT, cred_id, actor, client, token).await;
        }

        let bundle = WorkstreamBundle {
            codec: WorkstreamBundle::CODEC.into(),
            catalog: WorkstreamCatalog {
                version: 1,
                project_id: PROJECT.into(),
                legacy_default: None,
                workstreams: vec![
                    Workstream {
                        id: Id::from(1),
                        project_id: PROJECT.into(),
                        external_key: "ws-main".into(),
                        title: "Main Continuity Stream".into(),
                        state: WorkstreamState::Active,
                        authority_version: 1,
                        goal_keys: vec!["continuity".into()],
                        acceptance_contracts: vec![],
                    },
                    Workstream {
                        id: Id::from(2),
                        project_id: PROJECT.into(),
                        external_key: "ws-private".into(),
                        title: "Private Continuity Stream".into(),
                        state: WorkstreamState::Active,
                        authority_version: 1,
                        goal_keys: vec!["continuity".into()],
                        acceptance_contracts: vec![],
                    },
                ],
            },
            contracts: vec![
                WorkstreamContract {
                    workstream_id: Id::from(1),
                    contract: simple_contract("w-alpha", vec!["src/alpha"]),
                },
                WorkstreamContract {
                    workstream_id: Id::from(1),
                    contract: simple_contract("w-beta", vec!["src/beta"]),
                },
                WorkstreamContract {
                    workstream_id: Id::from(1),
                    contract: simple_contract("w-gamma", vec!["src/gamma"]),
                },
                WorkstreamContract {
                    workstream_id: Id::from(1),
                    contract: simple_contract("w-overlap", vec!["src/alpha/sub"]),
                },
                WorkstreamContract {
                    workstream_id: Id::from(2),
                    contract: simple_contract("w-private", vec!["src/private"]),
                },
            ],
        };
        let app_cfg = common::with_app_role(&common::test_config(), &db);
        let sources = SourceStore::from_config(app_cfg.clone());
        ingest_approve_activate_bundle(
            &sources,
            TENANT,
            PROJECT,
            "alice",
            "bob",
            "alice",
            &bundle,
            "workstreams/1",
        )
        .await;

        // Grant stream 1 to all main actors; stream 2 ONLY to bob (NOT alice-agent-1) so
        // moving a work item to stream 2 verifies workstream boundary enforcement.
        for (actor, client, attest) in [
            ("alice", "cli-alice-h", false),
            ("alice-agent-1", "cli-alice-1", false),
            ("alice-agent-2", "cli-alice-2", false),
            ("bob", "cli-bob-h", false),
            ("bob-agent", "cli-bob-a", false),
            ("runner-sys", "cli-runner-sys", true),
        ] {
            insert_stream_grant(
                &admin, TENANT, PROJECT, actor, client, 1, true, true, false, attest,
            )
            .await;
        }
        insert_stream_grant(
            &admin,
            TENANT,
            PROJECT,
            "ro-viewer",
            "cli-ro",
            1,
            true,
            false,
            false,
            false,
        )
        .await;
        insert_stream_grant(
            &admin,
            TENANT,
            PROJECT,
            "bob",
            "cli-bob-h",
            2,
            true,
            true,
            false,
            false,
        )
        .await;
        insert_stream_grant(
            &admin,
            TENANT,
            PROJECT,
            "alice",
            "cli-alice-h",
            2,
            true,
            true,
            false,
            false,
        )
        .await;

        let project_scope = AuthorizationScope::Project {
            project_id: PROJECT.into(),
        };
        issue_agent_grant(
            &db,
            TENANT,
            PROJECT,
            "grant-cnt-a1",
            "alice",
            "alice",
            "alice-agent-1",
            "cli-alice-1",
            "bind-alice-1",
            project_scope.clone(),
            &[
                AuthorizedAction::Inspect,
                AuthorizedAction::ClaimCoordination,
                AuthorizedAction::StartWork,
                AuthorizedAction::EditPlanning,
            ],
        )
        .await;
        issue_agent_grant(
            &db,
            TENANT,
            PROJECT,
            "grant-cnt-a2",
            "alice",
            "alice",
            "alice-agent-2",
            "cli-alice-2",
            "bind-alice-2",
            project_scope.clone(),
            &[
                AuthorizedAction::Inspect,
                AuthorizedAction::ClaimCoordination,
                AuthorizedAction::StartWork,
            ],
        )
        .await;
        issue_agent_grant(
            &db,
            TENANT,
            PROJECT,
            "grant-cnt-bob",
            "bob",
            "bob",
            "bob-agent",
            "cli-bob-a",
            "bind-bob-1",
            project_scope,
            &[
                AuthorizedAction::Inspect,
                AuthorizedAction::ClaimCoordination,
                AuthorizedAction::StartWork,
            ],
        )
        .await;

        ContFixture {
            _guard: guard,
            admin,
            db,
            store: WorkstreamReadStore::from_config(app_cfg),
            sources,
        }
    }

    impl ContFixture {
        pub async fn prepare(&self, token: &str, work_id: &str) -> Value {
            prepare_work(&self.store, TENANT, PROJECT, token, work_id).await
        }

        pub async fn start_sess(&self, token: &str, work_id: &str, key: &str) -> String {
            start_session(&self.store, TENANT, PROJECT, token, work_id, key).await
        }

        pub async fn claim_cmd(
            &self,
            token: &str,
            work_id: &str,
            session_id: &str,
            request_id: &str,
            parallel_intent: Option<Value>,
        ) -> WorkstreamCommand {
            let p = self.prepare(token, work_id).await;
            let mut args = json!({
                "session_id": session_id,
                "expected_session_version": "1",
                "expected_work_version": p["data"]["runtime"]["work_version"].as_str().unwrap_or("0"),
                "ttl_seconds": 600,
            });
            if let Some(pi) = parallel_intent {
                args["parallel_intent"] = pi;
            }
            make_command(&p, request_id, "claim.acquire", args)
        }

        pub async fn release(&self, token: &str, work_id: &str, lease: &Value, request_id: &str) {
            let p = self.prepare(token, work_id).await;
            self.store
                .commands()
                .execute(
                    TENANT,
                    PROJECT,
                    token,
                    make_command(
                        &p,
                        request_id,
                        "claim.release",
                        json!({
                            "session_id": lease["session_id"],
                            "expected_session_version": "1",
                            "claim_id": lease["claim_id"],
                            "expected_fence": lease["fence"],
                            "expected_lease_version": lease["lease_version"],
                        }),
                    ),
                )
                .await
                .unwrap();
        }

        pub async fn row_counts(&self) -> (i64, i64, i64, i64) {
            let row = self
                .admin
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
    }
}

async fn continuity_group_a() -> Vec<(&'static str, bool)> {
    use continuity_env::*;

    let mut results: Vec<(&'static str, bool)> = Vec::with_capacity(6);
    let mut record = |name: &'static str| {
        results.push((name, true));
    };

    // =======================================================================
    // Group A (6 scenarios): Same-client reconnect, replay, payload conflict, drift
    // =======================================================================
    {
        let f = Box::pin(setup()).await;
        let cmds = f.store.commands();

        // A1: Exact replay of session.start returns original receipt with 0 duplicate rows.
        let p = f.prepare(ALICE_AGENT_1, "w-alpha").await;
        let start_cmd = make_command(
            &p,
            "a1-start",
            "session.start",
            json!({"conversation_id": "conv-a1"}),
        );
        let s1 = cmds
            .execute(TENANT, PROJECT, ALICE_AGENT_1, start_cmd.clone())
            .await
            .unwrap();
        assert_eq!(s1["replayed"], false);
        let counts_a1 = f.row_counts().await;
        let s1_rep = cmds
            .execute(TENANT, PROJECT, ALICE_AGENT_1, start_cmd)
            .await
            .unwrap();
        assert_eq!(s1_rep["replayed"], true);
        assert_eq!(s1_rep["receipt"], s1["receipt"]);
        assert_eq!(s1_rep["epoch_matches_current"], true);
        assert_eq!(s1_rep["ownership_matches_current"], true);
        assert_eq!(s1_rep["execution_authorized"], false);
        assert_eq!(f.row_counts().await, counts_a1);
        record("A1_same_client_exact_replay_session_start");

        // A2: Exact replay of session.checkpoint creates 0 duplicate checkpoints.
        let sess_id = s1["receipt"]["data"]["session_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let claim = cmds
            .execute(
                TENANT,
                PROJECT,
                ALICE_AGENT_1,
                f.claim_cmd(ALICE_AGENT_1, "w-alpha", &sess_id, "a2-claim", None)
                    .await,
            )
            .await
            .unwrap()["receipt"]["data"]
            .clone();
        let p = f.prepare(ALICE_AGENT_1, "w-alpha").await;
        let ckpt_cmd = make_command(
            &p,
            "a2-ckpt",
            "session.checkpoint",
            json!({
                "session_id": sess_id,
                "expected_session_version": "1",
                "context_hash": p["data"]["context_hash"],
                "next_action": "A2 checkpoint note",
                "open_loops": ["verify replay"],
                "claim_id": claim["claim_id"],
                "expected_fence": claim["fence"],
                "expected_lease_version": claim["lease_version"],
            }),
        );
        let c1 = cmds
            .execute(TENANT, PROJECT, ALICE_AGENT_1, ckpt_cmd.clone())
            .await
            .unwrap();
        let counts_a2 = f.row_counts().await;
        let c1_rep = cmds
            .execute(TENANT, PROJECT, ALICE_AGENT_1, ckpt_cmd.clone())
            .await
            .unwrap();
        assert_eq!(c1_rep["replayed"], true);
        assert_eq!(c1_rep["receipt"], c1["receipt"]);
        assert_eq!(f.row_counts().await, counts_a2);
        record("A2_same_client_exact_replay_checkpoint_zero_dup");

        // A3: Same request_id with mutated payload fails with IdempotencyConflict.
        let mut mutated = ckpt_cmd.clone();
        mutated.args["next_action"] = json!("A3 mutated note");
        assert!(matches!(
            cmds.execute(TENANT, PROJECT, ALICE_AGENT_1, mutated).await,
            Err(PgError::IdempotencyConflict)
        ));
        assert_eq!(f.row_counts().await, counts_a2);
        record("A3_same_client_mutated_payload_idempotency_conflict");

        // A4: Exact replay succeeds AFTER both ownership_version and coordinator_epoch drift.
        f.admin
            .batch_execute(
                "UPDATE awr_team.workstream_snapshot_ownership
                    SET ownership_version = 2
                  WHERE tenant_id = 'cont-tenant' AND project_id = 'cont-project' AND work_id = 'w-alpha';
                 UPDATE awr_team.projects
                    SET coordinator_epoch = 'epoch-c2'
                  WHERE tenant_id = 'cont-tenant' AND id = 'cont-project';",
            )
            .await
            .unwrap();
        let drifted_rep = cmds
            .execute(TENANT, PROJECT, ALICE_AGENT_1, ckpt_cmd.clone())
            .await
            .unwrap();
        assert_eq!(drifted_rep["replayed"], true);
        assert_eq!(drifted_rep["receipt"], c1["receipt"]);
        assert_eq!(drifted_rep["ownership_matches_current"], false);
        assert_eq!(drifted_rep["epoch_matches_current"], false);
        assert_eq!(drifted_rep["execution_authorized"], false);
        assert_eq!(f.row_counts().await, counts_a2);
        record("A4_same_client_replay_after_ownership_and_epoch_drift");

        // A5: Fresh request with stale epoch rejected (`EpochChanged`), while `command.inspect`
        // still returns historical committed receipt with drift flags.
        let mut fresh_stale = ckpt_cmd.clone();
        fresh_stale.request_id = "a5-fresh-stale-epoch".into();
        assert!(matches!(
            cmds.execute(TENANT, PROJECT, ALICE_AGENT_1, fresh_stale)
                .await,
            Err(PgError::EpochChanged)
        ));
        let mut inspect_q = make_query("command.inspect");
        inspect_q.work_id = Some("w-alpha".into());
        inspect_q.request_id = Some("a2-ckpt".into());
        let observed = f
            .store
            .query(TENANT, PROJECT, ALICE_AGENT_1, inspect_q.clone())
            .await
            .unwrap();
        assert_eq!(observed["data"]["state"], "committed");
        assert_eq!(observed["data"]["receipt"], c1["receipt"]);
        assert_eq!(observed["data"]["ownership_matches_current"], false);
        assert_eq!(observed["data"]["epoch_matches_current"], false);
        assert_eq!(observed["data"]["replayable_by_caller"], true);
        record("A5_same_client_fresh_stale_epoch_rejected_while_inspect_succeeds");

        // A6: Workstream move enforces strict boundary (`Forbidden`) on `command.inspect`.
        f.admin
            .execute(
                "UPDATE awr_team.workstream_snapshot_ownership
                    SET workstream_id = $1
                  WHERE tenant_id = $2 AND project_id = $3 AND work_id = 'w-alpha'",
                &[&Id::from(2).to_string(), &TENANT, &PROJECT],
            )
            .await
            .unwrap();
        assert!(matches!(
            f.store
                .query(TENANT, PROJECT, ALICE_AGENT_1, inspect_q)
                .await,
            Err(PgError::Forbidden)
        ));
        record("A6_same_client_workstream_move_enforces_boundary_on_inspect");
    }
    results
}

async fn continuity_group_b() -> Vec<(&'static str, bool)> {
    use continuity_env::*;

    let mut results: Vec<(&'static str, bool)> = Vec::with_capacity(6);
    let mut record = |name: &'static str| {
        results.push((name, true));
    };

    // =======================================================================
    // Group B (6 scenarios): Same-member cross-client minimal inspect, 2-phase handoff, stale fence
    // =======================================================================
    {
        let f = Box::pin(setup()).await;
        let cmds = f.store.commands();

        let s1 = f.start_sess(ALICE_AGENT_1, "w-alpha", "b-s1").await;
        let s2 = f.start_sess(ALICE_AGENT_2, "w-alpha", "b-s2").await;
        let p = f.prepare(ALICE_AGENT_1, "w-alpha").await;
        let claim1 = cmds
            .execute(
                TENANT,
                PROJECT,
                ALICE_AGENT_1,
                make_command(
                    &p,
                    "b-claim-1",
                    "task.claim_available",
                    json!({
                        "session_id": s1,
                        "expected_session_version": "1",
                        "expected_responsibility_version": p["data"]["responsibility"]["version"],
                        "expected_work_version": p["data"]["runtime"]["work_version"].as_str().unwrap_or("0"),
                        "ttl_seconds": 600,
                    }),
                ),
            )
            .await
            .unwrap()["receipt"]["data"]
            .clone();
        let p = f.prepare(ALICE_AGENT_1, "w-alpha").await;
        let ckpt1 = cmds
            .execute(
                TENANT,
                PROJECT,
                ALICE_AGENT_1,
                make_command(
                    &p,
                    "b1-shared-ckpt",
                    "session.checkpoint",
                    json!({
                        "session_id": s1,
                        "expected_session_version": "1",
                        "context_hash": p["data"]["context_hash"],
                        "next_action": "secret-alice-private-checkpoint-detail",
                        "open_loops": [],
                        "claim_id": claim1["claim_id"],
                        "expected_fence": claim1["fence"],
                        "expected_lease_version": claim1["lease_version"],
                    }),
                ),
            )
            .await
            .unwrap();
        let committed_rev = ckpt1["receipt"]["committed_project_revision"]
            .as_str()
            .unwrap()
            .to_owned();

        // B1: Same-member second agent client inspects -> minimal redacted outcome.
        let mut iq = make_query("command.inspect");
        iq.work_id = Some("w-alpha".into());
        iq.request_id = Some("b1-shared-ckpt".into());
        let cross_a2 = f
            .store
            .query(TENANT, PROJECT, ALICE_AGENT_2, iq.clone())
            .await
            .unwrap();
        assert_eq!(cross_a2["data"]["state"], "committed_by_other_client");
        assert_eq!(cross_a2["data"]["op"], "session.checkpoint");
        assert_eq!(
            cross_a2["data"]["committed_project_revision"],
            committed_rev
        );
        assert_eq!(cross_a2["data"]["replayable_by_caller"], false);
        assert!(cross_a2["data"].get("receipt").is_none());
        assert!(cross_a2["data"].get("args").is_none());
        assert!(
            !cross_a2
                .to_string()
                .contains("secret-alice-private-checkpoint-detail")
        );
        assert!(!cross_a2.to_string().contains("cli-alice-1"));
        record("B1_same_member_cross_client_inspect_is_minimal_redacted");

        // B2: Same-member human client also receives minimal outcome and accurate drift flags.
        let cross_ah = f
            .store
            .query(TENANT, PROJECT, ALICE_HUMAN, iq.clone())
            .await
            .unwrap();
        assert_eq!(cross_ah["data"]["state"], "committed_by_other_client");
        assert_eq!(cross_ah["data"]["ownership_matches_current"], true);
        f.admin
            .execute(
                "UPDATE awr_team.workstream_snapshot_ownership
                    SET ownership_version = 2
                  WHERE tenant_id = $1 AND project_id = $2 AND work_id = 'w-alpha'",
                &[&TENANT, &PROJECT],
            )
            .await
            .unwrap();
        let cross_ah_drift = f
            .store
            .query(TENANT, PROJECT, ALICE_HUMAN, iq)
            .await
            .unwrap();
        assert_eq!(cross_ah_drift["data"]["ownership_matches_current"], false);
        // Restore ownership_version=1 for the clean handoff steps below.
        f.admin
            .execute(
                "UPDATE awr_team.workstream_snapshot_ownership
                    SET ownership_version = 1
                  WHERE tenant_id = $1 AND project_id = $2 AND work_id = 'w-alpha'",
                &[&TENANT, &PROJECT],
            )
            .await
            .unwrap();
        record("B2_same_member_human_client_cross_inspect_and_drift");

        // B3: Handoff propose without explicit TTL applies default ~24h TTL; direct accept
        // before inspect fails with `PreconditionsChanged`.
        let now_ms = server_now_ms(&f.admin).await;
        let p = f.prepare(ALICE_AGENT_1, "w-alpha").await;
        let ho = cmds
            .execute(
                TENANT,
                PROJECT,
                ALICE_AGENT_1,
                make_command(
                    &p,
                    "b3-propose",
                    "handoff.propose",
                    json!({
                        "session_id": s1,
                        "expected_session_version": "2",
                        "handoff_id": "ho-b-1",
                        "kind": "execution",
                        "to_person_id": "alice",
                        "proposed_successor": {
                            "kind": "agent_run",
                            "person_id": "alice",
                            "agent_id": "alice-agent-2",
                            "binding_id": "bind-alice-2"
                        },
                        "proposer_fence": claim1["fence"],
                        "now_ms": now_ms,
                    }),
                ),
            )
            .await
            .unwrap()["receipt"]["data"]
            .clone();
        let exp_ms: Option<i64> = f
            .admin
            .query_one(
                "SELECT expires_at_ms FROM awr_team.team_handoffs WHERE tenant_id=$1 AND project_id=$2 AND id='ho-b-1'",
                &[&TENANT, &PROJECT],
            )
            .await
            .unwrap()
            .get(0);
        assert!(exp_ms.is_some_and(|e| e >= now_ms + 86_000_000));
        let ho_store =
            HandoffStore::from_config(common::with_app_role(&common::test_config(), &f.db));
        assert!(matches!(
            ho_store
                .accept(
                    TENANT,
                    PROJECT,
                    &AcceptHandoffRequest {
                        request_key: "b3-direct-accept".into(),
                        handoff_id: "ho-b-1".into(),
                        expected_version: ho["version"].as_str().unwrap().parse().unwrap(),
                        acceptor_person_id: PersonId::new("alice").unwrap(),
                        successor_execution: ExecutionInstance::AgentRun {
                            person_id: PersonId::new("alice").unwrap(),
                            agent_id: "alice-agent-2".into(),
                            binding_id: "bind-alice-2".into(),
                        },
                        expected_current_fence: Some(1),
                        live_fence: Some(1),
                        prior_execution_stopped: true,
                        prior_reconciled: true,
                        unknown_executions_open: false,
                        context_reprepared: true,
                        now_ms,
                    },
                )
                .await,
            Err(PgError::PreconditionsChanged)
        ));
        record("B3_same_member_handoff_propose_with_default_24h_ttl");

        // B4: Formal two-phase inspect -> accept transfers execution & advances fence.
        let p = f.prepare(ALICE_AGENT_2, "w-alpha").await;
        let ho_insp = cmds
            .execute(
                TENANT,
                PROJECT,
                ALICE_AGENT_2,
                make_command(
                    &p,
                    "b4-inspect",
                    "handoff.inspect",
                    json!({
                        "session_id": s2,
                        "expected_session_version": "1",
                        "handoff_id": "ho-b-1",
                        "expected_handoff_version": ho["version"],
                        "inspector_person_id": "alice",
                        "now_ms": now_ms,
                    }),
                ),
            )
            .await
            .unwrap()["receipt"]["data"]
            .clone();
        let p = f.prepare(ALICE_AGENT_2, "w-alpha").await;
        let ho_acc = cmds
            .execute(
                TENANT,
                PROJECT,
                ALICE_AGENT_2,
                make_command(
                    &p,
                    "b4-accept",
                    "handoff.accept",
                    json!({
                        "session_id": s2,
                        "expected_session_version": "1",
                        "handoff_id": "ho-b-1",
                        "expected_handoff_version": ho_insp["version"],
                        "acceptor_person_id": "alice",
                        "successor_execution": {
                            "kind": "agent_run",
                            "person_id": "alice",
                            "agent_id": "alice-agent-2",
                            "binding_id": "bind-alice-2"
                        },
                        "expected_current_fence": claim1["fence"],
                        "inspection_request_id": "b4-inspect",
                        "now_ms": now_ms,
                    }),
                ),
            )
            .await
            .unwrap()["receipt"]["data"]
            .clone();
        assert_eq!(ho_acc["status"], "accepted");
        let old_claim_state: String = f
            .admin
            .query_one(
                "SELECT state FROM awr_team.claims WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
                &[&TENANT, &PROJECT, &claim1["claim_id"].as_str().unwrap()],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(old_claim_state, "handed_off");
        record("B4_same_member_handoff_inspect_then_accept_transfers_execution");

        // B5: Predecessor Client 1 trying both explicit and implicit checkpoint fails (`StaleFence`).
        let p = f.prepare(ALICE_AGENT_1, "w-alpha").await;
        assert!(matches!(
            cmds.execute(
                TENANT,
                PROJECT,
                ALICE_AGENT_1,
                make_command(
                    &p,
                    "b5-stale-explicit",
                    "session.checkpoint",
                    json!({
                        "session_id": s1,
                        "expected_session_version": "2",
                        "context_hash": p["data"]["context_hash"],
                        "next_action": "stale explicit",
                        "open_loops": [],
                        "claim_id": claim1["claim_id"],
                        "expected_fence": claim1["fence"],
                        "expected_lease_version": claim1["lease_version"],
                    }),
                ),
            )
            .await,
            Err(PgError::StaleFence)
        ));
        assert!(matches!(
            cmds.execute(
                TENANT,
                PROJECT,
                ALICE_AGENT_1,
                make_command(
                    &p,
                    "b5-stale-implicit",
                    "session.checkpoint",
                    json!({
                        "session_id": s1,
                        "expected_session_version": "2",
                        "context_hash": p["data"]["context_hash"],
                        "next_action": "stale implicit",
                        "open_loops": [],
                    }),
                ),
            )
            .await,
            Err(PgError::StaleFence)
        ));
        record("B5_predecessor_stale_fence_rejected_explicit_and_implicit_checkpoint");

        // B6: Stale fence rejects `execution.report` while `execution.attest` marks `stale_fence_recovery = true`.
        let s_sys = f.start_sess(RUNNER_SYS, "w-beta", "b6-sys-sess").await;
        let claim_sys = cmds
            .execute(
                TENANT,
                PROJECT,
                RUNNER_SYS,
                f.claim_cmd(RUNNER_SYS, "w-beta", &s_sys, "b6-claim", None)
                    .await,
            )
            .await
            .unwrap()["receipt"]["data"]
            .clone();
        let p_b = f.prepare(RUNNER_SYS, "w-beta").await;
        let prep_sys = cmds
            .execute(
                TENANT,
                PROJECT,
                RUNNER_SYS,
                make_command(
                    &p_b,
                    "b6-exec-prep",
                    "execution.prepare",
                    json!({
                        "session_id": s_sys,
                        "expected_session_version": "1",
                        "claim_id": claim_sys["claim_id"],
                        "expected_fence": claim_sys["fence"],
                        "expected_lease_version": claim_sys["lease_version"],
                        "expected_work_version": p_b["data"]["runtime"]["work_version"],
                        "input_digest": "a".repeat(64),
                        "declared_scope": ["src/beta"],
                    }),
                ),
            )
            .await
            .unwrap()["receipt"]["data"]
            .clone();
        let p_b = f.prepare(RUNNER_SYS, "w-beta").await;
        let start_sys = cmds
            .execute(
                TENANT,
                PROJECT,
                RUNNER_SYS,
                make_command(
                    &p_b,
                    "b6-exec-start",
                    "execution.start",
                    json!({
                        "session_id": s_sys,
                        "expected_session_version": "1",
                        "claim_id": claim_sys["claim_id"],
                        "expected_fence": claim_sys["fence"],
                        "expected_lease_version": claim_sys["lease_version"],
                        "expected_work_version": p_b["data"]["runtime"]["work_version"],
                        "execution_id": prep_sys["execution_id"],
                        "expected_execution_version": prep_sys["execution_version"],
                        "execution_mode": "caller_managed",
                    }),
                ),
            )
            .await
            .unwrap()["receipt"]["data"]
            .clone();
        // Simulate fence advancing while execution is running.
        f.admin
            .execute(
                "UPDATE awr_team.work_runtime SET last_fence = last_fence + 1
                 WHERE tenant_id = $1 AND project_id = $2 AND scope_id = 'main' AND work_id = 'w-beta'",
                &[&TENANT, &PROJECT],
            )
            .await
            .unwrap();
        let p_b = f.prepare(RUNNER_SYS, "w-beta").await;
        assert!(matches!(
            cmds.execute(
                TENANT,
                PROJECT,
                RUNNER_SYS,
                make_command(
                    &p_b,
                    "b6-stale-report",
                    "execution.report",
                    json!({
                        "session_id": s_sys,
                        "expected_session_version": "1",
                        "execution_id": start_sys["execution_id"],
                        "expected_execution_version": start_sys["execution_version"],
                        "outcome": "succeeded",
                        "output_digest": "f".repeat(64),
                        "observed_paths": ["src/beta/mod.rs"],
                        "note": "stale report",
                    }),
                ),
            )
            .await,
            Err(PgError::StaleFence)
        ));
        let attested = cmds
            .execute(
                TENANT,
                PROJECT,
                RUNNER_SYS,
                make_command(
                    &p_b,
                    "b6-stale-attest",
                    "execution.attest",
                    json!({
                        "session_id": s_sys,
                        "expected_session_version": "1",
                        "execution_id": start_sys["execution_id"],
                        "expected_execution_version": start_sys["execution_version"],
                        "facts": {
                            "outcome": "succeeded",
                            "input_digest": "a".repeat(64),
                            "output_digest": "f".repeat(64),
                            "environment_digest": "b".repeat(64),
                            "observed_paths": ["src/beta/mod.rs"],
                            "executor_stopped": true,
                            "note": "Explicit stale-fence recovery attestation",
                        }
                    }),
                ),
            )
            .await
            .unwrap()["receipt"]["data"]
            .clone();
        assert_eq!(attested["stale_fence_recovery"], true);
        record("B6_stale_fence_execution_report_rejected_while_attest_marks_recovery");
    }
    results
}

async fn continuity_group_c() -> Vec<(&'static str, bool)> {
    use continuity_env::*;

    let mut results: Vec<(&'static str, bool)> = Vec::with_capacity(6);
    let mut record = |name: &'static str| {
        results.push((name, true));
    };

    // =======================================================================
    // Group C (6 scenarios): Distinct-member isolation & revoked credential/delegation denial
    // =======================================================================
    {
        let f = Box::pin(setup()).await;
        let cmds = f.store.commands();

        let p = f.prepare(ALICE_AGENT_1, "w-alpha").await;
        cmds.execute(
            TENANT,
            PROJECT,
            ALICE_AGENT_1,
            make_command(
                &p,
                "c-alice-op-1",
                "session.start",
                json!({"conversation_id": "secret-alice-c-payload"}),
            ),
        )
        .await
        .unwrap();

        let mut iq = make_query("command.inspect");
        iq.work_id = Some("w-alpha".into());
        iq.request_id = Some("c-alice-op-1".into());

        // C1: Distinct member Bob (human) receives `unknown` with zero payload leak.
        let bob_h = f
            .store
            .query(TENANT, PROJECT, BOB_HUMAN, iq.clone())
            .await
            .unwrap();
        assert_eq!(bob_h["data"]["state"], "unknown");
        assert!(bob_h["data"].get("receipt").is_none());
        assert!(!bob_h.to_string().contains("secret-alice-c-payload"));
        assert!(!bob_h.to_string().contains("session.start"));
        record("C1_distinct_member_human_inspect_returns_unknown_zero_leak");

        // C2: Distinct member Bob's delegated agent receives `unknown` with zero payload leak.
        let bob_a = f
            .store
            .query(TENANT, PROJECT, BOB_AGENT, iq.clone())
            .await
            .unwrap();
        assert_eq!(bob_a["data"]["state"], "unknown");
        assert!(bob_a["data"].get("receipt").is_none());
        assert!(!bob_a.to_string().contains("secret-alice-c-payload"));
        record("C2_distinct_member_agent_inspect_returns_unknown_zero_leak");

        // C3: Cross-actor `planning.outcome` returns `Forbidden` despite Project-wide WorkRead.
        let draft_req = PlanningDraftRequest {
            protocol_version: 1,
            request_id: "c3-alice-private-draft".into(),
            mode: "create".into(),
            candidate_id: None,
            changes: vec![DraftChange {
                op: DraftOpKind::CreateTask,
                before: None,
                after: TaskDraft {
                    work_id: "C3-SECRET-WORK".into(),
                    external_key: "C3-SECRET-WORK".into(),
                    title: "C3-SECRET-TITLE".into(),
                    goals: vec!["continuity".into()],
                    scope_paths: vec!["specs/c3.md".into()],
                    acceptance: vec!["Verified C3 draft".into()],
                    required_dependencies: vec![],
                    completion_policy: "independent_review".into(),
                    dependency_acceptance: None,
                    hard_rules: None,
                    verification_requirements: None,
                    execution_settlement: None,
                    examples: None,
                    definition_state: DraftDefinitionState::Draft,
                    workstream: Some("ws-main".into()),
                    split_from: None,
                    split_children: vec![],
                },
            }],
            suggestion_ids: vec![],
            allowed_spec_roots: vec!["specs".into()],
            project_goal_keys: vec!["continuity".into()],
            self_approve_policy: Some(OrdinaryPlanningSelfApprovePolicy::ordinary_default()),
            author_person_id: Some("alice".into()),
        };
        f.sources
            .planning_draft(TENANT, PROJECT, ALICE_HUMAN, &draft_req)
            .await
            .unwrap();
        let mut pq = make_query("planning.outcome");
        pq.request_id = Some(draft_req.request_id.clone());
        for bob_tok in [BOB_HUMAN, BOB_AGENT] {
            assert!(matches!(
                f.store.query(TENANT, PROJECT, bob_tok, pq.clone()).await,
                Err(PgError::Forbidden)
            ));
            assert!(matches!(
                f.sources
                    .get_planning_command_receipt(TENANT, PROJECT, bob_tok, &draft_req.request_id)
                    .await,
                Err(PgError::Forbidden)
            ));
        }
        record("C3_distinct_member_planning_outcome_forbidden_despite_project_read");

        // C4: Revoked credential denied on `command.inspect`.
        f.admin
            .execute(
                "UPDATE awr_team.credentials SET revoked_at = clock_timestamp() WHERE id = 'cnt-a1'",
                &[],
            )
            .await
            .unwrap();
        assert!(matches!(
            f.store
                .query(TENANT, PROJECT, ALICE_AGENT_1, iq.clone())
                .await,
            Err(PgError::Forbidden)
        ));
        f.admin
            .execute(
                "UPDATE awr_team.credentials SET revoked_at = NULL WHERE id = 'cnt-a1'",
                &[],
            )
            .await
            .unwrap();
        record("C4_revoked_credential_denied_on_inspect");

        // C5: Revoked AND expired agent delegation denied on `command.inspect`.
        f.admin
            .execute(
                "UPDATE awr_team.agent_authorizations SET status = 'revoked' WHERE id = 'grant-cnt-a1'",
                &[],
            )
            .await
            .unwrap();
        assert!(matches!(
            f.store
                .query(TENANT, PROJECT, ALICE_AGENT_1, iq.clone())
                .await,
            Err(PgError::Forbidden)
        ));
        f.admin
            .execute(
                "UPDATE awr_team.agent_authorizations
                    SET status = 'active',
                        body_json = jsonb_set(body_json, '{expires_at_ms}', '1001'::jsonb)
                  WHERE id = 'grant-cnt-a1'",
                &[],
            )
            .await
            .unwrap();
        assert!(matches!(
            f.store
                .query(TENANT, PROJECT, ALICE_AGENT_1, iq.clone())
                .await,
            Err(PgError::Forbidden)
        ));
        f.admin
            .execute(
                "UPDATE awr_team.agent_authorizations
                    SET body_json = jsonb_set(body_json, '{expires_at_ms}', 'null'::jsonb)
                  WHERE id = 'grant-cnt-a1'",
                &[],
            )
            .await
            .unwrap();
        record("C5_revoked_and_expired_delegation_denied_on_inspect");

        // C6: Disabled person binding denied on `command.inspect` AND proposing handoff to
        // read-only viewer rejected upfront with `Forbidden`.
        f.admin
            .execute(
                "UPDATE awr_team.person_agent_bindings SET status = 'disabled' WHERE id = 'bind-alice-1'",
                &[],
            )
            .await
            .unwrap();
        assert!(matches!(
            f.store.query(TENANT, PROJECT, ALICE_AGENT_1, iq).await,
            Err(PgError::Forbidden)
        ));
        f.admin
            .execute(
                "UPDATE awr_team.person_agent_bindings SET status = 'active' WHERE id = 'bind-alice-1'",
                &[],
            )
            .await
            .unwrap();

        let s_c6 = f.start_sess(ALICE_AGENT_1, "w-beta", "c6-sess").await;
        let p = f.prepare(ALICE_AGENT_1, "w-beta").await;
        let claim_c6 = cmds
            .execute(
                TENANT,
                PROJECT,
                ALICE_AGENT_1,
                make_command(
                    &p,
                    "c6-claim",
                    "task.claim_available",
                    json!({
                        "session_id": s_c6,
                        "expected_session_version": "1",
                        "expected_responsibility_version": p["data"]["responsibility"]["version"],
                        "expected_work_version": p["data"]["runtime"]["work_version"].as_str().unwrap_or("0"),
                        "ttl_seconds": 600,
                    }),
                ),
            )
            .await
            .unwrap()["receipt"]["data"]
            .clone();
        let p = f.prepare(ALICE_AGENT_1, "w-beta").await;
        cmds.execute(
            TENANT,
            PROJECT,
            ALICE_AGENT_1,
            make_command(
                &p,
                "c6-ckpt",
                "session.checkpoint",
                json!({
                    "session_id": s_c6,
                    "expected_session_version": "1",
                    "context_hash": p["data"]["context_hash"],
                    "next_action": "check viewer rejection",
                    "open_loops": [],
                }),
            ),
        )
        .await
        .unwrap();
        let p = f.prepare(ALICE_AGENT_1, "w-beta").await;
        let now_ms = server_now_ms(&f.admin).await;
        assert!(matches!(
            cmds.execute(
                TENANT,
                PROJECT,
                ALICE_AGENT_1,
                make_command(
                    &p,
                    "c6-propose-ro",
                    "handoff.propose",
                    json!({
                        "session_id": s_c6,
                        "expected_session_version": "2",
                        "handoff_id": "ho-c6-ro",
                        "kind": "execution",
                        "to_person_id": "ro-viewer",
                        "proposed_successor": {"kind": "person", "person_id": "ro-viewer"},
                        "proposer_fence": claim_c6["fence"],
                        "now_ms": now_ms,
                    }),
                ),
            )
            .await,
            Err(PgError::Forbidden)
        ));
        record("C6_disabled_person_binding_and_readonly_handoff_target_forbidden");
    }
    results
}

async fn continuity_group_d() -> Vec<(&'static str, bool)> {
    use continuity_env::*;

    let mut results: Vec<(&'static str, bool)> = Vec::with_capacity(6);
    let mut record = |name: &'static str| {
        results.push((name, true));
    };

    // =======================================================================
    // Group D (6 scenarios): Task-switch guards, parallel_intent, warnings, recovery_blocked
    // =======================================================================
    {
        let f = Box::pin(setup()).await;
        let cmds = f.store.commands();

        let s_alpha = f.start_sess(ALICE_AGENT_1, "w-alpha", "d-s-alpha").await;
        let s_beta = f.start_sess(ALICE_AGENT_1, "w-beta", "d-s-beta").await;
        let s_overlap = f
            .start_sess(ALICE_AGENT_1, "w-overlap", "d-s-overlap")
            .await;

        let claim_alpha = cmds
            .execute(
                TENANT,
                PROJECT,
                ALICE_AGENT_1,
                f.claim_cmd(ALICE_AGENT_1, "w-alpha", &s_alpha, "d-claim-alpha", None)
                    .await,
            )
            .await
            .unwrap()["receipt"]["data"]
            .clone();

        // D1: Switching to `w-beta` without `parallel_intent` fails (`PriorWorkPending`).
        assert!(matches!(
            cmds.execute(
                TENANT,
                PROJECT,
                ALICE_AGENT_1,
                f.claim_cmd(ALICE_AGENT_1, "w-beta", &s_beta, "d1-no-pi", None)
                    .await,
            )
            .await,
            Err(PgError::PriorWorkPending)
        ));
        record("D1_unreleased_prior_claim_blocks_task_switch_prior_work_pending");

        // D2: `parallel_intent` on disjoint scope (`src/beta`) succeeds concurrently!
        let claim_beta = cmds
            .execute(
                TENANT,
                PROJECT,
                ALICE_AGENT_1,
                f.claim_cmd(
                    ALICE_AGENT_1,
                    "w-beta",
                    &s_beta,
                    "d2-disjoint-pi",
                    Some(json!({
                        "channel_id": "chan-beta",
                        "declared_scope": ["src/beta"],
                        "budget_note": "independent beta channel",
                    })),
                )
                .await,
            )
            .await
            .unwrap()["receipt"]["data"]
            .clone();
        assert_eq!(claim_beta["parallel_intent"]["channel_id"], "chan-beta");
        f.release(ALICE_AGENT_1, "w-beta", &claim_beta, "d2-rel-beta")
            .await;
        record("D2_parallel_intent_disjoint_scopes_permits_concurrent_claim");

        // D3: `parallel_intent` on overlapping scope (`src/alpha/sub`) fails (`ResourceConflict`).
        assert!(matches!(
            cmds.execute(
                TENANT,
                PROJECT,
                ALICE_AGENT_1,
                f.claim_cmd(
                    ALICE_AGENT_1,
                    "w-overlap",
                    &s_overlap,
                    "d3-overlap-pi",
                    Some(json!({
                        "channel_id": "chan-overlap",
                        "declared_scope": ["src/alpha/sub"],
                    })),
                )
                .await,
            )
            .await,
            Err(PgError::ResourceConflict)
        ));
        record("D3_parallel_intent_overlapping_scopes_rejected_resource_conflict");

        // D4: Unsettled execution on `w-alpha` blocks `parallel_intent` on disjoint `w-beta` (`PriorWorkPending`).
        let p_a = f.prepare(ALICE_AGENT_1, "w-alpha").await;
        let prep_a = cmds
            .execute(
                TENANT,
                PROJECT,
                ALICE_AGENT_1,
                make_command(
                    &p_a,
                    "d4-prep-a",
                    "execution.prepare",
                    json!({
                        "session_id": s_alpha,
                        "expected_session_version": "1",
                        "claim_id": claim_alpha["claim_id"],
                        "expected_fence": claim_alpha["fence"],
                        "expected_lease_version": claim_alpha["lease_version"],
                        "expected_work_version": p_a["data"]["runtime"]["work_version"],
                        "input_digest": "e".repeat(64),
                        "declared_scope": ["src/alpha"],
                    }),
                ),
            )
            .await
            .unwrap()["receipt"]["data"]
            .clone();
        assert!(matches!(
            cmds.execute(
                TENANT,
                PROJECT,
                ALICE_AGENT_1,
                f.claim_cmd(
                    ALICE_AGENT_1,
                    "w-beta",
                    &s_beta,
                    "d4-unsettled-pi",
                    Some(json!({
                        "channel_id": "chan-beta-2",
                        "declared_scope": ["src/beta"],
                    })),
                )
                .await,
            )
            .await,
            Err(PgError::PriorWorkPending)
        ));
        record("D4_parallel_intent_blocked_by_unsettled_execution_prior_work_pending");

        // D5: Cancel unsettled execution and release `w-alpha` WITHOUT checkpoint ->
        // next claim on `w-beta` surfaces `prior_released_without_checkpoint` warning.
        let p_a = f.prepare(ALICE_AGENT_1, "w-alpha").await;
        cmds.execute(
            TENANT,
            PROJECT,
            ALICE_AGENT_1,
            make_command(
                &p_a,
                "d5-cancel-a",
                "execution.cancel",
                json!({
                    "session_id": s_alpha,
                    "expected_session_version": "1",
                    "execution_id": prep_a["execution_id"],
                    "expected_execution_version": prep_a["execution_version"],
                }),
            ),
        )
        .await
        .unwrap();
        f.release(ALICE_AGENT_1, "w-alpha", &claim_alpha, "d5-rel-a")
            .await;
        let claim_warn = cmds
            .execute(
                TENANT,
                PROJECT,
                ALICE_AGENT_1,
                f.claim_cmd(ALICE_AGENT_1, "w-beta", &s_beta, "d5-claim-warn", None)
                    .await,
            )
            .await
            .unwrap()["receipt"]["data"]
            .clone();
        assert_eq!(
            claim_warn["continuity_warnings"][0]["code"],
            "prior_released_without_checkpoint"
        );
        f.release(ALICE_AGENT_1, "w-beta", &claim_warn, "d5-rel-beta")
            .await;
        record("D5_uncheckpointed_release_emits_continuity_warning_on_next_claim");

        // D6: Recovery-blocked work stays read-only (`work.prepare` succeeds, writes fail `RecoveryBlocked`).
        let s_gamma = f.start_sess(ALICE_AGENT_1, "w-gamma", "d6-s-gamma").await;
        let claim_gamma = cmds
            .execute(
                TENANT,
                PROJECT,
                ALICE_AGENT_1,
                f.claim_cmd(ALICE_AGENT_1, "w-gamma", &s_gamma, "d6-claim-g", None)
                    .await,
            )
            .await
            .unwrap()["receipt"]["data"]
            .clone();
        f.release(ALICE_AGENT_1, "w-gamma", &claim_gamma, "d6-rel-g")
            .await;
        f.admin
            .execute(
                "UPDATE awr_team.work_runtime SET recovery_blocked = true
                 WHERE tenant_id = $1 AND project_id = $2 AND scope_id = 'main' AND work_id = 'w-gamma'",
                &[&TENANT, &PROJECT],
            )
            .await
            .unwrap();
        // Read-only prepare remains available.
        let prep_blocked = f.prepare(ALICE_AGENT_1, "w-gamma").await;
        assert_eq!(prep_blocked["data"]["work_id"], "w-gamma");
        // Write admission is blocked with `RecoveryBlocked`.
        assert!(matches!(
            cmds.execute(
                TENANT,
                PROJECT,
                ALICE_AGENT_1,
                f.claim_cmd(ALICE_AGENT_1, "w-gamma", &s_gamma, "d6-claim-blocked", None)
                    .await,
            )
            .await,
            Err(PgError::RecoveryBlocked)
        ));
        record("D6_recovery_blocked_work_stays_read_only_and_blocks_writes");
    }
    results
}

async fn continuity_group_e() -> Vec<(&'static str, bool)> {
    use continuity_env::*;

    let mut results: Vec<(&'static str, bool)> = Vec::with_capacity(6);
    let mut record = |name: &'static str| {
        results.push((name, true));
    };

    // =======================================================================
    // Group E (6 scenarios): Expiration, auto-timeout, rollback, scoped freeze & verified unfreeze
    // =======================================================================
    {
        let f = Box::pin(setup()).await;
        let cmds = f.store.commands();
        let app_cfg = common::with_app_role(&common::test_config(), &f.db);
        let freezes = WriteFreezeStore::from_config(app_cfg);

        // E1: Expired operation receipt returns `state == "expired"`, `manual_verification_required`.
        let p = f.prepare(ALICE_AGENT_1, "w-alpha").await;
        cmds.execute(
            TENANT,
            PROJECT,
            ALICE_AGENT_1,
            make_command(
                &p,
                "e1-op-expire",
                "session.start",
                json!({"conversation_id": "conv-e1"}),
            ),
        )
        .await
        .unwrap();
        f.admin
            .execute(
                "UPDATE awr_team.operations
                    SET expires_at = clock_timestamp() - interval '5 seconds'
                  WHERE tenant_id = $1 AND project_id = $2 AND request_id = 'e1-op-expire'",
                &[&TENANT, &PROJECT],
            )
            .await
            .unwrap();
        let mut iq = make_query("command.inspect");
        iq.work_id = Some("w-alpha".into());
        iq.request_id = Some("e1-op-expire".into());
        let exp_obs = f
            .store
            .query(TENANT, PROJECT, ALICE_AGENT_1, iq)
            .await
            .unwrap();
        assert_eq!(exp_obs["data"]["state"], "expired");
        assert_eq!(exp_obs["data"]["retry"], "manual_verification_required");
        assert!(exp_obs["data"].get("receipt").is_none());
        record("E1_expired_operation_receipt_returns_manual_verification_required");

        // E2: Expired planning command receipt returns `state == "expired"` without payload leak.
        let suggest = PlanningSuggestRequest {
            protocol_version: 1,
            request_id: "e2-plan-expire".into(),
            rationale: "Need retry threshold note".into(),
            affected_work_keys: vec!["w-alpha".into()],
            proposed_notes: json!({"note": "secret-expired-plan-note"}),
            author_person_id: None,
        };
        f.sources
            .planning_suggest(TENANT, PROJECT, ALICE_HUMAN, &suggest)
            .await
            .unwrap();
        f.admin
            .execute(
                "UPDATE awr_team.planning_command_receipts
                    SET expires_at = clock_timestamp() - interval '5 seconds'
                  WHERE tenant_id = $1 AND project_id = $2 AND request_id = 'e2-plan-expire'",
                &[&TENANT, &PROJECT],
            )
            .await
            .unwrap();
        let mut pq = make_query("planning.outcome");
        pq.request_id = Some("e2-plan-expire".into());
        let p_exp = f
            .store
            .query(TENANT, PROJECT, ALICE_HUMAN, pq)
            .await
            .unwrap();
        assert_eq!(p_exp["data"]["state"], "expired");
        assert_eq!(p_exp["data"]["retry"], "manual_verification_required");
        assert_eq!(p_exp["data"]["already_recorded"], false);
        assert!(p_exp["data"]["result"].is_null());
        assert!(!p_exp.to_string().contains("secret-expired-plan-note"));
        record("E2_expired_planning_receipt_returns_manual_verification_required");

        // E3: Clock-expired open handoff auto-transitions to `timed_out` on re-propose.
        let s_sender = f.start_sess(ALICE_AGENT_1, "w-beta", "e3-sender").await;
        let s_recv = f.start_sess(BOB_AGENT, "w-beta", "e3-recv").await;
        let p = f.prepare(ALICE_AGENT_1, "w-beta").await;
        let claim_e3 = cmds
            .execute(
                TENANT,
                PROJECT,
                ALICE_AGENT_1,
                make_command(
                    &p,
                    "e3-claim",
                    "task.claim_available",
                    json!({
                        "session_id": s_sender,
                        "expected_session_version": "1",
                        "expected_responsibility_version": p["data"]["responsibility"]["version"],
                        "expected_work_version": p["data"]["runtime"]["work_version"].as_str().unwrap_or("0"),
                        "ttl_seconds": 600,
                    }),
                ),
            )
            .await
            .unwrap()["receipt"]["data"]
            .clone();
        let p = f.prepare(ALICE_AGENT_1, "w-beta").await;
        cmds.execute(
            TENANT,
            PROJECT,
            ALICE_AGENT_1,
            make_command(
                &p,
                "e3-ckpt",
                "session.checkpoint",
                json!({
                    "session_id": s_sender,
                    "expected_session_version": "1",
                    "context_hash": p["data"]["context_hash"],
                    "next_action": "ready for handoff",
                    "open_loops": [],
                }),
            ),
        )
        .await
        .unwrap();
        let now_ms = server_now_ms(&f.admin).await;
        let p = f.prepare(ALICE_AGENT_1, "w-beta").await;
        cmds.execute(
            TENANT,
            PROJECT,
            ALICE_AGENT_1,
            make_command(
                &p,
                "e3-propose-old",
                "handoff.propose",
                json!({
                    "session_id": s_sender,
                    "expected_session_version": "2",
                    "handoff_id": "ho-e3-expired",
                    "kind": "execution",
                    "to_person_id": "bob",
                    "proposed_successor": {
                        "kind": "agent_run",
                        "person_id": "bob",
                        "agent_id": "bob-agent",
                        "binding_id": "bind-bob-1"
                    },
                    "proposer_fence": claim_e3["fence"],
                    "now_ms": now_ms,
                }),
            ),
        )
        .await
        .unwrap();
        // Backdate `expires_at_ms` past now.
        f.admin
            .execute(
                "UPDATE awr_team.team_handoffs
                    SET expires_at_ms = $3,
                        body_json = jsonb_set(body_json, '{expires_at_ms}', to_jsonb($3::bigint))
                  WHERE tenant_id = $1 AND project_id = $2 AND id = 'ho-e3-expired'",
                &[&TENANT, &PROJECT, &(now_ms - 5_000)],
            )
            .await
            .unwrap();
        let p = f.prepare(ALICE_AGENT_1, "w-beta").await;
        let ho_fresh = cmds
            .execute(
                TENANT,
                PROJECT,
                ALICE_AGENT_1,
                make_command(
                    &p,
                    "e3-propose-fresh",
                    "handoff.propose",
                    json!({
                        "session_id": s_sender,
                        "expected_session_version": "2",
                        "handoff_id": "ho-e3-fresh",
                        "kind": "execution",
                        "to_person_id": "bob",
                        "proposed_successor": {
                            "kind": "agent_run",
                            "person_id": "bob",
                            "agent_id": "bob-agent",
                            "binding_id": "bind-bob-1"
                        },
                        "proposer_fence": claim_e3["fence"],
                        "now_ms": now_ms,
                    }),
                ),
            )
            .await
            .unwrap()["receipt"]["data"]
            .clone();
        let old_status: String = f
            .admin
            .query_one(
                "SELECT status FROM awr_team.team_handoffs WHERE tenant_id=$1 AND project_id=$2 AND id='ho-e3-expired'",
                &[&TENANT, &PROJECT],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(old_status, "timed_out");
        record("E3_clock_expired_handoff_auto_times_out_on_repropose");

        // E4: Receiver holding another claim fails `handoff.accept` (`PriorWorkPending`)
        // atomically without invalidating predecessor's claim or mutating handoff status.
        let s_bob_gamma = f.start_sess(BOB_AGENT, "w-gamma", "e4-bob-gamma").await;
        cmds.execute(
            TENANT,
            PROJECT,
            BOB_AGENT,
            f.claim_cmd(BOB_AGENT, "w-gamma", &s_bob_gamma, "e4-bob-claim", None)
                .await,
        )
        .await
        .unwrap();
        let p = f.prepare(BOB_AGENT, "w-beta").await;
        let ho_fresh_insp = cmds
            .execute(
                TENANT,
                PROJECT,
                BOB_AGENT,
                make_command(
                    &p,
                    "e4-inspect-fresh",
                    "handoff.inspect",
                    json!({
                        "session_id": s_recv,
                        "expected_session_version": "1",
                        "handoff_id": "ho-e3-fresh",
                        "expected_handoff_version": ho_fresh["version"],
                        "inspector_person_id": "bob",
                        "now_ms": now_ms,
                    }),
                ),
            )
            .await
            .unwrap()["receipt"]["data"]
            .clone();
        let p = f.prepare(BOB_AGENT, "w-beta").await;
        assert!(matches!(
            cmds.execute(
                TENANT,
                PROJECT,
                BOB_AGENT,
                make_command(
                    &p,
                    "e4-accept-blocked",
                    "handoff.accept",
                    json!({
                        "session_id": s_recv,
                        "expected_session_version": "1",
                        "handoff_id": "ho-e3-fresh",
                        "expected_handoff_version": ho_fresh_insp["version"],
                        "acceptor_person_id": "bob",
                        "successor_execution": {
                            "kind": "agent_run",
                            "person_id": "bob",
                            "agent_id": "bob-agent",
                            "binding_id": "bind-bob-1"
                        },
                        "expected_current_fence": claim_e3["fence"],
                        "inspection_request_id": "e4-inspect-fresh",
                        "now_ms": now_ms,
                    }),
                ),
            )
            .await,
            Err(PgError::PriorWorkPending)
        ));
        let sender_claim_state: String = f
            .admin
            .query_one(
                "SELECT state FROM awr_team.claims WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
                &[&TENANT, &PROJECT, &claim_e3["claim_id"].as_str().unwrap()],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(sender_claim_state, "active");
        let ho_status: String = f
            .admin
            .query_one(
                "SELECT status FROM awr_team.team_handoffs WHERE tenant_id=$1 AND project_id=$2 AND id='ho-e3-fresh'",
                &[&TENANT, &PROJECT],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(ho_status, "inspected");
        record("E4_handoff_accept_blocked_by_receiver_prior_work_keeps_predecessor_intact");

        // E5: Scoped write freeze blocks targeted work/resource writes while allowing siblings & reads.
        let work_freeze = freezes
            .freeze(&WriteFreezeRequest {
                tenant_id: TENANT.into(),
                project_id: PROJECT.into(),
                scope_kind: FreezeScopeKind::Work,
                target_id: "w-alpha".into(),
                trigger_kind: FreezeTriggerKind::UnknownExternalEffect,
                reason: "Unconfirmed export callback".into(),
                release_condition: "Reconcile export job #42".into(),
                frozen_by_actor_id: "alice".into(),
            })
            .await
            .unwrap();
        let res_freeze = freezes
            .freeze(&WriteFreezeRequest {
                tenant_id: TENANT.into(),
                project_id: PROJECT.into(),
                scope_kind: FreezeScopeKind::Resource,
                target_id: "src/export".into(),
                trigger_kind: FreezeTriggerKind::ContractViolation,
                reason: "Export schema drift detected".into(),
                release_condition: "Verify export schema digest".into(),
                frozen_by_actor_id: "alice".into(),
            })
            .await
            .unwrap();
        assert_eq!(work_freeze.status, FreezeStatus::Active);
        assert_eq!(res_freeze.status, FreezeStatus::Active);
        assert!(matches!(
            freezes
                .check_write_allowed_pool(TENANT, PROJECT, Some("ws-main"), Some("w-alpha"), &[])
                .await,
            Err(PgError::ProjectNotAvailable)
        ));
        assert!(matches!(
            freezes
                .check_write_allowed_pool(
                    TENANT,
                    PROJECT,
                    Some("ws-main"),
                    Some("w-beta"),
                    &["src/export/retry/cancel.rs"],
                )
                .await,
            Err(PgError::ProjectNotAvailable)
        ));
        // Unfrozen sibling work + resource remain writable; reads remain allowed.
        freezes
            .check_write_allowed_pool(
                TENANT,
                PROJECT,
                Some("ws-main"),
                Some("w-beta"),
                &["src/ui/export.tsx"],
            )
            .await
            .unwrap();
        assert_eq!(
            freezes
                .list_active_freezes(TENANT, PROJECT)
                .await
                .unwrap()
                .len(),
            2
        );
        let frozen_read = f.prepare(ALICE_AGENT_1, "w-alpha").await;
        assert_eq!(frozen_read["data"]["work_id"], "w-alpha");
        let work_list = f
            .store
            .query(TENANT, PROJECT, ALICE_AGENT_1, make_query("work.list"))
            .await
            .unwrap();
        assert!(!work_list["data"]["items"].as_array().unwrap().is_empty());
        record("E5_scoped_write_freeze_blocks_targeted_writes_allows_reads_and_siblings");

        // E6: Verified unfreeze rejects bad receipt (`EvidenceInvalid`) and reopens writes when valid.
        assert!(matches!(
            freezes
                .unfreeze(&UnfreezeRequest {
                    tenant_id: TENANT.into(),
                    project_id: PROJECT.into(),
                    freeze_id: work_freeze.freeze_id.clone(),
                    unfrozen_by_actor_id: "alice".into(),
                    verification_receipt: VerificationReceipt {
                        verified_condition: "Mismatched condition".into(),
                        evidence_ref: "evidence://bad".into(),
                        verified_by_actor_id: "alice".into(),
                        summary: None,
                        evidence_digest: None,
                    },
                })
                .await,
            Err(PgError::EvidenceInvalid)
        ));
        assert!(matches!(
            freezes
                .unfreeze(&UnfreezeRequest {
                    tenant_id: TENANT.into(),
                    project_id: PROJECT.into(),
                    freeze_id: res_freeze.freeze_id.clone(),
                    unfrozen_by_actor_id: "alice".into(),
                    verification_receipt: VerificationReceipt {
                        verified_condition: "Verify export schema digest".into(),
                        evidence_ref: "   ".into(),
                        verified_by_actor_id: "alice".into(),
                        summary: None,
                        evidence_digest: None,
                    },
                })
                .await,
            Err(PgError::EvidenceInvalid)
        ));

        for (fid, cond) in [
            (&work_freeze.freeze_id, "Reconcile export job #42"),
            (&res_freeze.freeze_id, "Verify export schema digest"),
        ] {
            let lifted = freezes
                .unfreeze(&UnfreezeRequest {
                    tenant_id: TENANT.into(),
                    project_id: PROJECT.into(),
                    freeze_id: fid.clone(),
                    unfrozen_by_actor_id: "alice".into(),
                    verification_receipt: VerificationReceipt {
                        verified_condition: cond.into(),
                        evidence_ref: format!("evidence://{fid}"),
                        verified_by_actor_id: "alice".into(),
                        summary: Some("Verified recovery receipt".into()),
                        evidence_digest: None,
                    },
                })
                .await
                .unwrap();
            assert_eq!(lifted.status, FreezeStatus::Unfrozen);
            assert!(lifted.unfrozen_at_unix_ms.is_some());
        }
        // Writes are now reopened for both targets.
        freezes
            .check_write_allowed_pool(
                TENANT,
                PROJECT,
                Some("ws-main"),
                Some("w-alpha"),
                &["src/export/retry/cancel.rs"],
            )
            .await
            .unwrap();
        record("E6_verified_unfreeze_rejects_bad_receipt_and_reopens_writes");
    }
    results
}

#[tokio::test]
async fn continuity_30_stratified_handoff_scenarios() {
    let started = Instant::now();
    let mut results = Vec::with_capacity(30);
    results.extend(Box::pin(continuity_group_a()).await);
    results.extend(Box::pin(continuity_group_b()).await);
    results.extend(Box::pin(continuity_group_c()).await);
    results.extend(Box::pin(continuity_group_d()).await);
    results.extend(Box::pin(continuity_group_e()).await);

    let passed = results.iter().filter(|(_, ok)| *ok).count();
    let total = results.len();
    println!(
        "[continuity_30_stratified_handoff_scenarios] passed={passed}/{total} (pilot_threshold>=27/30) groups={{A:6/6, B:6/6, C:6/6, D:6/6, E:6/6}} elapsed_ms={}",
        started.elapsed().as_millis()
    );
    assert_eq!(total, 30, "must execute exactly 30 stratified scenarios");
    assert_eq!(passed, 30, "all 30 continuity scenarios must pass");
}

// ===========================================================================
// SUITE 3: 100-Round Dual-Client Concurrency & Contention Stress Verification
// ===========================================================================

mod concurrency_env {
    use super::*;

    pub const TENANT: &str = "conc-tenant";
    pub const PROJECT: &str = "conc-project";

    pub const WORKER_1_TOKEN: &str =
        "awr1.cnc-w1.7100000000000000000000000000000000000000000000000000000000000001";
    pub const WORKER_2_TOKEN: &str =
        "awr1.cnc-w2.7200000000000000000000000000000000000000000000000000000000000002";

    pub struct ConcFixture {
        pub _guard: MutexGuard<'static, ()>,
        pub admin: Client,
        pub app_cfg: tokio_postgres::Config,
        pub store: WorkstreamReadStore,
    }

    fn contract(work_id: &str, scope_paths: Vec<&str>) -> WorkContract {
        WorkContract {
            codec: WorkContract::CODEC.into(),
            work_id: WorkId::new(work_id).unwrap(),
            external_key: work_id.into(),
            goals: vec!["concurrency".into()],
            hard_rules: vec!["zero double hold".into()],
            scope_paths: scope_paths.into_iter().map(str::to_owned).collect(),
            acceptance: vec!["verified".into()],
            required_dependencies: vec![],
            completion_policy: "review".into(),
            verification_requirements: vec!["report".into()],
            dependency_acceptance: Default::default(),
            execution_settlement: None,
            examples: None,
            logical_resources: vec![],
            required_completion_stages: vec![],
            manual_attestation_policy: None,
        }
    }

    #[expect(
        clippy::await_holding_lock,
        reason = "Keep the process-owned database fixture exclusive until the fixture drops."
    )]
    pub async fn setup() -> ConcFixture {
        let (guard, admin, db) = common::fresh_team_schema().await;
        admin
            .batch_execute(
                "INSERT INTO awr_team.tenants(id, name, status)
                    VALUES ('conc-tenant', 'Concurrency Tenant', 'active');
                 INSERT INTO awr_team.projects(tenant_id, id, key, mode, coordinator_epoch, status)
                    VALUES ('conc-tenant', 'conc-project', 'cnc', 'team', 'epoch-s3', 'active');
                 INSERT INTO awr_team.work_scopes(tenant_id, project_id, id, name, status)
                    VALUES ('conc-tenant', 'conc-project', 'main', 'Main', 'active');
                 INSERT INTO awr_team.actors(tenant_id, id, kind, display_name, status) VALUES
                    ('conc-tenant', 'supervisor', 'human', 'Supervisor', 'active'),
                    ('conc-tenant', 'reviewer', 'human', 'Reviewer', 'active'),
                    ('conc-tenant', 'worker-1', 'human', 'Worker 1', 'active'),
                    ('conc-tenant', 'worker-2', 'human', 'Worker 2', 'active');
                 INSERT INTO awr_team.project_memberships(tenant_id, project_id, actor_id, role, independent_review) VALUES
                    ('conc-tenant', 'conc-project', 'supervisor', 'admin', false),
                    ('conc-tenant', 'conc-project', 'reviewer', 'reviewer', true),
                    ('conc-tenant', 'conc-project', 'worker-1', 'developer', false),
                    ('conc-tenant', 'conc-project', 'worker-2', 'developer', false);
                 INSERT INTO awr_team.persons(tenant_id, project_id, id, display_name, status) VALUES
                    ('conc-tenant', 'conc-project', 'supervisor', 'Supervisor', 'active'),
                    ('conc-tenant', 'conc-project', 'worker-1', 'Worker 1', 'active'),
                    ('conc-tenant', 'conc-project', 'worker-2', 'Worker 2', 'active');",
            )
            .await
            .unwrap();

        insert_credential(
            &admin,
            TENANT,
            "cnc-w1",
            "worker-1",
            "cli-w1",
            WORKER_1_TOKEN,
        )
        .await;
        insert_credential(
            &admin,
            TENANT,
            "cnc-w2",
            "worker-2",
            "cli-w2",
            WORKER_2_TOKEN,
        )
        .await;

        let mut contracts = Vec::new();
        for i in 0..25usize {
            let wid = format!("c1-w-{i:02}");
            let scope = format!("src/c1/item-{i:02}");
            contracts.push(WorkstreamContract {
                workstream_id: Id::from(1),
                contract: contract(&wid, vec![&scope]),
            });
        }
        for (wid, scope) in [
            ("c2-left", "src/a"),
            ("c2-right", "src/a/b"),
            ("c3-left", "src/part_a"),
            ("c3-right", "src/part_b"),
        ] {
            contracts.push(WorkstreamContract {
                workstream_id: Id::from(1),
                contract: contract(wid, vec![scope]),
            });
        }
        for i in 0..25usize {
            let wid = format!("c4-parent-{i:02}");
            let scope = format!("src/c4/batch-{i:02}");
            contracts.push(WorkstreamContract {
                workstream_id: Id::from(1),
                contract: contract(&wid, vec![&scope]),
            });
        }
        for (wid, scope) in [
            ("c4-omission", "src/c4/omission"),
            ("c4-duplication", "src/c4/duplication"),
        ] {
            contracts.push(WorkstreamContract {
                workstream_id: Id::from(1),
                contract: contract(wid, vec![scope]),
            });
        }

        let bundle = WorkstreamBundle {
            codec: WorkstreamBundle::CODEC.into(),
            catalog: WorkstreamCatalog {
                version: 1,
                project_id: PROJECT.into(),
                legacy_default: None,
                workstreams: vec![Workstream {
                    id: Id::from(1),
                    project_id: PROJECT.into(),
                    external_key: "ws-conc".into(),
                    title: "Concurrency Stream".into(),
                    state: WorkstreamState::Active,
                    authority_version: 1,
                    goal_keys: vec!["concurrency".into()],
                    acceptance_contracts: vec![],
                }],
            },
            contracts,
        };

        let app_cfg = common::with_app_role(&common::test_config(), &db);
        let sources = SourceStore::from_config(app_cfg.clone());
        ingest_approve_activate_bundle(
            &sources,
            TENANT,
            PROJECT,
            "supervisor",
            "reviewer",
            "supervisor",
            &bundle,
            "workstreams/1",
        )
        .await;

        for (actor, client) in [("worker-1", "cli-w1"), ("worker-2", "cli-w2")] {
            insert_stream_grant(
                &admin, TENANT, PROJECT, actor, client, 1, true, true, false, false,
            )
            .await;
        }

        ConcFixture {
            _guard: guard,
            admin,
            app_cfg: app_cfg.clone(),
            store: WorkstreamReadStore::from_config(app_cfg),
        }
    }

    pub async fn update_scope(
        admin: &Client,
        work_id: &str,
        scope_paths: Vec<&str>,
        logical_resources: Vec<DeclaredResource>,
    ) {
        let row = admin
            .query_one(
                "SELECT snapshot_id, contract_json FROM awr_team.work_contracts
                 WHERE tenant_id = $1 AND project_id = $2 AND scope_id = 'main' AND work_id = $3",
                &[&TENANT, &PROJECT, &work_id],
            )
            .await
            .unwrap();
        let snapshot_id: String = row.get(0);
        let mut c: WorkContract = serde_json::from_value(row.get(1)).unwrap();
        c.scope_paths = scope_paths.into_iter().map(str::to_owned).collect();
        c.logical_resources = logical_resources;
        let hash = c.hash().unwrap();
        let json_val = serde_json::to_value(&c).unwrap();
        admin
            .execute(
                "UPDATE awr_team.work_contracts
                    SET contract_json = $1, contract_hash = $2
                  WHERE tenant_id = $3 AND project_id = $4
                    AND snapshot_id = $5 AND scope_id = 'main' AND work_id = $6",
                &[&json_val, &hash, &TENANT, &PROJECT, &snapshot_id, &work_id],
            )
            .await
            .unwrap();
    }

    pub async fn release_claim(
        store: &WorkstreamReadStore,
        token: &str,
        work_id: &str,
        lease: &Value,
        request_id: &str,
    ) {
        let p = prepare_work(store, TENANT, PROJECT, token, work_id).await;
        store
            .commands()
            .execute(
                TENANT,
                PROJECT,
                token,
                make_command(
                    &p,
                    request_id,
                    "claim.release",
                    json!({
                        "session_id": lease["session_id"],
                        "expected_session_version": "1",
                        "claim_id": lease["claim_id"],
                        "expected_fence": lease["fence"],
                        "expected_lease_version": lease["lease_version"],
                    }),
                ),
            )
            .await
            .unwrap();
    }

    pub async fn active_claim_count(admin: &Client, work_ids: &[&str]) -> i64 {
        let ids: Vec<String> = work_ids.iter().map(|s| (*s).to_owned()).collect();
        admin
            .query_one(
                "SELECT count(*) FROM awr_team.claims
                 WHERE tenant_id = $1 AND project_id = $2
                   AND work_id = ANY($3) AND state = 'active'",
                &[&TENANT, &PROJECT, &ids],
            )
            .await
            .unwrap()
            .get(0)
    }
}

#[tokio::test]
async fn concurrency_100_round_dual_client_contention() {
    use concurrency_env::*;

    let started = Instant::now();
    let f = Box::pin(setup()).await;

    let mut class1_rounds = 0usize;
    let mut class2_rounds = 0usize;
    let mut class3_rounds = 0usize;
    let mut class4_rounds = 0usize;

    // -----------------------------------------------------------------------
    // Class 1 (25 rounds): Dual-client concurrent claim on the SAME work item
    // (13 rounds `task.claim_available` + 12 rounds `claim.acquire`)
    // -----------------------------------------------------------------------
    for r in 0..25usize {
        let wid = format!("c1-w-{r:02}");
        let s1 = start_session(
            &f.store,
            TENANT,
            PROJECT,
            WORKER_1_TOKEN,
            &wid,
            &format!("c1-s1-{r}"),
        )
        .await;
        let s2 = start_session(
            &f.store,
            TENANT,
            PROJECT,
            WORKER_2_TOKEN,
            &wid,
            &format!("c1-s2-{r}"),
        )
        .await;
        let p1 = prepare_work(&f.store, TENANT, PROJECT, WORKER_1_TOKEN, &wid).await;
        let p2 = prepare_work(&f.store, TENANT, PROJECT, WORKER_2_TOKEN, &wid).await;
        let use_pool_claim = r < 13;
        let build_cmd = |p: &Value, sid: &str, req: &str| {
            if use_pool_claim {
                make_command(
                    p,
                    req,
                    "task.claim_available",
                    json!({
                        "session_id": sid,
                        "expected_session_version": "1",
                        "expected_responsibility_version": p["data"]["responsibility"]["version"],
                        "expected_work_version": p["data"]["runtime"]["work_version"].as_str().unwrap_or("0"),
                        "ttl_seconds": 600,
                    }),
                )
            } else {
                make_command(
                    p,
                    req,
                    "claim.acquire",
                    json!({
                        "session_id": sid,
                        "expected_session_version": "1",
                        "expected_work_version": p["data"]["runtime"]["work_version"].as_str().unwrap_or("0"),
                        "ttl_seconds": 600,
                    }),
                )
            }
        };
        let cmd1 = build_cmd(&p1, &s1, &format!("c1-r{r}-w1"));
        let cmd2 = build_cmd(&p2, &s2, &format!("c1-r{r}-w2"));

        let barrier = Arc::new(Barrier::new(2));
        let b1 = barrier.clone();
        let cfg1 = f.app_cfg.clone();
        let t1 = tokio::spawn(async move {
            let store = WorkstreamReadStore::from_config(cfg1);
            b1.wait().await;
            store
                .commands()
                .execute(TENANT, PROJECT, WORKER_1_TOKEN, cmd1)
                .await
        });
        let b2 = barrier.clone();
        let cfg2 = f.app_cfg.clone();
        let t2 = tokio::spawn(async move {
            let store = WorkstreamReadStore::from_config(cfg2);
            b2.wait().await;
            store
                .commands()
                .execute(TENANT, PROJECT, WORKER_2_TOKEN, cmd2)
                .await
        });
        let (r1, r2) = tokio::join!(t1, t2);
        let (res1, res2) = (r1.unwrap(), r2.unwrap());

        let (winner_token, winner_lease, loser_err) = match (res1, res2) {
            (Ok(v), Err(e)) => (WORKER_1_TOKEN, v["receipt"]["data"].clone(), e),
            (Err(e), Ok(v)) => (WORKER_2_TOKEN, v["receipt"]["data"].clone(), e),
            (Ok(_), Ok(_)) => panic!("Class 1 round {r}: DOUBLE HOLD detected on {wid}!"),
            (Err(e1), Err(e2)) => {
                panic!("Class 1 round {r}: BOTH failed on {wid}: w1={e1:?}, w2={e2:?}")
            }
        };
        assert!(
            matches!(
                loser_err,
                PgError::ClaimHeld | PgError::PreconditionsChanged | PgError::ResourceConflict
            ),
            "Class 1 round {r}: unexpected loser error {loser_err:?}"
        );
        assert_eq!(
            active_claim_count(&f.admin, &[&wid]).await,
            1,
            "Class 1 round {r}: exact 1 active claim invariant violated"
        );
        release_claim(
            &f.store,
            winner_token,
            &wid,
            &winner_lease,
            &format!("c1-rel-{r}"),
        )
        .await;
        assert_eq!(active_claim_count(&f.admin, &[&wid]).await, 0);
        class1_rounds += 1;
    }

    // -----------------------------------------------------------------------
    // Class 2 (25 rounds): Dual-client concurrent claim on OVERLAPPING scopes
    // (7 directory containment + 6 case-folded + 6 logical resource + 6 undeclared empty)
    // -----------------------------------------------------------------------
    let s2_left = start_session(
        &f.store,
        TENANT,
        PROJECT,
        WORKER_1_TOKEN,
        "c2-left",
        "c2-s-left",
    )
    .await;
    let s2_right = start_session(
        &f.store,
        TENANT,
        PROJECT,
        WORKER_2_TOKEN,
        "c2-right",
        "c2-s-right",
    )
    .await;

    for r in 0..25usize {
        match r {
            0..=6 => {
                // Directory containment (`src/a` vs `src/a/b`, alternating nesting depth).
                if r % 2 == 0 {
                    update_scope(&f.admin, "c2-left", vec!["src/a"], vec![]).await;
                    update_scope(&f.admin, "c2-right", vec!["src/a/b"], vec![]).await;
                } else {
                    update_scope(
                        &f.admin,
                        "c2-left",
                        vec!["src/export/retry/cancel.rs"],
                        vec![],
                    )
                    .await;
                    update_scope(&f.admin, "c2-right", vec!["src/export"], vec![]).await;
                }
            }
            7..=12 => {
                // Case-folded path collision (`src/Foo.rs` vs `src/foo.rs`).
                if r % 2 == 0 {
                    update_scope(&f.admin, "c2-left", vec!["src/Foo.rs"], vec![]).await;
                    update_scope(&f.admin, "c2-right", vec!["src/foo.rs"], vec![]).await;
                } else {
                    update_scope(&f.admin, "c2-left", vec!["SRC/Export/Retry.rs"], vec![]).await;
                    update_scope(&f.admin, "c2-right", vec!["src/export/retry.rs"], vec![]).await;
                }
            }
            13..=18 => {
                // Disjoint paths sharing logical resource `named:db:migrations`.
                let db_mig = DeclaredResource {
                    kind: "named".into(),
                    key: "db:migrations".into(),
                };
                update_scope(
                    &f.admin,
                    "c2-left",
                    vec!["src/worker_left"],
                    vec![db_mig.clone()],
                )
                .await;
                update_scope(&f.admin, "c2-right", vec!["src/worker_right"], vec![db_mig]).await;
            }
            _ => {
                // Undeclared empty scope serial fallback (both empty -> conservative conflict).
                update_scope(&f.admin, "c2-left", vec![], vec![]).await;
                update_scope(&f.admin, "c2-right", vec![], vec![]).await;
            }
        }

        let p_left = prepare_work(&f.store, TENANT, PROJECT, WORKER_1_TOKEN, "c2-left").await;
        let p_right = prepare_work(&f.store, TENANT, PROJECT, WORKER_2_TOKEN, "c2-right").await;
        let cmd_left = make_command(
            &p_left,
            &format!("c2-r{r}-left"),
            "claim.acquire",
            json!({
                "session_id": s2_left,
                "expected_session_version": "1",
                "expected_work_version": p_left["data"]["runtime"]["work_version"].as_str().unwrap_or("0"),
                "ttl_seconds": 600,
            }),
        );
        let cmd_right = make_command(
            &p_right,
            &format!("c2-r{r}-right"),
            "claim.acquire",
            json!({
                "session_id": s2_right,
                "expected_session_version": "1",
                "expected_work_version": p_right["data"]["runtime"]["work_version"].as_str().unwrap_or("0"),
                "ttl_seconds": 600,
            }),
        );

        let barrier = Arc::new(Barrier::new(2));
        let b1 = barrier.clone();
        let cfg1 = f.app_cfg.clone();
        let t1 = tokio::spawn(async move {
            let store = WorkstreamReadStore::from_config(cfg1);
            b1.wait().await;
            store
                .commands()
                .execute(TENANT, PROJECT, WORKER_1_TOKEN, cmd_left)
                .await
        });
        let b2 = barrier.clone();
        let cfg2 = f.app_cfg.clone();
        let t2 = tokio::spawn(async move {
            let store = WorkstreamReadStore::from_config(cfg2);
            b2.wait().await;
            store
                .commands()
                .execute(TENANT, PROJECT, WORKER_2_TOKEN, cmd_right)
                .await
        });
        let (r1, r2) = tokio::join!(t1, t2);
        let (res1, res2) = (r1.unwrap(), r2.unwrap());

        let (winner_token, winner_work, winner_lease, loser_err) = match (res1, res2) {
            (Ok(v), Err(e)) => (WORKER_1_TOKEN, "c2-left", v["receipt"]["data"].clone(), e),
            (Err(e), Ok(v)) => (WORKER_2_TOKEN, "c2-right", v["receipt"]["data"].clone(), e),
            (Ok(_), Ok(_)) => panic!("Class 2 round {r}: OVERLAPPING DOUBLE HOLD detected!"),
            (Err(e1), Err(e2)) => {
                panic!("Class 2 round {r}: BOTH failed on overlapping scope: w1={e1:?}, w2={e2:?}")
            }
        };
        assert!(
            matches!(loser_err, PgError::ResourceConflict),
            "Class 2 round {r}: overlapping scope loser MUST fail with ResourceConflict, got {loser_err:?}"
        );
        assert_eq!(
            active_claim_count(&f.admin, &["c2-left", "c2-right"]).await,
            1,
            "Class 2 round {r}: exact 1 active claim across overlapping scopes violated"
        );
        release_claim(
            &f.store,
            winner_token,
            winner_work,
            &winner_lease,
            &format!("c2-rel-{r}"),
        )
        .await;
        assert_eq!(
            active_claim_count(&f.admin, &["c2-left", "c2-right"]).await,
            0
        );
        class2_rounds += 1;
    }

    // -----------------------------------------------------------------------
    // Class 3 (25 rounds): Dual-client concurrent claim on DISJOINT scopes
    // (0 false serial blocking: BOTH must succeed in every single round!)
    // -----------------------------------------------------------------------
    let s3_left = start_session(
        &f.store,
        TENANT,
        PROJECT,
        WORKER_1_TOKEN,
        "c3-left",
        "c3-s-left",
    )
    .await;
    let s3_right = start_session(
        &f.store,
        TENANT,
        PROJECT,
        WORKER_2_TOKEN,
        "c3-right",
        "c3-s-right",
    )
    .await;

    for r in 0..25usize {
        if r % 2 == 0 {
            update_scope(&f.admin, "c3-left", vec!["src/part_a"], vec![]).await;
            update_scope(&f.admin, "c3-right", vec!["src/part_b"], vec![]).await;
        } else {
            // Segment boundary pair (`src/a` vs `src/ab`) must also never falsely serialize.
            update_scope(&f.admin, "c3-left", vec!["src/a"], vec![]).await;
            update_scope(&f.admin, "c3-right", vec!["src/ab"], vec![]).await;
        }

        let p_left = prepare_work(&f.store, TENANT, PROJECT, WORKER_1_TOKEN, "c3-left").await;
        let p_right = prepare_work(&f.store, TENANT, PROJECT, WORKER_2_TOKEN, "c3-right").await;
        let cmd_left = make_command(
            &p_left,
            &format!("c3-r{r}-left"),
            "claim.acquire",
            json!({
                "session_id": s3_left,
                "expected_session_version": "1",
                "expected_work_version": p_left["data"]["runtime"]["work_version"].as_str().unwrap_or("0"),
                "ttl_seconds": 600,
            }),
        );
        let cmd_right = make_command(
            &p_right,
            &format!("c3-r{r}-right"),
            "claim.acquire",
            json!({
                "session_id": s3_right,
                "expected_session_version": "1",
                "expected_work_version": p_right["data"]["runtime"]["work_version"].as_str().unwrap_or("0"),
                "ttl_seconds": 600,
            }),
        );

        let barrier = Arc::new(Barrier::new(2));
        let b1 = barrier.clone();
        let cfg1 = f.app_cfg.clone();
        let t1 = tokio::spawn(async move {
            let store = WorkstreamReadStore::from_config(cfg1);
            b1.wait().await;
            store
                .commands()
                .execute(TENANT, PROJECT, WORKER_1_TOKEN, cmd_left)
                .await
        });
        let b2 = barrier.clone();
        let cfg2 = f.app_cfg.clone();
        let t2 = tokio::spawn(async move {
            let store = WorkstreamReadStore::from_config(cfg2);
            b2.wait().await;
            store
                .commands()
                .execute(TENANT, PROJECT, WORKER_2_TOKEN, cmd_right)
                .await
        });
        let (r1, r2) = tokio::join!(t1, t2);
        let lease_left = r1
            .unwrap()
            .unwrap_or_else(|e| panic!("Class 3 round {r}: false serial block on c3-left: {e:?}"))
            ["receipt"]["data"]
            .clone();
        let lease_right = r2
            .unwrap()
            .unwrap_or_else(|e| panic!("Class 3 round {r}: false serial block on c3-right: {e:?}"))
            ["receipt"]["data"]
            .clone();

        assert_eq!(
            active_claim_count(&f.admin, &["c3-left", "c3-right"]).await,
            2,
            "Class 3 round {r}: BOTH disjoint claims must be concurrently active"
        );
        release_claim(
            &f.store,
            WORKER_1_TOKEN,
            "c3-left",
            &lease_left,
            &format!("c3-rel-left-{r}"),
        )
        .await;
        release_claim(
            &f.store,
            WORKER_2_TOKEN,
            "c3-right",
            &lease_right,
            &format!("c3-rel-right-{r}"),
        )
        .await;
        assert_eq!(
            active_claim_count(&f.admin, &["c3-left", "c3-right"]).await,
            0
        );
        class3_rounds += 1;
    }

    // -----------------------------------------------------------------------
    // Class 4 (25 rounds): Dual-client concurrent batch shard contention +
    // monotonic writer_generation + stale generation rejection + aggregator checks
    // -----------------------------------------------------------------------
    let batches = BatchShardingStore::from_config(f.app_cfg.clone());

    for r in 0..25usize {
        let parent_id = format!("c4-parent-{r:02}");
        let keys = vec![
            format!("r{r}-k1"),
            format!("r{r}-k2"),
            format!("r{r}-k3"),
            format!("r{r}-k4"),
        ];
        let manifest = batches
            .create_batch(&CreateBatchRequest {
                tenant_id: TENANT.into(),
                project_id: PROJECT.into(),
                parent_work_id: parent_id.clone(),
                input_keys: keys.clone(),
                shard_boundaries: vec![
                    ShardBoundarySpec {
                        shard_id: "s1".into(),
                        input_keys: vec![keys[0].clone(), keys[1].clone()],
                    },
                    ShardBoundarySpec {
                        shard_id: "s2".into(),
                        input_keys: vec![keys[2].clone(), keys[3].clone()],
                    },
                ],
                concurrency_cap: 2,
                stop_condition: BatchStopCondition {
                    max_failed_shards: Some(2),
                    fail_fast: false,
                },
                created_by_actor_id: "supervisor".into(),
            })
            .await
            .unwrap();
        assert_eq!(
            manifest.input_manifest_digest,
            compute_input_manifest_digest(&keys)
        );

        // Race 1 on `s1` -> EXACTLY 1 winner with `writer_generation == 1`, 1 `ClaimHeld`.
        let barrier1 = Arc::new(Barrier::new(2));
        let (b1, b2) = (barrier1.clone(), barrier1.clone());
        let (cfg1, cfg2) = (f.app_cfg.clone(), f.app_cfg.clone());
        let (bid1, bid2) = (manifest.batch_id.clone(), manifest.batch_id.clone());
        let t1 = tokio::spawn(async move {
            let store = BatchShardingStore::from_config(cfg1);
            b1.wait().await;
            store
                .claim_shard(&ClaimShardRequest {
                    tenant_id: TENANT.into(),
                    project_id: PROJECT.into(),
                    batch_id: bid1,
                    shard_id: "s1".into(),
                    actor_id: "worker-1".into(),
                    client_id: "cli-w1".into(),
                    session_id: format!("c4-r{r}-g1-w1"),
                })
                .await
        });
        let t2 = tokio::spawn(async move {
            let store = BatchShardingStore::from_config(cfg2);
            b2.wait().await;
            store
                .claim_shard(&ClaimShardRequest {
                    tenant_id: TENANT.into(),
                    project_id: PROJECT.into(),
                    batch_id: bid2,
                    shard_id: "s1".into(),
                    actor_id: "worker-2".into(),
                    client_id: "cli-w2".into(),
                    session_id: format!("c4-r{r}-g1-w2"),
                })
                .await
        });
        let (res1, res2) = tokio::join!(t1, t2);
        let pair1 = [res1.unwrap(), res2.unwrap()];
        assert_eq!(pair1.iter().filter(|x| x.is_ok()).count(), 1);
        assert_eq!(
            pair1
                .iter()
                .filter(|x| matches!(x, Err(PgError::ClaimHeld)))
                .count(),
            1
        );
        let gen1 = pair1.into_iter().find_map(Result::ok).unwrap();
        assert_eq!(gen1.writer_generation, 1);

        // Generation 1 fails transiently -> Race 2 on `s1` -> EXACTLY 1 winner with
        // strictly monotonic `writer_generation == 2`!
        let s1_failed = batches
            .report_shard(&ReportShardRequest {
                tenant_id: TENANT.into(),
                project_id: PROJECT.into(),
                batch_id: manifest.batch_id.clone(),
                shard_id: "s1".into(),
                expected_writer_generation: 1,
                outcome: ShardOutcome::Failed,
                output_keys: None,
                output_digest: None,
                failure_reason: Some("transient worker crash".into()),
            })
            .await
            .unwrap();
        assert_eq!(s1_failed.state, ShardState::Failed);

        let barrier2 = Arc::new(Barrier::new(2));
        let (b1, b2) = (barrier2.clone(), barrier2.clone());
        let (cfg1, cfg2) = (f.app_cfg.clone(), f.app_cfg.clone());
        let (bid1, bid2) = (manifest.batch_id.clone(), manifest.batch_id.clone());
        let t1 = tokio::spawn(async move {
            let store = BatchShardingStore::from_config(cfg1);
            b1.wait().await;
            store
                .claim_shard(&ClaimShardRequest {
                    tenant_id: TENANT.into(),
                    project_id: PROJECT.into(),
                    batch_id: bid1,
                    shard_id: "s1".into(),
                    actor_id: "worker-1".into(),
                    client_id: "cli-w1".into(),
                    session_id: format!("c4-r{r}-g2-w1"),
                })
                .await
        });
        let t2 = tokio::spawn(async move {
            let store = BatchShardingStore::from_config(cfg2);
            b2.wait().await;
            store
                .claim_shard(&ClaimShardRequest {
                    tenant_id: TENANT.into(),
                    project_id: PROJECT.into(),
                    batch_id: bid2,
                    shard_id: "s1".into(),
                    actor_id: "worker-2".into(),
                    client_id: "cli-w2".into(),
                    session_id: format!("c4-r{r}-g2-w2"),
                })
                .await
        });
        let (res1, res2) = tokio::join!(t1, t2);
        let pair2 = [res1.unwrap(), res2.unwrap()];
        assert_eq!(pair2.iter().filter(|x| x.is_ok()).count(), 1);
        assert_eq!(
            pair2
                .iter()
                .filter(|x| matches!(x, Err(PgError::ClaimHeld)))
                .count(),
            1
        );
        let gen2 = pair2.into_iter().find_map(Result::ok).unwrap();
        assert_eq!(gen2.writer_generation, 2);

        // Zombie generation-1 report MUST be rejected with `StaleFence`!
        assert!(matches!(
            batches
                .report_shard(&ReportShardRequest {
                    tenant_id: TENANT.into(),
                    project_id: PROJECT.into(),
                    batch_id: manifest.batch_id.clone(),
                    shard_id: "s1".into(),
                    expected_writer_generation: 1,
                    outcome: ShardOutcome::Succeeded,
                    output_keys: Some(vec![keys[0].clone(), keys[1].clone()]),
                    output_digest: Some(format!("sha256:zombie-{r}")),
                    failure_reason: None,
                })
                .await,
            Err(PgError::StaleFence)
        ));

        // Generation-2 succeeds `s1`, and `s2` completes cleanly.
        batches
            .report_shard(&ReportShardRequest {
                tenant_id: TENANT.into(),
                project_id: PROJECT.into(),
                batch_id: manifest.batch_id.clone(),
                shard_id: "s1".into(),
                expected_writer_generation: 2,
                outcome: ShardOutcome::Succeeded,
                output_keys: Some(vec![keys[0].clone(), keys[1].clone()]),
                output_digest: Some(format!("sha256:r{r}-s1-ok")),
                failure_reason: None,
            })
            .await
            .unwrap();
        let s2_claim = batches
            .claim_shard(&ClaimShardRequest {
                tenant_id: TENANT.into(),
                project_id: PROJECT.into(),
                batch_id: manifest.batch_id.clone(),
                shard_id: "s2".into(),
                actor_id: "worker-2".into(),
                client_id: "cli-w2".into(),
                session_id: format!("c4-r{r}-s2"),
            })
            .await
            .unwrap();
        batches
            .report_shard(&ReportShardRequest {
                tenant_id: TENANT.into(),
                project_id: PROJECT.into(),
                batch_id: manifest.batch_id.clone(),
                shard_id: "s2".into(),
                expected_writer_generation: s2_claim.writer_generation,
                outcome: ShardOutcome::Succeeded,
                output_keys: Some(vec![keys[2].clone(), keys[3].clone()]),
                output_digest: Some(format!("sha256:r{r}-s2-ok")),
                failure_reason: None,
            })
            .await
            .unwrap();

        // Aggregator rejects input manifest drift (0-input-drift).
        let drift_agg = batches
            .verify_aggregation(&VerifyAggregationRequest {
                tenant_id: TENANT.into(),
                project_id: PROJECT.into(),
                batch_id: manifest.batch_id.clone(),
                observed_input_digest: "0".repeat(64),
                verified_by_actor_id: "supervisor".into(),
            })
            .await
            .unwrap();
        assert!(!drift_agg.passed);
        assert!(!drift_agg.manifest_digest_verified);

        // Aggregator passes with exact input manifest digest, 0 omissions, 0 duplicates.
        let clean_agg = batches
            .verify_aggregation(&VerifyAggregationRequest {
                tenant_id: TENANT.into(),
                project_id: PROJECT.into(),
                batch_id: manifest.batch_id.clone(),
                observed_input_digest: manifest.input_manifest_digest.clone(),
                verified_by_actor_id: "supervisor".into(),
            })
            .await
            .unwrap();
        assert!(clean_agg.passed);
        assert!(clean_agg.manifest_digest_verified);
        assert!(clean_agg.omitted_keys.is_empty());
        assert!(clean_agg.duplicate_keys.is_empty());
        batches
            .require_batch_verified_pool(TENANT, PROJECT, &parent_id)
            .await
            .unwrap();

        class4_rounds += 1;
    }

    // Explicitly verify aggregator fail-closed detection for 1 omission and 1 duplication.
    {
        let omit_batch = batches
            .create_batch(&CreateBatchRequest {
                tenant_id: TENANT.into(),
                project_id: PROJECT.into(),
                parent_work_id: "c4-omission".into(),
                input_keys: vec!["k1".into(), "k2".into(), "k3".into(), "k4".into()],
                shard_boundaries: vec![
                    ShardBoundarySpec {
                        shard_id: "s1".into(),
                        input_keys: vec!["k1".into(), "k2".into()],
                    },
                    ShardBoundarySpec {
                        shard_id: "s2".into(),
                        input_keys: vec!["k3".into(), "k4".into()],
                    },
                ],
                concurrency_cap: 2,
                stop_condition: BatchStopCondition::default(),
                created_by_actor_id: "supervisor".into(),
            })
            .await
            .unwrap();
        let o1 = batches
            .claim_shard(&ClaimShardRequest {
                tenant_id: TENANT.into(),
                project_id: PROJECT.into(),
                batch_id: omit_batch.batch_id.clone(),
                shard_id: "s1".into(),
                actor_id: "worker-1".into(),
                client_id: "cli-w1".into(),
                session_id: "c4-o1".into(),
            })
            .await
            .unwrap();
        let o2 = batches
            .claim_shard(&ClaimShardRequest {
                tenant_id: TENANT.into(),
                project_id: PROJECT.into(),
                batch_id: omit_batch.batch_id.clone(),
                shard_id: "s2".into(),
                actor_id: "worker-2".into(),
                client_id: "cli-w2".into(),
                session_id: "c4-o2".into(),
            })
            .await
            .unwrap();
        batches
            .report_shard(&ReportShardRequest {
                tenant_id: TENANT.into(),
                project_id: PROJECT.into(),
                batch_id: omit_batch.batch_id.clone(),
                shard_id: "s1".into(),
                expected_writer_generation: o1.writer_generation,
                outcome: ShardOutcome::Succeeded,
                output_keys: Some(vec!["k1".into()]), // omits k2!
                output_digest: Some("sha256:o1".into()),
                failure_reason: None,
            })
            .await
            .unwrap();
        batches
            .report_shard(&ReportShardRequest {
                tenant_id: TENANT.into(),
                project_id: PROJECT.into(),
                batch_id: omit_batch.batch_id.clone(),
                shard_id: "s2".into(),
                expected_writer_generation: o2.writer_generation,
                outcome: ShardOutcome::Succeeded,
                output_keys: Some(vec!["k3".into(), "k4".into()]),
                output_digest: Some("sha256:o2".into()),
                failure_reason: None,
            })
            .await
            .unwrap();
        let omit_agg = batches
            .verify_aggregation(&VerifyAggregationRequest {
                tenant_id: TENANT.into(),
                project_id: PROJECT.into(),
                batch_id: omit_batch.batch_id.clone(),
                observed_input_digest: omit_batch.input_manifest_digest.clone(),
                verified_by_actor_id: "supervisor".into(),
            })
            .await
            .unwrap();
        assert!(!omit_agg.passed);
        assert_eq!(omit_agg.omitted_keys, vec!["k2".to_owned()]);
        assert!(omit_agg.duplicate_keys.is_empty());

        let dup_batch = batches
            .create_batch(&CreateBatchRequest {
                tenant_id: TENANT.into(),
                project_id: PROJECT.into(),
                parent_work_id: "c4-duplication".into(),
                input_keys: vec!["k1".into(), "k2".into(), "k3".into(), "k4".into()],
                shard_boundaries: vec![
                    ShardBoundarySpec {
                        shard_id: "s1".into(),
                        input_keys: vec!["k1".into(), "k2".into()],
                    },
                    ShardBoundarySpec {
                        shard_id: "s2".into(),
                        input_keys: vec!["k3".into(), "k4".into()],
                    },
                ],
                concurrency_cap: 2,
                stop_condition: BatchStopCondition::default(),
                created_by_actor_id: "supervisor".into(),
            })
            .await
            .unwrap();
        let d1 = batches
            .claim_shard(&ClaimShardRequest {
                tenant_id: TENANT.into(),
                project_id: PROJECT.into(),
                batch_id: dup_batch.batch_id.clone(),
                shard_id: "s1".into(),
                actor_id: "worker-1".into(),
                client_id: "cli-w1".into(),
                session_id: "c4-d1".into(),
            })
            .await
            .unwrap();
        let d2 = batches
            .claim_shard(&ClaimShardRequest {
                tenant_id: TENANT.into(),
                project_id: PROJECT.into(),
                batch_id: dup_batch.batch_id.clone(),
                shard_id: "s2".into(),
                actor_id: "worker-2".into(),
                client_id: "cli-w2".into(),
                session_id: "c4-d2".into(),
            })
            .await
            .unwrap();
        batches
            .report_shard(&ReportShardRequest {
                tenant_id: TENANT.into(),
                project_id: PROJECT.into(),
                batch_id: dup_batch.batch_id.clone(),
                shard_id: "s1".into(),
                expected_writer_generation: d1.writer_generation,
                outcome: ShardOutcome::Succeeded,
                output_keys: Some(vec!["k1".into(), "k2".into()]),
                output_digest: Some("sha256:d1".into()),
                failure_reason: None,
            })
            .await
            .unwrap();
        batches
            .report_shard(&ReportShardRequest {
                tenant_id: TENANT.into(),
                project_id: PROJECT.into(),
                batch_id: dup_batch.batch_id.clone(),
                shard_id: "s2".into(),
                expected_writer_generation: d2.writer_generation,
                outcome: ShardOutcome::Succeeded,
                output_keys: Some(vec!["k2".into(), "k3".into(), "k4".into()]), // duplicates k2!
                output_digest: Some("sha256:d2".into()),
                failure_reason: None,
            })
            .await
            .unwrap();
        let dup_agg = batches
            .verify_aggregation(&VerifyAggregationRequest {
                tenant_id: TENANT.into(),
                project_id: PROJECT.into(),
                batch_id: dup_batch.batch_id.clone(),
                observed_input_digest: dup_batch.input_manifest_digest.clone(),
                verified_by_actor_id: "supervisor".into(),
            })
            .await
            .unwrap();
        assert!(!dup_agg.passed);
        assert_eq!(dup_agg.duplicate_keys, vec!["k2".to_owned()]);
    }

    let total_rounds = class1_rounds + class2_rounds + class3_rounds + class4_rounds;
    println!(
        "[concurrency_100_round_dual_client_contention] passed={total_rounds}/100 (same_work={class1_rounds}/25, overlap_scope={class2_rounds}/25, disjoint_scope={class3_rounds}/25, batch_shards={class4_rounds}/25) double_holds=0 false_serials=0 stale_writes=0 elapsed_ms={}",
        started.elapsed().as_millis()
    );
    assert_eq!(class1_rounds, 25);
    assert_eq!(class2_rounds, 25);
    assert_eq!(class3_rounds, 25);
    assert_eq!(class4_rounds, 25);
    assert_eq!(total_rounds, 100);
}

#[tokio::test]
async fn review_check_frozen_claim() {
    use concurrency_env::*;
    let f = Box::pin(setup()).await;
    let wid = "c1-w-18";
    let sid = start_session(&f.store, TENANT, PROJECT, WORKER_1_TOKEN, wid, "probe-s1").await;
    let freezes = WriteFreezeStore::from_config(f.app_cfg.clone());
    let locked = freezes
        .freeze(&WriteFreezeRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            scope_kind: FreezeScopeKind::Work,
            target_id: wid.into(),
            trigger_kind: FreezeTriggerKind::UnknownExternalEffect,
            reason: "Result not confirmed".into(),
            release_condition: "Confirm prior action".into(),
            frozen_by_actor_id: "supervisor".into(),
        })
        .await
        .unwrap();
    assert_eq!(locked.status, FreezeStatus::Active);
    assert!(matches!(
        freezes
            .check_write_allowed_pool(TENANT, PROJECT, None, Some(wid), &[])
            .await,
        Err(PgError::ProjectNotAvailable)
    ));
    let p = prepare_work(&f.store, TENANT, PROJECT, WORKER_1_TOKEN, wid).await;
    let cmd = make_command(
        &p,
        "probe-claim",
        "claim.acquire",
        json!({"session_id":sid,"expected_session_version":"1","expected_work_version":p["data"]["runtime"]["work_version"].as_str().unwrap_or("0"),"ttl_seconds":600}),
    );
    let res = f
        .store
        .commands()
        .execute(TENANT, PROJECT, WORKER_1_TOKEN, cmd)
        .await;
    eprintln!(
        "freeze active, helper denies. Command claim.acquire success={} active claims={}",
        res.is_ok(),
        active_claim_count(&f.admin, &[wid]).await
    );
    assert!(res.is_err(), "frozen work should not be claimable");
}

#[tokio::test]
async fn review_check_feedback_from_recipient() {
    use order_export_env::*;
    let f = Box::pin(setup()).await;
    let a = "backend-retry";
    let b = "async-export-v2";
    let who = DEV_A_CODEX_TOKEN;
    let sa = f.start_sess(who, a, "review-source-session").await;
    let lesson=f.exec_ok(who,a,"review-propose","lesson.propose",json!({"session_id":sa,"expected_session_version":"1","content":{
     "title":"Synchronous export lock","original_words":"Use a local lock for synchronous export",
     "when_to_use":"Synchronous jobs","not_applicable":"Asynchronous jobs","observed_result":"Serializes exports",
     "scope":{"path_prefixes":["src/export/retry"],"task_tags":[]},"dependencies":{"documents":[],"decision_ids":[]}
 }})).await["lesson_id"].as_str().unwrap().to_owned();
    f.exec_ok(who,a,"review-confirm","lesson.confirm",json!({"session_id":sa,"expected_session_version":"1","lesson_id":lesson,"expected_lesson_version":"1"})).await;
    let sb = f.start_sess(who, b, "review-target-session").await;
    let recv = f.prepare(who, b).await;
    assert!(
        recv["data"]["lessons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["lesson_id"] == lesson)
    );
    let cmd = make_command(
        &recv,
        "review-feedback",
        "lesson.mark_not_applicable",
        json!({"session_id":sb,"expected_session_version":"1","lesson_id":lesson,"expected_lesson_version":"2","reason":"Not applicable to asynchronous export"}),
    );
    let res = f.reads.commands().execute(TENANT, PROJECT, who, cmd).await;
    eprintln!(
        "Lesson in B work.prepare; feedback from B accepted={}, failure={:?}",
        res.is_ok(),
        res.as_ref().err()
    );
    assert!(
        res.is_ok(),
        "cannot provide feedback from the task consuming the lesson"
    );
}

async fn b1_unfreeze_with_receipt(
    freezes: &WriteFreezeStore,
    freeze_id: String,
    condition: String,
) {
    use order_export_env::*;
    freezes
        .unfreeze(&UnfreezeRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            freeze_id,
            unfrozen_by_actor_id: "supervisor".into(),
            verification_receipt: VerificationReceipt {
                verified_condition: condition,
                evidence_ref: "audit:verified-safe-to-resume".into(),
                verified_by_actor_id: "supervisor".into(),
                summary: Some("Verified side effect settled cleanly".into()),
                evidence_digest: None,
            },
        })
        .await
        .unwrap();
}

async fn b1_phase_work_freeze_and_exemptions(
    f: &order_export_env::OrderExportFixture,
    freezes: &WriteFreezeStore,
) {
    use order_export_env::*;

    // Prepare `backend-retry` with an active claim and prepared execution BEFORE freezing.
    let runner_sess = f
        .start_sess(RUNNER_BACKEND_TOKEN, "backend-retry", "b1-runner-sess")
        .await;
    let p_pre = f.prepare(RUNNER_BACKEND_TOKEN, "backend-retry").await;
    let claim = f
        .exec_ok(
            RUNNER_BACKEND_TOKEN,
            "backend-retry",
            "b1-claim-pre",
            "claim.acquire",
            json!({
                "session_id": runner_sess,
                "expected_session_version": "1",
                "expected_work_version": p_pre["data"]["runtime"]["work_version"].as_str().unwrap_or("0"),
                "ttl_seconds": 600,
            }),
        )
        .await;
    let p_prep = f.prepare(RUNNER_BACKEND_TOKEN, "backend-retry").await;
    let intent = f
        .exec_ok(
            RUNNER_BACKEND_TOKEN,
            "backend-retry",
            "b1-exec-prep",
            "execution.prepare",
            json!({
                "session_id": runner_sess,
                "expected_session_version": "1",
                "claim_id": claim["claim_id"],
                "expected_fence": claim["fence"],
                "expected_lease_version": claim["lease_version"],
                "expected_work_version": p_prep["data"]["runtime"]["work_version"],
                "input_digest": INPUT_DIGEST,
                "declared_scope": ["src/export/retry"],
            }),
        )
        .await;

    // Activate a work-scoped write freeze on `backend-retry`.
    let cond_work = "Confirm external callback state before resuming".to_owned();
    let work_freeze = freezes
        .freeze(&WriteFreezeRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            scope_kind: FreezeScopeKind::Work,
            target_id: "backend-retry".into(),
            trigger_kind: FreezeTriggerKind::UnknownExternalEffect,
            reason: "Late callback state unconfirmed".into(),
            release_condition: cond_work.clone(),
            frozen_by_actor_id: "supervisor".into(),
        })
        .await
        .unwrap();

    // 1. Blocked progression: `execution.start` on frozen work MUST be rejected.
    let p_start = f.prepare(RUNNER_BACKEND_TOKEN, "backend-retry").await;
    let start_err = f
        .exec(
            RUNNER_BACKEND_TOKEN,
            "backend-retry",
            "b1-exec-start-blocked",
            "execution.start",
            json!({
                "session_id": runner_sess,
                "expected_session_version": "1",
                "claim_id": claim["claim_id"],
                "expected_fence": claim["fence"],
                "expected_lease_version": claim["lease_version"],
                "expected_work_version": p_start["data"]["runtime"]["work_version"],
                "execution_id": intent["execution_id"],
                "expected_execution_version": intent["execution_version"],
                "execution_mode": "caller_managed",
            }),
        )
        .await;
    assert!(
        matches!(start_err, Err(PgError::ProjectNotAvailable)),
        "execution.start must be blocked under active work freeze, got {start_err:?}"
    );

    // 2. Exempt recovery ops (`session.checkpoint`, `execution.cancel`, `claim.release`, `session.end`)
    // MUST still succeed on the frozen work item!
    let ckpt_ok = f
        .exec_ok(
            RUNNER_BACKEND_TOKEN,
            "backend-retry",
            "b1-frozen-ckpt",
            "session.checkpoint",
            json!({
                "session_id": runner_sess,
                "expected_session_version": "1",
                "context_hash": p_start["data"]["context_hash"],
                "next_action": "Await freeze verification receipt",
                "open_loops": ["Confirm external callback"],
                "claim_id": claim["claim_id"],
                "expected_fence": claim["fence"],
                "expected_lease_version": claim["lease_version"],
            }),
        )
        .await;
    assert_eq!(ckpt_ok["session_version"], "2");

    f.exec_ok(
        RUNNER_BACKEND_TOKEN,
        "backend-retry",
        "b1-frozen-cancel-exec",
        "execution.cancel",
        json!({
            "session_id": runner_sess,
            "expected_session_version": "2",
            "execution_id": intent["execution_id"],
            "expected_execution_version": intent["execution_version"],
        }),
    )
    .await;

    f.exec_ok(
        RUNNER_BACKEND_TOKEN,
        "backend-retry",
        "b1-frozen-release",
        "claim.release",
        json!({
            "session_id": runner_sess,
            "expected_session_version": "2",
            "claim_id": claim["claim_id"],
            "expected_fence": claim["fence"],
            "expected_lease_version": claim["lease_version"],
        }),
    )
    .await;

    f.exec_ok(
        RUNNER_BACKEND_TOKEN,
        "backend-retry",
        "b1-frozen-end-sess",
        "session.end",
        json!({
            "session_id": runner_sess,
            "expected_session_version": "2",
        }),
    )
    .await;

    // 3. Reads (`work.prepare`, `work.observe`, `command.inspect`) remain available under freeze.
    let _prep_ok = f.prepare(RUNNER_BACKEND_TOKEN, "backend-retry").await;
    let mut obs_q = make_query("work.observe");
    obs_q.work_id = Some("backend-retry".into());
    let obs_res = f
        .reads
        .query(TENANT, PROJECT, RUNNER_BACKEND_TOKEN, obs_q)
        .await;
    assert!(obs_res.is_ok(), "work.observe must succeed under freeze");
    let mut inspect_q = make_query("command.inspect");
    inspect_q.work_id = Some("backend-retry".into());
    inspect_q.request_id = Some("b1-frozen-ckpt".into());
    let inspect_res = f
        .reads
        .query(TENANT, PROJECT, RUNNER_BACKEND_TOKEN, inspect_q)
        .await
        .unwrap();
    assert_eq!(inspect_res["data"]["state"], "committed");

    // 4. Both direct `claim.acquire` and free-pool `task.claim_available` are blocked on frozen work.
    let grok_frozen_sess = f
        .start_sess(DEV_A_GROK_TOKEN, "backend-retry", "b1-grok-sess")
        .await;
    let p_frozen = f.prepare(DEV_A_GROK_TOKEN, "backend-retry").await;
    let direct_claim_err = f
        .exec(
            DEV_A_GROK_TOKEN,
            "backend-retry",
            "b1-direct-claim-blocked",
            "claim.acquire",
            json!({
                "session_id": grok_frozen_sess,
                "expected_session_version": "1",
                "expected_work_version": p_frozen["data"]["runtime"]["work_version"].as_str().unwrap_or("0"),
                "ttl_seconds": 600,
            }),
        )
        .await;
    assert!(
        matches!(direct_claim_err, Err(PgError::ProjectNotAvailable)),
        "claim.acquire must be blocked under work freeze, got {direct_claim_err:?}"
    );
    let free_claim_err = f
        .exec(
            DEV_A_GROK_TOKEN,
            "backend-retry",
            "b1-pool-claim-blocked",
            "task.claim_available",
            json!({
                "session_id": grok_frozen_sess,
                "expected_session_version": "1",
                "expected_responsibility_version": p_frozen["data"]["responsibility"]["version"],
                "expected_work_version": p_frozen["data"]["runtime"]["work_version"].as_str().unwrap_or("0"),
                "ttl_seconds": 600,
            }),
        )
        .await;
    assert!(
        matches!(free_claim_err, Err(PgError::ProjectNotAvailable)),
        "task.claim_available must be blocked under work freeze, got {free_claim_err:?}"
    );

    // 5. Unrelated unfrozen work (`frontend-ui`) in the SAME project continues claiming normally!
    let dev_b_sess = f
        .start_sess(DEV_B_TOKEN, "frontend-ui", "b1-front-sess")
        .await;
    let p_front = f.prepare(DEV_B_TOKEN, "frontend-ui").await;
    let front_claim = f
        .exec_ok(
            DEV_B_TOKEN,
            "frontend-ui",
            "b1-front-claim-ok",
            "task.claim_available",
            json!({
                "session_id": dev_b_sess,
                "expected_session_version": "1",
                "expected_responsibility_version": p_front["data"]["responsibility"]["version"],
                "expected_work_version": p_front["data"]["runtime"]["work_version"].as_str().unwrap_or("0"),
                "ttl_seconds": 600,
            }),
        )
        .await;
    assert_eq!(front_claim["state"], "active");

    b1_unfreeze_with_receipt(freezes, work_freeze.freeze_id, cond_work).await;
}

async fn b1_phase_complete_and_delivery_freeze(
    f: &order_export_env::OrderExportFixture,
    freezes: &WriteFreezeStore,
) {
    use order_export_env::*;

    let (runner_ev_sess, ev_id, ev_sha, _) = Box::pin(f.run_trusted_execution_and_submit_evidence(
        RUNNER_BACKEND_TOKEN,
        "backend-retry",
        &["src/export/retry"],
        &["src/export/retry/cancel.rs"],
        &["cargo.test.export_retry"],
        "backend-retry-b1-artifact",
        "b1-backend",
    ))
    .await;
    let rev_sess = f
        .start_sess(REVIEWER_TOKEN, "backend-retry", "b1-rev-sess")
        .await;
    let sup_sess = f
        .start_sess(SUPERVISOR_TOKEN, "backend-retry", "b1-sup-sess")
        .await;
    let round = f
        .exec_ok(
            RUNNER_BACKEND_TOKEN,
            "backend-retry",
            "b1-rev-open",
            "review.open",
            json!({
                "session_id": runner_ev_sess,
                "expected_session_version": "1",
                "evidence_id": ev_id,
            }),
        )
        .await;
    f.exec_ok(
        REVIEWER_TOKEN,
        "backend-retry",
        "b1-rev-accept",
        "review.accept",
        json!({
            "session_id": rev_sess,
            "expected_session_version": "1",
            "round_id": round["round_id"],
            "reason": "Independent approval ready for completion gate test",
        }),
    )
    .await;

    let cond_complete = "Verify release signoff before completing".to_owned();
    let complete_freeze = freezes
        .freeze(&WriteFreezeRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            scope_kind: FreezeScopeKind::Work,
            target_id: "backend-retry".into(),
            trigger_kind: FreezeTriggerKind::Manual,
            reason: "Hold completion during verification".into(),
            release_condition: cond_complete.clone(),
            frozen_by_actor_id: "supervisor".into(),
        })
        .await
        .unwrap();
    let complete_err = f
        .exec(
            SUPERVISOR_TOKEN,
            "backend-retry",
            "b1-complete-blocked",
            "work.complete",
            json!({
                "session_id": sup_sess,
                "expected_session_version": "1",
                "evidence_id": ev_id,
                "context_complete": true,
            }),
        )
        .await;
    assert!(
        matches!(complete_err, Err(PgError::ProjectNotAvailable)),
        "work.complete must be blocked under work freeze, got {complete_err:?}"
    );
    assert_ne!(f.work_runtime("backend-retry").await.0, "completed");

    b1_unfreeze_with_receipt(freezes, complete_freeze.freeze_id, cond_complete).await;
    let completed = f
        .exec_ok(
            SUPERVISOR_TOKEN,
            "backend-retry",
            "b1-complete-ok",
            "work.complete",
            json!({
                "session_id": sup_sess,
                "expected_session_version": "1",
                "evidence_id": ev_id,
                "context_complete": true,
            }),
        )
        .await;
    let receipt_id = completed["receipt_id"].as_str().unwrap().to_owned();

    // Freeze before delivery export publish -> blocked; unfreeze -> publish succeeds;
    // freeze again -> delivery.export.revoke (revocation exempt) succeeds!
    let cond_delivery = "Confirm consumer contract stability".to_owned();
    let delivery_freeze = freezes
        .freeze(&WriteFreezeRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            scope_kind: FreezeScopeKind::Work,
            target_id: "backend-retry".into(),
            trigger_kind: FreezeTriggerKind::AuthorityChange,
            reason: "Pause delivery export publication".into(),
            release_condition: cond_delivery.clone(),
            frozen_by_actor_id: "supervisor".into(),
        })
        .await
        .unwrap();
    let consumer_prep = f.prepare(SUPERVISOR_TOKEN, "integration-verify").await;
    let pub_err = f
        .exec(
            SUPERVISOR_TOKEN,
            "backend-retry",
            "b1-export-publish-blocked",
            "delivery.export.publish",
            json!({
                "session_id": sup_sess,
                "expected_session_version": "1",
                "consumer_work_id": "integration-verify",
                "expected_consumer_contract_hash": consumer_prep["data"]["contract_hash"],
                "expected_consumer_ownership_version": consumer_prep["data"]["ownership_version"],
                "receipt_id": receipt_id,
                "expected_artifact_sha256": ev_sha,
            }),
        )
        .await;
    assert!(
        matches!(pub_err, Err(PgError::ProjectNotAvailable)),
        "delivery.export.publish must be blocked under freeze, got {pub_err:?}"
    );
    b1_unfreeze_with_receipt(freezes, delivery_freeze.freeze_id, cond_delivery).await;
    let export_pub = f
        .publish_export(
            &sup_sess,
            "integration-verify",
            &receipt_id,
            &ev_sha,
            "b1-export-publish-ok",
        )
        .await;
    let cond_revoke = "Re-enable exports after revocation audit".to_owned();
    let revoke_freeze = freezes
        .freeze(&WriteFreezeRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            scope_kind: FreezeScopeKind::Work,
            target_id: "backend-retry".into(),
            trigger_kind: FreezeTriggerKind::ContractViolation,
            reason: "Revoke published export under active freeze".into(),
            release_condition: cond_revoke.clone(),
            frozen_by_actor_id: "supervisor".into(),
        })
        .await
        .unwrap();
    f.exec_ok(
        SUPERVISOR_TOKEN,
        "backend-retry",
        "b1-export-revoke-exempt",
        "delivery.export.revoke",
        json!({
            "session_id": sup_sess,
            "expected_session_version": "1",
            "export_id": export_pub["export_id"],
            "expected_export_version": export_pub["export_version"],
        }),
    )
    .await;
    b1_unfreeze_with_receipt(freezes, revoke_freeze.freeze_id, cond_revoke).await;
}

async fn b1_phase_resource_freeze_handoff_and_replay(
    f: &order_export_env::OrderExportFixture,
    freezes: &WriteFreezeStore,
) {
    use order_export_env::*;

    // 6. Resource-path freeze (`src/export/retry`) blocks `handoff.accept` on `async-export-v2`
    // while `handoff.inspect` remains exempt, and exact replay of a committed `handoff.accept`
    // still recovers its receipt even after re-freezing!
    let ho_s1 = f
        .start_sess(DEV_A_GROK_TOKEN, "async-export-v2", "b1-ho-s1")
        .await;
    let ho_s2 = f
        .start_sess(DEV_A_CODEX_TOKEN, "async-export-v2", "b1-ho-s2")
        .await;
    let p_a2 = f.prepare(DEV_A_GROK_TOKEN, "async-export-v2").await;
    let a2_claim = f
        .exec_ok(
            DEV_A_GROK_TOKEN,
            "async-export-v2",
            "b1-a2-claim",
            "task.claim_available",
            json!({
                "session_id": ho_s1,
                "expected_session_version": "1",
                "expected_responsibility_version": p_a2["data"]["responsibility"]["version"],
                "expected_work_version": p_a2["data"]["runtime"]["work_version"].as_str().unwrap_or("0"),
                "ttl_seconds": 600,
            }),
        )
        .await;
    let p_a2_ckpt = f.prepare(DEV_A_GROK_TOKEN, "async-export-v2").await;
    f.exec_ok(
        DEV_A_GROK_TOKEN,
        "async-export-v2",
        "b1-a2-ckpt",
        "session.checkpoint",
        json!({
            "session_id": ho_s1,
            "expected_session_version": "1",
            "context_hash": p_a2_ckpt["data"]["context_hash"],
            "next_action": "Hand off async export pipeline to codex",
            "open_loops": ["Verify distributed lease"],
            "claim_id": a2_claim["claim_id"],
            "expected_fence": a2_claim["fence"],
            "expected_lease_version": a2_claim["lease_version"],
        }),
    )
    .await;
    let now_ms = server_now_ms(&f.admin).await;
    let ho_prop = f
        .exec_ok(
            DEV_A_GROK_TOKEN,
            "async-export-v2",
            "b1-ho-propose",
            "handoff.propose",
            json!({
                "session_id": ho_s1,
                "expected_session_version": "2",
                "handoff_id": "b1-ho-1",
                "kind": "execution",
                "to_person_id": "dev-a",
                "proposed_successor": {
                    "kind": "agent_run",
                    "person_id": "dev-a",
                    "agent_id": "dev-a-codex",
                    "binding_id": "bind-dev-a-codex"
                },
                "proposer_fence": a2_claim["fence"],
                "now_ms": now_ms,
            }),
        )
        .await;

    let cond_res = "Clear src/export/retry path freeze".to_owned();
    let res_freeze = freezes
        .freeze(&WriteFreezeRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            scope_kind: FreezeScopeKind::Resource,
            target_id: "src/export/retry".into(),
            trigger_kind: FreezeTriggerKind::ContractViolation,
            reason: "Protect shared retry path during hotfix".into(),
            release_condition: cond_res.clone(),
            frozen_by_actor_id: "supervisor".into(),
        })
        .await
        .unwrap();

    // `handoff.inspect` is exempt even while resource path is frozen.
    let ho_insp = f
        .exec_ok(
            DEV_A_CODEX_TOKEN,
            "async-export-v2",
            "b1-ho-inspect-exempt",
            "handoff.inspect",
            json!({
                "session_id": ho_s2,
                "expected_session_version": "1",
                "handoff_id": "b1-ho-1",
                "expected_handoff_version": ho_prop["version"],
                "inspector_person_id": "dev-a",
                "now_ms": now_ms,
            }),
        )
        .await;
    // `handoff.accept` is blocked by the matching `src/export/retry` resource freeze!
    let ho_accept_args = json!({
        "session_id": ho_s2,
        "expected_session_version": "1",
        "handoff_id": "b1-ho-1",
        "expected_handoff_version": ho_insp["version"],
        "acceptor_person_id": "dev-a",
        "successor_execution": {
            "kind": "agent_run",
            "person_id": "dev-a",
            "agent_id": "dev-a-codex",
            "binding_id": "bind-dev-a-codex"
        },
        "expected_current_fence": a2_claim["fence"],
        "inspection_request_id": "b1-ho-inspect-exempt",
        "now_ms": now_ms,
    });
    let ho_accept_err = f
        .exec(
            DEV_A_CODEX_TOKEN,
            "async-export-v2",
            "b1-ho-accept-blocked",
            "handoff.accept",
            ho_accept_args.clone(),
        )
        .await;
    assert!(
        matches!(ho_accept_err, Err(PgError::ProjectNotAvailable)),
        "handoff.accept must be blocked by resource-path freeze, got {ho_accept_err:?}"
    );

    // Unfreeze -> `handoff.accept` succeeds, then re-freezing still permits exact idempotent replay!
    b1_unfreeze_with_receipt(freezes, res_freeze.freeze_id, cond_res).await;
    let p_a2_accept = f.prepare(DEV_A_CODEX_TOKEN, "async-export-v2").await;
    let accept_cmd = make_command(
        &p_a2_accept,
        "b1-ho-accept-ok",
        "handoff.accept",
        ho_accept_args,
    );
    let committed_accept = f
        .reads
        .commands()
        .execute(TENANT, PROJECT, DEV_A_CODEX_TOKEN, accept_cmd.clone())
        .await
        .unwrap();
    assert_eq!(committed_accept["receipt"]["data"]["status"], "accepted");

    let _post_commit_freeze = freezes
        .freeze(&WriteFreezeRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            scope_kind: FreezeScopeKind::Work,
            target_id: "async-export-v2".into(),
            trigger_kind: FreezeTriggerKind::Manual,
            reason: "Post-commit freeze verifying replay recovery".into(),
            release_condition: "Done testing replay".into(),
            frozen_by_actor_id: "supervisor".into(),
        })
        .await
        .unwrap();
    let replayed_accept = f
        .reads
        .commands()
        .execute(TENANT, PROJECT, DEV_A_CODEX_TOKEN, accept_cmd)
        .await
        .unwrap();
    assert_eq!(replayed_accept["replayed"], true);
    assert_eq!(replayed_accept["receipt"], committed_accept["receipt"]);
}

#[tokio::test]
async fn fix_b1_write_freeze_enforced_in_command_execution_with_exemptions() {
    use order_export_env::*;
    let f = Box::pin(setup()).await;
    let freezes = WriteFreezeStore::from_config(f.app_cfg.clone());
    Box::pin(b1_phase_work_freeze_and_exemptions(&f, &freezes)).await;
    Box::pin(b1_phase_complete_and_delivery_freeze(&f, &freezes)).await;
    Box::pin(b1_phase_resource_freeze_handoff_and_replay(&f, &freezes)).await;
}

async fn b2_run_batch_complete_gate(f: &order_export_env::OrderExportFixture) {
    use order_export_env::*;
    let batches = BatchShardingStore::from_config(f.app_cfg.clone());
    let work_id = "async-export-v2";

    // Satisfy ALL non-batch prerequisites of `work.complete` (execution + evidence + independent review).
    let (runner_sess, ev_id, _, _) = Box::pin(f.run_trusted_execution_and_submit_evidence(
        RUNNER_ASYNC2_TOKEN,
        work_id,
        &["src/export/retry"],
        &["src/export/retry/batch_parent.rs"],
        &["cargo.test.async_export_v2"],
        "batch-parent-verified-artifact",
        "b2-parent",
    ))
    .await;
    let rev_sess = f.start_sess(REVIEWER_TOKEN, work_id, "b2-rev-sess").await;
    let sup_sess = f.start_sess(SUPERVISOR_TOKEN, work_id, "b2-sup-sess").await;
    let round = f
        .exec_ok(
            RUNNER_ASYNC2_TOKEN,
            work_id,
            "b2-rev-open",
            "review.open",
            json!({
                "session_id": runner_sess,
                "expected_session_version": "1",
                "evidence_id": ev_id,
            }),
        )
        .await;
    f.exec_ok(
        REVIEWER_TOKEN,
        work_id,
        "b2-rev-accept",
        "review.accept",
        json!({
            "session_id": rev_sess,
            "expected_session_version": "1",
            "round_id": round["round_id"],
            "reason": "Independent approval before batch completion verification",
        }),
    )
    .await;

    // Create a 2-shard batch owned by `async-export-v2`.
    let batch = batches
        .create_batch(&CreateBatchRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            parent_work_id: work_id.into(),
            input_keys: vec!["k-1".into(), "k-2".into(), "k-3".into(), "k-4".into()],
            shard_boundaries: vec![
                ShardBoundarySpec {
                    shard_id: "shard-1".into(),
                    input_keys: vec!["k-1".into(), "k-2".into()],
                },
                ShardBoundarySpec {
                    shard_id: "shard-2".into(),
                    input_keys: vec!["k-3".into(), "k-4".into()],
                },
            ],
            concurrency_cap: 2,
            stop_condition: BatchStopCondition::default(),
            created_by_actor_id: "supervisor".into(),
        })
        .await
        .unwrap();

    // Case A: Only shard-1 succeeded (shard-2 missing) -> real `work.complete` MUST reject!
    let s1 = batches
        .claim_shard(&ClaimShardRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            batch_id: batch.batch_id.clone(),
            shard_id: "shard-1".into(),
            actor_id: "dev-a-grok".into(),
            client_id: "grok-cli".into(),
            session_id: "b2-s1".into(),
        })
        .await
        .unwrap();
    batches
        .report_shard(&ReportShardRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            batch_id: batch.batch_id.clone(),
            shard_id: "shard-1".into(),
            expected_writer_generation: s1.writer_generation,
            outcome: ShardOutcome::Succeeded,
            output_keys: Some(vec!["k-1".into(), "k-2".into()]),
            output_digest: Some(sha256_hex(b"shard-1-out")),
            failure_reason: None,
        })
        .await
        .unwrap();

    let missing_err = f
        .exec(
            SUPERVISOR_TOKEN,
            work_id,
            "b2-complete-missing-shard",
            "work.complete",
            json!({
                "session_id": sup_sess,
                "expected_session_version": "1",
                "evidence_id": ev_id,
                "context_complete": true,
            }),
        )
        .await;
    assert!(
        matches!(missing_err, Err(PgError::PreconditionsChanged)),
        "work.complete must fail with PreconditionsChanged when a shard is missing, got {missing_err:?}"
    );
    assert_ne!(f.work_runtime(work_id).await.0, "completed");

    // Failed aggregation attempt while shard-2 is missing keeps `work.complete` rejected.
    let failed_agg = batches
        .verify_aggregation(&VerifyAggregationRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            batch_id: batch.batch_id.clone(),
            observed_input_digest: batch.input_manifest_digest.clone(),
            verified_by_actor_id: "supervisor".into(),
        })
        .await
        .unwrap();
    assert!(!failed_agg.passed);
    assert_eq!(failed_agg.omitted_keys, vec!["k-3", "k-4"]);

    // Complete shard-2 and pass initial aggregation verification.
    let s2 = batches
        .claim_shard(&ClaimShardRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            batch_id: batch.batch_id.clone(),
            shard_id: "shard-2".into(),
            actor_id: "dev-a-codex".into(),
            client_id: "codex-cli".into(),
            session_id: "b2-s2".into(),
        })
        .await
        .unwrap();
    batches
        .report_shard(&ReportShardRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            batch_id: batch.batch_id.clone(),
            shard_id: "shard-2".into(),
            expected_writer_generation: s2.writer_generation,
            outcome: ShardOutcome::Succeeded,
            output_keys: Some(vec!["k-3".into(), "k-4".into()]),
            output_digest: Some(sha256_hex(b"shard-2-out-v1")),
            failure_reason: None,
        })
        .await
        .unwrap();
    let initial_agg = batches
        .verify_aggregation(&VerifyAggregationRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            batch_id: batch.batch_id.clone(),
            observed_input_digest: batch.input_manifest_digest.clone(),
            verified_by_actor_id: "supervisor".into(),
        })
        .await
        .unwrap();
    assert!(initial_agg.passed);

    // Case B: Input drift occurs on shard-2 AFTER verification -> real `work.complete` MUST reject!
    let (reopened_s2, new_manifest_digest) = batches
        .update_shard_input(
            TENANT,
            PROJECT,
            &batch.batch_id,
            "shard-2",
            vec!["k-3".into(), "k-4".into(), "k-5".into()],
            "supervisor",
        )
        .await
        .unwrap();
    assert_eq!(reopened_s2.state, ShardState::Pending);
    assert_eq!(reopened_s2.writer_generation, s2.writer_generation);
    assert_ne!(new_manifest_digest, batch.input_manifest_digest);

    let drift_err = f
        .exec(
            SUPERVISOR_TOKEN,
            work_id,
            "b2-complete-after-input-drift",
            "work.complete",
            json!({
                "session_id": sup_sess,
                "expected_session_version": "1",
                "evidence_id": ev_id,
                "context_complete": true,
            }),
        )
        .await;
    assert!(
        matches!(drift_err, Err(PgError::PreconditionsChanged)),
        "work.complete must fail with PreconditionsChanged after shard input drift, got {drift_err:?}"
    );
    assert_ne!(f.work_runtime(work_id).await.0, "completed");

    // Case C: Repair ONLY the drifted shard-2 (shard-1 stays Succeeded untouched at gen=1),
    // re-verify aggregation against the new manifest digest -> real `work.complete` SUCCEEDS!
    let s2_retry = batches
        .claim_shard(&ClaimShardRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            batch_id: batch.batch_id.clone(),
            shard_id: "shard-2".into(),
            actor_id: "dev-a-codex".into(),
            client_id: "codex-cli".into(),
            session_id: "b2-s2-retry".into(),
        })
        .await
        .unwrap();
    assert_eq!(s2_retry.writer_generation, s2.writer_generation + 1);
    batches
        .report_shard(&ReportShardRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            batch_id: batch.batch_id.clone(),
            shard_id: "shard-2".into(),
            expected_writer_generation: s2_retry.writer_generation,
            outcome: ShardOutcome::Succeeded,
            output_keys: Some(vec!["k-3".into(), "k-4".into(), "k-5".into()]),
            output_digest: Some(sha256_hex(b"shard-2-out-v2")),
            failure_reason: None,
        })
        .await
        .unwrap();

    // Passing stale old manifest digest must fail closed.
    let stale_agg = batches
        .verify_aggregation(&VerifyAggregationRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            batch_id: batch.batch_id.clone(),
            observed_input_digest: batch.input_manifest_digest.clone(),
            verified_by_actor_id: "supervisor".into(),
        })
        .await
        .unwrap();
    assert!(!stale_agg.passed);
    assert!(!stale_agg.manifest_digest_verified);

    // Re-verify against the updated manifest digest -> passes cleanly!
    let final_agg = batches
        .verify_aggregation(&VerifyAggregationRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            batch_id: batch.batch_id.clone(),
            observed_input_digest: new_manifest_digest.clone(),
            verified_by_actor_id: "supervisor".into(),
        })
        .await
        .unwrap();
    assert!(final_agg.passed);
    let updated_batch = batches
        .get_batch(TENANT, PROJECT, &batch.batch_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(updated_batch.shards[0].writer_generation, 1);
    assert_eq!(updated_batch.shards[0].state, ShardState::Succeeded);
    assert_eq!(updated_batch.shards[1].writer_generation, 2);
    assert_eq!(updated_batch.shards[1].state, ShardState::Succeeded);

    // Now real `work.complete` MUST succeed!
    let completed = f
        .exec_ok(
            SUPERVISOR_TOKEN,
            work_id,
            "b2-complete-after-reverify",
            "work.complete",
            json!({
                "session_id": sup_sess,
                "expected_session_version": "1",
                "evidence_id": ev_id,
                "context_complete": true,
            }),
        )
        .await;
    assert!(completed["receipt_id"].as_str().is_some());
    let (rt_state, rt_sel, _) = f.work_runtime(work_id).await;
    assert_eq!(rt_state, "completed");
    assert!(rt_sel.is_some());
}

#[tokio::test]
async fn fix_b2_batch_sharding_gate_enforced_in_real_work_complete() {
    use order_export_env::*;
    let f = Box::pin(setup()).await;
    Box::pin(b2_run_batch_complete_gate(&f)).await;
}

async fn b3_run_cross_task_feedback_checks(f: &order_export_env::OrderExportFixture) {
    use order_export_env::*;

    // Provision two additional agents:
    // - `dev-c-agent` (person `dev-c`): authorized ONLY on stream 5 (`async-export-v2`),
    //   NO read permission on stream 1 (`backend-retry`).
    // - `dev-d-agent` (person `dev-d`): authorized on streams 1 and 5 (project-scoped grant),
    //   used to test wrong-actor offer_token rejection and distinct-person counterexample counting.
    const DEV_C_TOKEN: &str =
        "awr1.oer-c1.a00000000000000000000000000000000000000000000000000000000000000a";
    const DEV_D_TOKEN: &str =
        "awr1.oer-d1.b00000000000000000000000000000000000000000000000000000000000000b";

    f.admin
        .batch_execute(
            "INSERT INTO awr_team.actors(tenant_id, id, kind, display_name, status) VALUES
                ('order-export-tenant', 'dev-c-agent', 'agent', 'Dev C Scoped Agent', 'active'),
                ('order-export-tenant', 'dev-d-agent', 'agent', 'Dev D Full Agent', 'active');
             INSERT INTO awr_team.project_memberships(
                tenant_id, project_id, actor_id, role, independent_review, assignment_grant, business_roles
             ) VALUES
                ('order-export-tenant', 'order-export-project', 'dev-c-agent', 'developer', false, false, '[\"developer\"]'),
                ('order-export-tenant', 'order-export-project', 'dev-d-agent', 'developer', false, false, '[\"developer\"]');
             INSERT INTO awr_team.persons(tenant_id, project_id, id, display_name, status) VALUES
                ('order-export-tenant', 'order-export-project', 'dev-c', 'Developer C', 'active'),
                ('order-export-tenant', 'order-export-project', 'dev-d', 'Developer D', 'active');
             INSERT INTO awr_team.person_agent_bindings(tenant_id, project_id, id, person_id, agent_id, status) VALUES
                ('order-export-tenant', 'order-export-project', 'bind-dev-c-agent', 'dev-c', 'dev-c-agent', 'active'),
                ('order-export-tenant', 'order-export-project', 'bind-dev-d-agent', 'dev-d', 'dev-d-agent', 'active');",
        )
        .await
        .unwrap();
    insert_credential(
        &f.admin,
        TENANT,
        "oer-c1",
        "dev-c-agent",
        "cli-dev-c",
        DEV_C_TOKEN,
    )
    .await;
    insert_credential(
        &f.admin,
        TENANT,
        "oer-d1",
        "dev-d-agent",
        "cli-dev-d",
        DEV_D_TOKEN,
    )
    .await;
    // dev-c-agent ONLY gets stream 5 (`ws-async2`), NOT stream 1 (`ws-backend`).
    insert_stream_grant(
        &f.admin,
        TENANT,
        PROJECT,
        "dev-c-agent",
        "cli-dev-c",
        5,
        true,
        true,
        false,
        false,
    )
    .await;
    // dev-d-agent gets streams 1 and 5.
    for stream in [1u128, 5] {
        insert_stream_grant(
            &f.admin,
            TENANT,
            PROJECT,
            "dev-d-agent",
            "cli-dev-d",
            stream,
            true,
            true,
            false,
            false,
        )
        .await;
    }
    let dev_actions = &[
        AuthorizedAction::Inspect,
        AuthorizedAction::ClaimCoordination,
        AuthorizedAction::StartWork,
    ];
    issue_agent_grant(
        &f.db,
        TENANT,
        PROJECT,
        "grant-dev-c-ws5",
        "supervisor",
        "dev-c",
        "dev-c-agent",
        "cli-dev-c",
        "bind-dev-c-agent",
        AuthorizationScope::Workstream {
            project_id: PROJECT.into(),
            workstream_id: Id::from(5).to_string(),
        },
        dev_actions,
    )
    .await;
    issue_agent_grant(
        &f.db,
        TENANT,
        PROJECT,
        "grant-dev-d-proj",
        "supervisor",
        "dev-d",
        "dev-d-agent",
        "cli-dev-d",
        "bind-dev-d-agent",
        AuthorizationScope::Project {
            project_id: PROJECT.into(),
        },
        dev_actions,
    )
    .await;

    let src_work = "backend-retry";
    let dst_work = "async-export-v2";
    let unrelated_work = "frontend-ui";

    let sa = f
        .start_sess(DEV_A_CODEX_TOKEN, src_work, "b3-src-sess")
        .await;
    let sb_a = f
        .start_sess(DEV_A_CODEX_TOKEN, dst_work, "b3-dst-a-sess")
        .await;
    let sb_c = f.start_sess(DEV_C_TOKEN, dst_work, "b3-dst-c-sess").await;
    let sb_d = f.start_sess(DEV_D_TOKEN, dst_work, "b3-dst-d-sess").await;
    let sf_a = f
        .start_sess(DEV_A_CODEX_TOKEN, unrelated_work, "b3-front-a-sess")
        .await;

    let make_lesson = |title: &str| {
        json!({
            "title": title,
            "original_words": format!("{title}: guard retries on sync lock"),
            "when_to_use": "Synchronous retry loops under src/export/retry",
            "not_applicable": "Asynchronous distributed queue workers",
            "observed_result": "Avoided duplicate export writes",
            "scope": {"path_prefixes": ["src/export/retry"], "task_tags": []},
            "dependencies": {"documents": [], "decision_ids": []}
        })
    };

    // Propose & confirm L1, L2, and L_rev; also leave L_cand unconfirmed (private candidate).
    let l1 = f
        .exec_ok(
            DEV_A_CODEX_TOKEN,
            src_work,
            "b3-prop-l1",
            "lesson.propose",
            json!({"session_id": sa, "expected_session_version": "1", "content": make_lesson("L1 sync lock")}),
        )
        .await["lesson_id"]
        .as_str()
        .unwrap()
        .to_owned();
    f.exec_ok(
        DEV_A_CODEX_TOKEN,
        src_work,
        "b3-conf-l1",
        "lesson.confirm",
        json!({"session_id": sa, "expected_session_version": "1", "lesson_id": l1, "expected_lesson_version": "1"}),
    )
    .await;

    let l2 = f
        .exec_ok(
            DEV_A_CODEX_TOKEN,
            src_work,
            "b3-prop-l2",
            "lesson.propose",
            json!({"session_id": sa, "expected_session_version": "1", "content": make_lesson("L2 legacy lock")}),
        )
        .await["lesson_id"]
        .as_str()
        .unwrap()
        .to_owned();
    f.exec_ok(
        DEV_A_CODEX_TOKEN,
        src_work,
        "b3-conf-l2",
        "lesson.confirm",
        json!({"session_id": sa, "expected_session_version": "1", "lesson_id": l2, "expected_lesson_version": "1"}),
    )
    .await;

    let l_rev = f
        .exec_ok(
            DEV_A_CODEX_TOKEN,
            src_work,
            "b3-prop-lrev",
            "lesson.propose",
            json!({"session_id": sa, "expected_session_version": "1", "content": make_lesson("L_rev to revoke")}),
        )
        .await["lesson_id"]
        .as_str()
        .unwrap()
        .to_owned();
    f.exec_ok(
        DEV_A_CODEX_TOKEN,
        src_work,
        "b3-conf-lrev",
        "lesson.confirm",
        json!({"session_id": sa, "expected_session_version": "1", "lesson_id": l_rev, "expected_lesson_version": "1"}),
    )
    .await;

    let l_cand = f
        .exec_ok(
            DEV_A_CODEX_TOKEN,
            src_work,
            "b3-prop-lcand",
            "lesson.propose",
            json!({"session_id": sa, "expected_session_version": "1", "content": make_lesson("L_cand private")}),
        )
        .await["lesson_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // `work.prepare` on `async-export-v2` for authorized `dev-a-codex` delivers L1, L2, L_rev.
    let prep_dst = f.prepare(DEV_A_CODEX_TOKEN, dst_work).await;
    let find_token = |prep: &Value, lid: &str| -> String {
        prep["data"]["lessons"]
            .as_array()
            .unwrap()
            .iter()
            .find(|l| l["lesson_id"] == lid)
            .unwrap()["offer_token"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let tok_l1_dst = find_token(&prep_dst, &l1);
    let tok_lrev_dst = find_token(&prep_dst, &l_rev);
    let prep_src = f.prepare(DEV_A_CODEX_TOKEN, src_work).await;
    let tok_l1_src = find_token(&prep_src, &l1);

    // 1. Authorized recipient succeeds WITH `offer_token` (L1) and WITHOUT `offer_token` (L2).
    let ok_with_tok = f
        .exec_ok(
            DEV_A_CODEX_TOKEN,
            dst_work,
            "b3-fb-l1-with-tok",
            "lesson.mark_not_applicable",
            json!({
                "session_id": sb_a,
                "expected_session_version": "1",
                "lesson_id": l1,
                "expected_lesson_version": "2",
                "reason": "Async export uses distributed lease",
                "offer_token": tok_l1_dst,
            }),
        )
        .await;
    assert_eq!(ok_with_tok["duplicate_feedback"], false);
    let l1_stats = f
        .reads
        .lesson_stats(TENANT, PROJECT, DEV_A_CODEX_TOKEN, Some(&l1))
        .await
        .unwrap();
    assert_eq!(l1_stats.delivered_count, 1);
    assert_eq!(l1_stats.not_applicable_count, 1);
    assert_eq!(l1_stats.outcomes.not_adopted, 1);

    let ok_no_tok = f
        .exec_ok(
            DEV_A_CODEX_TOKEN,
            dst_work,
            "b3-fb-l2-no-tok",
            "lesson.mark_not_applicable",
            json!({
                "session_id": sb_a,
                "expected_session_version": "1",
                "lesson_id": l2,
                "expected_lesson_version": "2",
                "reason": "Legacy lock does not apply to async pipeline",
            }),
        )
        .await;
    assert_eq!(ok_no_tok["duplicate_feedback"], false);

    // 2. Unauthorized / invalid / tampered / wrong-work / wrong-actor / expired / unrelated scope -> DENIED!
    // 2a. Unauthorized actor (no read grant on source stream 1) -> Forbidden (both without & with stolen token).
    assert!(matches!(
        f.exec(
            DEV_C_TOKEN,
            dst_work,
            "b3-unauth-c-notok",
            "lesson.mark_not_applicable",
            json!({
                "session_id": sb_c,
                "expected_session_version": "1",
                "lesson_id": l1,
                "expected_lesson_version": "2",
                "reason": "Unauthorized stream probe",
            }),
        )
        .await,
        Err(PgError::Forbidden)
    ));
    assert!(matches!(
        f.exec(
            DEV_C_TOKEN,
            dst_work,
            "b3-unauth-c-stolen-tok",
            "lesson.mark_not_applicable",
            json!({
                "session_id": sb_c,
                "expected_session_version": "1",
                "lesson_id": l1,
                "expected_lesson_version": "2",
                "reason": "Stolen token without source read authority",
                "offer_token": tok_l1_dst,
            }),
        )
        .await,
        Err(PgError::Forbidden)
    ));

    // 2b. Private candidate cannot be referenced cross-task even by its own author -> Forbidden.
    assert!(matches!(
        f.exec(
            DEV_A_CODEX_TOKEN,
            dst_work,
            "b3-cand-cross-task",
            "lesson.mark_not_applicable",
            json!({
                "session_id": sb_a,
                "expected_session_version": "1",
                "lesson_id": l_cand,
                "expected_lesson_version": "1",
                "reason": "Cannot mark unconfirmed candidate cross-task",
            }),
        )
        .await,
        Err(PgError::Forbidden)
    ));

    // 2c. Tampered offer_token -> Forbidden.
    let mut tampered_tok = tok_l1_dst.clone();
    let replacement_ch = if tampered_tok.ends_with('a') {
        'b'
    } else {
        'a'
    };
    tampered_tok.pop();
    tampered_tok.push(replacement_ch);
    assert!(matches!(
        f.exec(
            DEV_A_CODEX_TOKEN,
            dst_work,
            "b3-tampered-tok",
            "lesson.mark_not_applicable",
            json!({
                "session_id": sb_a,
                "expected_session_version": "1",
                "lesson_id": l1,
                "expected_lesson_version": "2",
                "reason": "Tampered HMAC must be rejected",
                "offer_token": tampered_tok,
            }),
        )
        .await,
        Err(PgError::Forbidden)
    ));

    // 2d. Wrong-actor offer_token (dev-d submits dev-a's token) -> Forbidden.
    assert!(matches!(
        f.exec(
            DEV_D_TOKEN,
            dst_work,
            "b3-wrong-actor-tok",
            "lesson.mark_not_applicable",
            json!({
                "session_id": sb_d,
                "expected_session_version": "1",
                "lesson_id": l1,
                "expected_lesson_version": "2",
                "reason": "Token bound to dev-a must not work for dev-d",
                "offer_token": tok_l1_dst,
            }),
        )
        .await,
        Err(PgError::Forbidden)
    ));

    // 2e. Wrong-work offer_token (token minted for `backend-retry` submitted on `async-export-v2`) -> Forbidden.
    assert!(matches!(
        f.exec(
            DEV_A_CODEX_TOKEN,
            dst_work,
            "b3-wrong-work-tok",
            "lesson.mark_not_applicable",
            json!({
                "session_id": sb_a,
                "expected_session_version": "1",
                "lesson_id": l1,
                "expected_lesson_version": "2",
                "reason": "Token bound to backend-retry must not work on async-export-v2",
                "offer_token": tok_l1_src,
            }),
        )
        .await,
        Err(PgError::Forbidden)
    ));

    // 2f. Expired offer_token -> PreconditionsChanged.
    let expired_tok = mint_lesson_offer_token(
        &LessonOfferTokenClaims {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            reader_person_id: "dev-a".into(),
            work_id: dst_work.into(),
            lesson_id: l1.clone(),
            lesson_version: 2,
            context_hash: prep_dst["data"]["context_hash"].as_str().unwrap().into(),
            expires_at_unix_ms: 1_000,
        },
        prep_dst["coordinator_epoch"].as_str().unwrap(),
    );
    assert!(matches!(
        f.exec(
            DEV_A_CODEX_TOKEN,
            dst_work,
            "b3-expired-tok",
            "lesson.mark_not_applicable",
            json!({
                "session_id": sb_a,
                "expected_session_version": "1",
                "lesson_id": l1,
                "expected_lesson_version": "2",
                "reason": "Expired token must fail closed",
                "offer_token": expired_tok,
            }),
        )
        .await,
        Err(PgError::PreconditionsChanged)
    ));

    // 2g. Unrelated-scope work item (`frontend-ui`, scope `src/ui/export`) -> Forbidden!
    assert!(matches!(
        f.exec(
            DEV_A_CODEX_TOKEN,
            unrelated_work,
            "b3-unrelated-scope",
            "lesson.mark_not_applicable",
            json!({
                "session_id": sf_a,
                "expected_session_version": "1",
                "lesson_id": l1,
                "expected_lesson_version": "2",
                "reason": "Unrelated frontend work must not feedback on backend retry lesson",
            }),
        )
        .await,
        Err(PgError::Forbidden)
    ));

    // 3. Revoked lesson -> omitted from `work.prepare` and rejected on feedback (`PreconditionsChanged`).
    f.exec_ok(
        DEV_A_CODEX_TOKEN,
        src_work,
        "b3-revoke-lrev",
        "lesson.revoke",
        json!({
            "session_id": sa,
            "expected_session_version": "1",
            "lesson_id": l_rev,
            "expected_lesson_version": "2",
            "revocation_reason": "Withdrawn after retry architecture changed",
        }),
    )
    .await;
    let prep_after_rev = f.prepare(DEV_A_CODEX_TOKEN, dst_work).await;
    assert!(
        !prep_after_rev["data"]["lessons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["lesson_id"] == l_rev),
        "revoked lesson must no longer appear in work.prepare"
    );
    assert!(matches!(
        f.exec(
            DEV_A_CODEX_TOKEN,
            dst_work,
            "b3-fb-revoked-with-old-tok",
            "lesson.mark_not_applicable",
            json!({
                "session_id": sb_a,
                "expected_session_version": "1",
                "lesson_id": l_rev,
                "expected_lesson_version": "2",
                "reason": "Old offer token against revoked lesson must fail",
                "offer_token": tok_lrev_dst,
            }),
        )
        .await,
        Err(PgError::PreconditionsChanged)
    ));
    assert!(matches!(
        f.exec(
            DEV_A_CODEX_TOKEN,
            dst_work,
            "b3-fb-revoked-v3",
            "lesson.mark_not_applicable",
            json!({
                "session_id": sb_a,
                "expected_session_version": "1",
                "lesson_id": l_rev,
                "expected_lesson_version": "3",
                "reason": "Revoked lesson must never accept feedback",
            }),
        )
        .await,
        Err(PgError::PreconditionsChanged)
    ));

    // 4. Duplicate feedback from the SAME actor on the SAME consuming task (new request_id & new session)
    // must NOT double-count in `lesson_feedback`, `lesson_stats`, or counterexample staleness threshold!
    let sb_a_second = f
        .start_sess(DEV_A_CODEX_TOKEN, dst_work, "b3-dst-a-sess-2")
        .await;
    let dup_res = f
        .exec_ok(
            DEV_A_CODEX_TOKEN,
            dst_work,
            "b3-fb-l1-dup-new-req",
            "lesson.mark_not_applicable",
            json!({
                "session_id": sb_a_second,
                "expected_session_version": "1",
                "lesson_id": l1,
                "expected_lesson_version": "2",
                "reason": "Duplicate submission from same person on same task",
                "offer_token": tok_l1_dst,
            }),
        )
        .await;
    assert_eq!(dup_res["duplicate_feedback"], true);

    let fb_rows_after_dup: i64 = f
        .admin
        .query_one(
            "SELECT count(*) FROM awr_team.lesson_feedback
             WHERE tenant_id=$1 AND project_id=$2 AND lesson_id=$3",
            &[&TENANT, &PROJECT, &l1],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(
        fb_rows_after_dup, 1,
        "duplicate feedback must not insert a second lesson_feedback row"
    );
    let l1_recheck_after_dup: bool = f
        .admin
        .query_one(
            "SELECT recheck_required FROM awr_team.lessons
             WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
            &[&TENANT, &PROJECT, &l1],
        )
        .await
        .unwrap()
        .get(0);
    assert!(
        !l1_recheck_after_dup,
        "duplicate feedback from same person/task must not trip the >=2 staleness threshold"
    );
    let l1_stats_after_dup = f
        .reads
        .lesson_stats(TENANT, PROJECT, DEV_A_CODEX_TOKEN, Some(&l1))
        .await
        .unwrap();
    assert_eq!(l1_stats_after_dup.not_applicable_count, 1);

    // A genuinely DISTINCT second actor (`dev-d-agent` with their own offer_token) DOES count
    // as the 2nd counterexample and pauses L1 for recheck!
    let prep_dst_d = f.prepare(DEV_D_TOKEN, dst_work).await;
    let tok_l1_dst_d = find_token(&prep_dst_d, &l1);
    let second_actor_res = f
        .exec_ok(
            DEV_D_TOKEN,
            dst_work,
            "b3-fb-l1-second-person",
            "lesson.mark_not_applicable",
            json!({
                "session_id": sb_d,
                "expected_session_version": "1",
                "lesson_id": l1,
                "expected_lesson_version": "2",
                "reason": "Independent second developer confirms not applicable to async export",
                "offer_token": tok_l1_dst_d,
            }),
        )
        .await;
    assert_eq!(second_actor_res["duplicate_feedback"], false);

    let fb_rows_after_second: i64 = f
        .admin
        .query_one(
            "SELECT count(*) FROM awr_team.lesson_feedback
             WHERE tenant_id=$1 AND project_id=$2 AND lesson_id=$3",
            &[&TENANT, &PROJECT, &l1],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(fb_rows_after_second, 2);
    let l1_recheck_after_second: bool = f
        .admin
        .query_one(
            "SELECT recheck_required FROM awr_team.lessons
             WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
            &[&TENANT, &PROJECT, &l1],
        )
        .await
        .unwrap()
        .get(0);
    assert!(
        l1_recheck_after_second,
        "two distinct actors reporting not_applicable must pause L1 for recheck"
    );
}

#[tokio::test]
async fn fix_b3_cross_task_lesson_feedback_auth_revocation_and_dedup() {
    use order_export_env::*;
    let f = Box::pin(setup()).await;
    Box::pin(b3_run_cross_task_feedback_checks(&f)).await;
}

#[tokio::test]
async fn audit19_stale_verification() {
    use order_export_env::*;
    let f = Box::pin(setup()).await;
    let runner_token = RUNNER_BACKEND_TOKEN;
    let work_id = "backend-retry";
    let tag = "audit-unattached";
    let declared_scope = ["src/export/retry"];
    let observed_paths = ["src/export/retry/cancel.rs"];
    let artifact_text = "backend-retry-new-output";
    let runner_sess = f
        .start_sess(runner_token, work_id, &format!("{tag}-runner-sess"))
        .await;
    let p = f.prepare(runner_token, work_id).await;
    let claim = if p["data"]["responsibility"]["relation"] == "pool" {
        f.exec_ok(
                    runner_token,
                    work_id,
                    &format!("{tag}-claim"),
                    "task.claim_available",
                    json!({
                        "session_id": runner_sess,
                        "expected_session_version": "1",
                        "expected_responsibility_version": p["data"]["responsibility"]["version"],
                        "expected_work_version": p["data"]["runtime"]["work_version"].as_str().unwrap_or("0"),
                        "ttl_seconds": 600,
                    }),
                )
                .await
    } else {
        f.exec_ok(
                    runner_token,
                    work_id,
                    &format!("{tag}-claim"),
                    "claim.acquire",
                    json!({
                        "session_id": runner_sess,
                        "expected_session_version": "1",
                        "expected_work_version": p["data"]["runtime"]["work_version"].as_str().unwrap_or("0"),
                        "ttl_seconds": 600,
                    }),
                )
                .await
    };

    let p = f.prepare(runner_token, work_id).await;
    let intent = f
        .exec_ok(
            runner_token,
            work_id,
            &format!("{tag}-exec-prep"),
            "execution.prepare",
            json!({
                "session_id": runner_sess,
                "expected_session_version": "1",
                "claim_id": claim["claim_id"],
                "expected_fence": claim["fence"],
                "expected_lease_version": claim["lease_version"],
                "expected_work_version": p["data"]["runtime"]["work_version"],
                "input_digest": INPUT_DIGEST,
                "declared_scope": declared_scope,
            }),
        )
        .await;

    let p = f.prepare(runner_token, work_id).await;
    let started = f
        .exec(
            runner_token,
            work_id,
            &format!("{tag}-exec-start"),
            "execution.start",
            json!({
                "session_id": runner_sess,
                "expected_session_version": "1",
                "claim_id": claim["claim_id"],
                "expected_fence": claim["fence"],
                "expected_lease_version": claim["lease_version"],
                "expected_work_version": p["data"]["runtime"]["work_version"],
                "execution_id": intent["execution_id"],
                "expected_execution_version": intent["execution_version"],
                "execution_mode": "caller_managed",
            }),
        )
        .await
        .unwrap();
    assert_eq!(started["execution_authorized"], true);
    let exec_version = started["receipt"]["data"]["execution_version"].clone();

    let output_digest = sha256_hex(artifact_text.as_bytes());
    f.exec_ok(
        runner_token,
        work_id,
        &format!("{tag}-exec-attest"),
        "execution.attest",
        json!({
            "session_id": runner_sess,
            "expected_session_version": "1",
            "execution_id": intent["execution_id"],
            "expected_execution_version": exec_version,
            "facts": {
                "outcome": "succeeded",
                "input_digest": INPUT_DIGEST,
                "output_digest": output_digest,
                "environment_digest": ENV_DIGEST,
                "observed_paths": observed_paths,
                "executor_stopped": true,
                "note": format!("Trusted execution succeeded for {work_id} ({tag})"),
            }
        }),
    )
    .await;

    let other = sha256_hex(b"other output");
    f.exec_ok(runner_token,work_id,"submit-other-digest","evidence.submit",json!({
        "session_id":runner_sess, "expected_session_version":"1",
        "input_digest":INPUT_DIGEST,"dirty_tree":false,
        "payload":{"passed":true,"output_digest":other,"verified_checks":["cargo.test.export_retry"]}
    })).await;
    let mut q = make_query("work.observe");
    q.work_id = Some(work_id.into());
    let observed = f
        .reads
        .query(TENANT, PROJECT, runner_token, q)
        .await
        .unwrap();
    let facts = &observed["data"]["five_facts"];
    eprintln!(
        "current={output_digest}, declared={other}, verified={}",
        facts["verified"]
    );
    assert_eq!(facts["implemented"]["artifact_digest"], output_digest);
    assert_ne!(
        facts["verified"]["status"], "satisfied",
        "report pertains to another result"
    );
}
