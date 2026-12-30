#![cfg(feature = "pg-tests")]
//! Batch 3A PG integration tests: cross-workstream selective invalidation,
//! distinct diagnostic reasons, proactive inbox revalidation notices,
//! independent discover/read/adopt/run boundary auth, and cycle rejection.
mod common;

use awr_core::{
    AgentAuthorization, AuthorizationScope, AuthorizationStatus, AuthorizedAction,
    DeliveryVersionPolicy, ExecutionSubjectKind, Id, IssueAuthorizationRequest, PersonId,
    VerifiableCapability, Workstream, WorkstreamCatalog, WorkstreamDependencyEdge, WorkstreamState,
    WorkstreamWorkBinding,
};
use awr_team::{
    CrossWorkstreamDependencyPolicy, CrossWorkstreamReviewAssurance, DependencyAcceptanceMode,
    ExecutionSettlementMode, ExecutionSettlementPolicy, SourceActivationPlan, WorkContract, WorkId,
    WorkstreamBundle, WorkstreamContract,
};
use awr_team_pg::{
    AuthorizationStore, IngestRequest, PgError, SourceFile, SourceStore, WorkstreamCommand,
    WorkstreamQuery, WorkstreamReadStore, validate_cross_stream_graph, workstream_credential_hash,
};
use serde_json::{Value, json};
use sha2::Digest;
use std::collections::BTreeSet;
use std::sync::MutexGuard;
use tokio_postgres::Client;

const TENANT: &str = "selective-tenant";
const PROJECT: &str = "selective-project";
const SIMULATED_POLICY: &str = "caller_managed_execution_and_simulated_member_review";

const PROVIDER_TOKEN: &str =
    "awr1.sel-provider.1111111111111111111111111111111111111111111111111111111111111111";
const CONSUMER_TOKEN: &str =
    "awr1.sel-consumer.2222222222222222222222222222222222222222222222222222222222222222";
const REVIEWER_TOKEN: &str =
    "awr1.sel-reviewer.3333333333333333333333333333333333333333333333333333333333333333";
const SUPERVISOR_TOKEN: &str =
    "awr1.sel-supervisor.4444444444444444444444444444444444444444444444444444444444444444";
const INDEPENDENT_TOKEN: &str =
    "awr1.sel-indep.5555555555555555555555555555555555555555555555555555555555555555";

const INPUT_DIGEST: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const ENV_DIGEST: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn hex_sha256(bytes: &[u8]) -> String {
    let digest = sha2::Sha256::digest(bytes);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn query(op: &str) -> WorkstreamQuery {
    serde_json::from_value(json!({"protocol_version": 1, "op": op})).unwrap()
}

fn command(prepared: &Value, request: &str, op: &str, args: Value) -> WorkstreamCommand {
    serde_json::from_value(json!({
        "protocol_version": 1,
        "request_id": request,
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

struct ThreeStreamFixture {
    _guard: MutexGuard<'static, ()>,
    admin: Client,
    db: String,
    reads: WorkstreamReadStore,
    sources: SourceStore,
    bundle: WorkstreamBundle,
}

fn make_contract(
    id: &str,
    workspace: &str,
    scope_path: &str,
    deps: Vec<(&str, Option<DeliveryVersionPolicy>)>,
) -> WorkContract {
    let mut required_dependencies = Vec::new();
    let mut dependency_acceptance = std::collections::BTreeMap::new();
    for (dep, policy) in deps {
        required_dependencies.push(dep.to_string());
        if let Some(version_policy) = policy {
            dependency_acceptance.insert(
                dep.to_string(),
                DependencyAcceptanceMode::CrossWorkstream(CrossWorkstreamDependencyPolicy {
                    review_assurance: CrossWorkstreamReviewAssurance::SimulatedMemberIndependent,
                    version_policy,
                }),
            );
        }
    }
    WorkContract {
        codec: if dependency_acceptance.is_empty() {
            WorkContract::CODEC_V4.into()
        } else {
            WorkContract::CODEC_V6.into()
        },
        work_id: WorkId::new(id).unwrap(),
        external_key: id.into(),
        goals: vec!["three-goals".into()],
        hard_rules: vec!["preserve selective boundaries".into()],
        scope_paths: vec![scope_path.into()],
        acceptance: vec![format!("verified {id} v1")],
        required_dependencies,
        completion_policy: SIMULATED_POLICY.into(),
        verification_requirements: vec![format!("verify {id}")],
        dependency_acceptance,
        execution_settlement: Some(ExecutionSettlementPolicy {
            mode: ExecutionSettlementMode::IndependentWorkspaceV1,
            workspace_id: workspace.into(),
        }),
        examples: None,
        logical_resources: vec![],
        required_completion_stages: Vec::new(),
        manual_attestation_policy: None,
    }
}

fn make_three_stream_bundle() -> WorkstreamBundle {
    let catalog = WorkstreamCatalog {
        version: awr_core::WORKSTREAM_CATALOG_VERSION,
        project_id: PROJECT.into(),
        legacy_default: None,
        workstreams: vec![
            Workstream {
                id: Id::from(1),
                project_id: PROJECT.into(),
                external_key: "provider-stream".into(),
                title: "Provider Stream".into(),
                state: WorkstreamState::Active,
                authority_version: 1,
                goal_keys: vec!["three-goals".into()],
                acceptance_contracts: vec![],
            },
            Workstream {
                id: Id::from(2),
                project_id: PROJECT.into(),
                external_key: "consumer-stream".into(),
                title: "Consumer Stream".into(),
                state: WorkstreamState::Active,
                authority_version: 1,
                goal_keys: vec!["three-goals".into()],
                acceptance_contracts: vec![],
            },
            Workstream {
                id: Id::from(3),
                project_id: PROJECT.into(),
                external_key: "independent-stream".into(),
                title: "Independent Stream".into(),
                state: WorkstreamState::Active,
                authority_version: 1,
                goal_keys: vec!["three-goals".into()],
                acceptance_contracts: vec![],
            },
        ],
    };
    let contracts = vec![
        WorkstreamContract {
            workstream_id: Id::from(1),
            contract: make_contract("provider-a", "ws-provider", "src/provider", vec![]),
        },
        WorkstreamContract {
            workstream_id: Id::from(2),
            contract: make_contract(
                "consumer-current",
                "ws-consumer-current",
                "src/consumer-current",
                vec![("provider-a", Some(DeliveryVersionPolicy::CurrentContract))],
            ),
        },
        WorkstreamContract {
            workstream_id: Id::from(2),
            contract: make_contract(
                "consumer-fixed",
                "ws-consumer-fixed",
                "src/consumer-fixed",
                vec![("provider-a", Some(DeliveryVersionPolicy::FixedDelivery))],
            ),
        },
        WorkstreamContract {
            workstream_id: Id::from(3),
            contract: make_contract("independent-c", "ws-independent", "src/independent", vec![]),
        },
    ];
    let bundle = WorkstreamBundle {
        codec: WorkstreamBundle::CODEC_V6.into(),
        catalog,
        contracts,
    };
    bundle.validate(PROJECT).unwrap();
    bundle
}

async fn issue_agent_grant(
    db: &str,
    id: &str,
    member: &str,
    actor: &str,
    client: &str,
    binding: &str,
    scope: AuthorizationScope,
    actions: BTreeSet<AuthorizedAction>,
    capabilities: Vec<VerifiableCapability>,
    parent_id: Option<String>,
) {
    AuthorizationStore::from_config(common::with_app_role(&common::test_config(), db))
        .issue(
            TENANT,
            PROJECT,
            &IssueAuthorizationRequest {
                request_key: format!("req-{id}"),
                authorization: AgentAuthorization {
                    id: id.into(),
                    authorizer_person_id: PersonId::new("supervisor").unwrap(),
                    responsible_person_id: PersonId::new(member).unwrap(),
                    subject_kind: ExecutionSubjectKind::Agent,
                    subject_id: actor.into(),
                    client_id: client.into(),
                    session_id: None,
                    model_id: None,
                    scope,
                    actions,
                    expires_at_ms: None,
                    status: AuthorizationStatus::Active,
                    revoked_at_ms: None,
                    revoked_by: None,
                    verifiable_capabilities: capabilities,
                    self_reported_skill_hints: vec![],
                    parent_authorization_id: parent_id,
                    maintainer_person_id: None,
                    created_at_ms: 1000,
                    binding_id: Some(binding.into()),
                },
            },
        )
        .await
        .unwrap();
}

async fn setup_three_streams() -> ThreeStreamFixture {
    let (guard, admin, db) = common::fresh_team_schema().await;
    admin
        .batch_execute(
            "INSERT INTO awr_team.tenants(id,name,status) VALUES ('selective-tenant','Selective','active');
             INSERT INTO awr_team.projects(tenant_id,id,key,mode,coordinator_epoch,status)
                VALUES ('selective-tenant','selective-project','sel','team','epoch-1','active');
             INSERT INTO awr_team.work_scopes(tenant_id,project_id,id,name,status)
                VALUES ('selective-tenant','selective-project','main','Main','active');
             INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status) VALUES
                ('selective-tenant','provider-agent','agent','Provider Agent','active'),
                ('selective-tenant','consumer-agent','agent','Consumer Agent','active'),
                ('selective-tenant','independent-agent','agent','Independent Agent','active'),
                ('selective-tenant','reviewer-agent','agent','Reviewer Agent','active'),
                ('selective-tenant','person-provider','agent','Simulated Provider Member','active'),
                ('selective-tenant','person-consumer','agent','Simulated Consumer Member','active'),
                ('selective-tenant','person-independent','agent','Simulated Independent Member','active'),
                ('selective-tenant','person-reviewer','agent','Simulated Reviewer Member','active'),
                ('selective-tenant','supervisor','human','Supervisor','active');
             INSERT INTO awr_team.project_memberships(tenant_id,project_id,actor_id,role,agent_review,assignment_grant) VALUES
                ('selective-tenant','selective-project','provider-agent','developer',false,false),
                ('selective-tenant','selective-project','consumer-agent','developer',false,false),
                ('selective-tenant','selective-project','independent-agent','developer',false,false),
                ('selective-tenant','selective-project','reviewer-agent','developer',true,false),
                ('selective-tenant','selective-project','person-provider','developer',false,false),
                ('selective-tenant','selective-project','person-consumer','developer',false,false),
                ('selective-tenant','selective-project','person-independent','developer',false,false),
                ('selective-tenant','selective-project','person-reviewer','developer',false,false),
                ('selective-tenant','selective-project','supervisor','admin',false,true);
             INSERT INTO awr_team.persons(tenant_id,project_id,id,display_name,status,member_identity) VALUES
                ('selective-tenant','selective-project','supervisor','Supervisor','active',NULL),
                ('selective-tenant','selective-project','person-provider','Provider Member','active','{\"kind\":\"simulated_member\",\"controller_ref\":\"sel-controller\"}'),
                ('selective-tenant','selective-project','person-consumer','Consumer Member','active','{\"kind\":\"simulated_member\",\"controller_ref\":\"sel-controller\"}'),
                ('selective-tenant','selective-project','person-independent','Independent Member','active','{\"kind\":\"simulated_member\",\"controller_ref\":\"sel-controller\"}'),
                ('selective-tenant','selective-project','person-reviewer','Reviewer Member','active','{\"kind\":\"simulated_member\",\"controller_ref\":\"sel-controller\"}');
             INSERT INTO awr_team.person_agent_bindings(tenant_id,project_id,id,person_id,agent_id,status) VALUES
                ('selective-tenant','selective-project','bind-provider','person-provider','provider-agent','active'),
                ('selective-tenant','selective-project','bind-consumer','person-consumer','consumer-agent','active'),
                ('selective-tenant','selective-project','bind-independent','person-independent','independent-agent','active'),
                ('selective-tenant','selective-project','bind-reviewer','person-reviewer','reviewer-agent','active');",
        )
        .await
        .unwrap();

    for (cred_id, actor, client, token) in [
        (
            "sel-provider",
            "provider-agent",
            "cli-provider",
            PROVIDER_TOKEN,
        ),
        (
            "sel-consumer",
            "consumer-agent",
            "cli-consumer",
            CONSUMER_TOKEN,
        ),
        (
            "sel-indep",
            "independent-agent",
            "cli-independent",
            INDEPENDENT_TOKEN,
        ),
        (
            "sel-reviewer",
            "reviewer-agent",
            "cli-reviewer",
            REVIEWER_TOKEN,
        ),
        (
            "sel-supervisor",
            "supervisor",
            "cli-supervisor",
            SUPERVISOR_TOKEN,
        ),
    ] {
        let hash = workstream_credential_hash(token).unwrap();
        admin
            .execute(
                "INSERT INTO awr_team.credentials(tenant_id,id,actor_id,client_id,secret_hash)
                 VALUES ($1,$2,$3,$4,$5)",
                &[&TENANT, &cred_id, &actor, &client, &hash],
            )
            .await
            .unwrap();
    }

    let bundle = make_three_stream_bundle();
    let app_cfg = common::with_app_role(&common::test_config(), &db);
    let sources = SourceStore::from_config(app_cfg.clone());
    let candidate = sources
        .ingest(IngestRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            actor_id: "provider-agent".into(),
            parser_version: "workstreams/6".into(),
            files: vec![SourceFile {
                path: "workstreams.json".into(),
                bytes: serde_json::to_vec(&bundle).unwrap(),
            }],
        })
        .await
        .unwrap();
    sources
        .approve(
            TENANT,
            PROJECT,
            &candidate.proposal_id,
            "supervisor",
            &candidate.manifest_digest,
        )
        .await
        .unwrap();
    sources
        .activate_workstreams(
            TENANT,
            PROJECT,
            "supervisor",
            &candidate.proposal_id,
            &SourceActivationPlan {
                candidate_digest: candidate.manifest_digest.clone(),
                approved_candidate_digest: candidate.manifest_digest.clone(),
                parser_version: candidate.parser_version.clone(),
                expected_authority_epoch: candidate.base_epoch.clone(),
            },
        )
        .await
        .unwrap();

    // Grant strict per-stream access: provider-agent ONLY sees stream 1,
    // consumer-agent ONLY sees stream 2, reviewer & supervisor see all 3 streams.
    for (actor, client, stream, can_manage) in [
        ("provider-agent", "cli-provider", 1u128, false),
        ("consumer-agent", "cli-consumer", 2u128, false),
        ("independent-agent", "cli-independent", 3u128, false),
        ("reviewer-agent", "cli-reviewer", 1u128, false),
        ("reviewer-agent", "cli-reviewer", 2u128, false),
        ("reviewer-agent", "cli-reviewer", 3u128, false),
        ("supervisor", "cli-supervisor", 1u128, true),
        ("supervisor", "cli-supervisor", 2u128, true),
        ("supervisor", "cli-supervisor", 3u128, true),
    ] {
        admin
            .execute(
                "INSERT INTO awr_team.workstream_grants(
                    tenant_id,project_id,actor_id,client_id,workstream_id,
                    authority_version,can_read,can_write,can_manage)
                 VALUES ($1,$2,$3,$4,$5,1,true,true,$6)",
                &[
                    &TENANT,
                    &PROJECT,
                    &actor,
                    &client,
                    &Id::from(stream).to_string(),
                    &can_manage,
                ],
            )
            .await
            .unwrap();
    }

    let worker_actions = BTreeSet::from([
        AuthorizedAction::Inspect,
        AuthorizedAction::ClaimCoordination,
        AuthorizedAction::StartWork,
    ]);
    let reviewer_actions = BTreeSet::from([AuthorizedAction::Inspect, AuthorizedAction::Review]);
    issue_agent_grant(
        &db,
        "grant-provider",
        "person-provider",
        "provider-agent",
        "cli-provider",
        "bind-provider",
        AuthorizationScope::Workstream {
            project_id: PROJECT.into(),
            workstream_id: Id::from(1).to_string(),
        },
        worker_actions.clone(),
        vec![],
        None,
    )
    .await;
    issue_agent_grant(
        &db,
        "grant-consumer",
        "person-consumer",
        "consumer-agent",
        "cli-consumer",
        "bind-consumer",
        AuthorizationScope::Workstream {
            project_id: PROJECT.into(),
            workstream_id: Id::from(2).to_string(),
        },
        worker_actions.clone(),
        vec![],
        None,
    )
    .await;
    issue_agent_grant(
        &db,
        "grant-independent",
        "person-independent",
        "independent-agent",
        "cli-independent",
        "bind-independent",
        AuthorizationScope::Workstream {
            project_id: PROJECT.into(),
            workstream_id: Id::from(3).to_string(),
        },
        worker_actions,
        vec![],
        None,
    )
    .await;
    issue_agent_grant(
        &db,
        "grant-reviewer",
        "person-reviewer",
        "reviewer-agent",
        "cli-reviewer",
        "bind-reviewer",
        AuthorizationScope::Project {
            project_id: PROJECT.into(),
        },
        reviewer_actions,
        vec![],
        None,
    )
    .await;

    ThreeStreamFixture {
        _guard: guard,
        admin,
        db,
        reads: WorkstreamReadStore::from_config(app_cfg),
        sources,
        bundle,
    }
}

impl ThreeStreamFixture {
    async fn prepare(&self, token: &str, work: &str) -> Value {
        let mut q = query("work.prepare");
        q.work_id = Some(work.into());
        self.reads.query(TENANT, PROJECT, token, q).await.unwrap()
    }

    async fn exec(
        &self,
        token: &str,
        work: &str,
        key: &str,
        op: &str,
        args: Value,
    ) -> Result<Value, PgError> {
        let p = self.prepare(token, work).await;
        Box::pin(
            self.reads
                .commands()
                .execute(TENANT, PROJECT, token, command(&p, key, op, args)),
        )
        .await
    }

    async fn exec_ok(&self, token: &str, work: &str, key: &str, op: &str, args: Value) -> Value {
        self.exec(token, work, key, op, args)
            .await
            .unwrap_or_else(|err| panic!("{op} ({key}) failed: {err:?}"))["receipt"]["data"]
            .clone()
    }

    async fn start_session(&self, token: &str, work: &str, key: &str) -> String {
        self.exec_ok(
            token,
            work,
            key,
            "session.start",
            json!({"conversation_id": key}),
        )
        .await["session_id"]
            .as_str()
            .unwrap()
            .to_string()
    }

    async fn inspect_session(&self, token: &str, session_id: &str) -> Value {
        let mut q = query("session.inspect");
        q.session_id = Some(session_id.into());
        let view = self.reads.query(TENANT, PROJECT, token, q).await.unwrap();
        assert_eq!(view["data"]["items"][0]["session_id"], session_id);
        view["data"].clone()
    }

    async fn session_version(&self, token: &str, session_id: &str) -> String {
        self.inspect_session(token, session_id).await["items"][0]["session_version"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    async fn reopen_request(
        &self,
        token: &str,
        session_id: &str,
        key: &str,
        receipt_id: &str,
    ) -> WorkstreamCommand {
        let prepared = self.prepare(token, "provider-a").await;
        command(
            &prepared,
            key,
            "delivery.reopen",
            json!({
                "session_id": session_id,
                "expected_session_version": self.session_version(token, session_id).await,
                "expected_work_version": prepared["data"]["runtime"]["work_version"],
                "expected_completion_id": receipt_id,
                "reason": "Correct the missing currency field in the published schema.",
            }),
        )
    }

    async fn reopen_snapshot(&self, original_receipt: &str) -> Value {
        self.admin
            .query_one(
                "SELECT jsonb_build_object(
                    'original', (SELECT to_jsonb(c) FROM awr_team.completion_receipts c
                        WHERE tenant_id=$1 AND project_id=$2 AND id=$3),
                    'work', (SELECT jsonb_object_agg(work_id, to_jsonb(w))
                        FROM awr_team.work_runtime w WHERE tenant_id=$1 AND project_id=$2),
                    'binding', (SELECT jsonb_build_object('valid', valid, 'hash', binding_hash)
                        FROM awr_team.dependency_bindings WHERE tenant_id=$1 AND project_id=$2
                        AND downstream_work_id='consumer-current' AND upstream_work_id='provider-a'),
                    'invalidations', (SELECT count(*) FROM awr_team.selective_invalidation_events
                        WHERE tenant_id=$1 AND project_id=$2 AND provider_work_id='provider-a'),
                    'operations', (SELECT count(*) FROM awr_team.operations
                        WHERE tenant_id=$1 AND project_id=$2),
                    'events', (SELECT count(*) FROM awr_team.events
                        WHERE tenant_id=$1 AND project_id=$2),
                    'revision', project_revision)
                 FROM awr_team.projects WHERE tenant_id=$1 AND id=$2",
                &[&TENANT, &PROJECT, &original_receipt],
            )
            .await
            .unwrap()
            .get(0)
    }

    /// Execute, independently review, and finalize a work item through the authenticated command plane.
    async fn complete_work(
        &self,
        worker_token: &str,
        work: &str,
        workspace: &str,
        scope_path: &str,
        artifact_text: &str,
        tag: &str,
    ) -> (Value, String) {
        let worker_session = self
            .start_session(worker_token, work, &format!("{tag}-worker-sess"))
            .await;
        let reviewer_session = self
            .start_session(REVIEWER_TOKEN, work, &format!("{tag}-reviewer-sess"))
            .await;
        let sup_session = self
            .start_session(SUPERVISOR_TOKEN, work, &format!("{tag}-sup-sess"))
            .await;

        let p = self.prepare(worker_token, work).await;
        let claim = if p["data"]["responsibility"]["relation"] == "pool" {
            self.exec_ok(
                worker_token,
                work,
                &format!("{tag}-claim"),
                "task.claim_available",
                json!({
                    "session_id": worker_session,
                    "expected_session_version": "1",
                    "expected_responsibility_version": p["data"]["responsibility"]["version"],
                    "expected_work_version": p["data"]["runtime"]["work_version"].as_str().unwrap_or("0"),
                    "ttl_seconds": 600,
                }),
            )
            .await
        } else {
            self.exec_ok(
                worker_token,
                work,
                &format!("{tag}-claim"),
                "claim.acquire",
                json!({
                    "session_id": worker_session,
                    "expected_session_version": "1",
                    "expected_work_version": p["data"]["runtime"]["work_version"].as_str().unwrap_or("0"),
                    "ttl_seconds": 600,
                }),
            )
            .await
        };

        let p = self.prepare(worker_token, work).await;
        let intent = self
            .exec_ok(
                worker_token,
                work,
                &format!("{tag}-prep"),
                "execution.prepare",
                json!({
                    "session_id": worker_session,
                    "expected_session_version": "1",
                    "claim_id": claim["claim_id"],
                    "expected_fence": claim["fence"],
                    "expected_lease_version": claim["lease_version"],
                    "expected_work_version": p["data"]["runtime"]["work_version"],
                    "input_digest": INPUT_DIGEST,
                    "declared_scope": [scope_path],
                }),
            )
            .await;

        let p = self.prepare(worker_token, work).await;
        let started = self
            .exec(
                worker_token,
                work,
                &format!("{tag}-start"),
                "execution.start",
                json!({
                    "session_id": worker_session,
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

        let output_digest = hex_sha256(artifact_text.as_bytes());
        self.exec_ok(
            worker_token,
            work,
            &format!("{tag}-report"),
            "execution.report",
            json!({
                "session_id": worker_session,
                "expected_session_version": "1",
                "execution_id": intent["execution_id"],
                "expected_execution_version": exec_version,
                "outcome": "succeeded",
                "output_digest": output_digest,
                "observed_paths": [format!("{scope_path}/output.json")],
                "note": format!("completed {work} ({tag})"),
                "workspace_settlement": {
                    "workspace_id": workspace,
                    "input_digest": INPUT_DIGEST,
                    "environment_digest": ENV_DIGEST,
                    "claim_id": claim["claim_id"],
                    "expected_fence": claim["fence"],
                    "expected_lease_version": claim["lease_version"],
                    "executor_stopped": true,
                    "no_external_effects": true,
                },
            }),
        )
        .await;

        let evidence = self
            .exec_ok(
                worker_token,
                work,
                &format!("{tag}-evidence"),
                "evidence.submit",
                json!({
                    "session_id": worker_session,
                    "expected_session_version": "1",
                    "execution_id": intent["execution_id"],
                    "input_digest": INPUT_DIGEST,
                    "dirty_tree": false,
                    "artifact_text": artifact_text,
                    "payload": {"passed": true, "output_digest": output_digest},
                }),
            )
            .await;

        let round = self
            .exec_ok(
                SUPERVISOR_TOKEN,
                work,
                &format!("{tag}-review-open"),
                "review.open",
                json!({
                    "session_id": sup_session,
                    "expected_session_version": "1",
                    "evidence_id": evidence["evidence_id"],
                }),
            )
            .await;

        self.exec_ok(
            REVIEWER_TOKEN,
            work,
            &format!("{tag}-review-decide"),
            "review.decide",
            json!({
                "session_id": reviewer_session,
                "expected_session_version": "1",
                "round_id": round["round_id"],
                "decision": "approve",
                "reason": format!("independent approval for {work} ({tag})"),
            }),
        )
        .await;

        let receipt = self
            .exec_ok(
                SUPERVISOR_TOKEN,
                work,
                &format!("{tag}-finalize"),
                "delivery.finalize",
                json!({
                    "session_id": sup_session,
                    "expected_session_version": "1",
                    "evidence_id": evidence["evidence_id"],
                    "context_complete": true,
                }),
            )
            .await;

        // Release claim cleanly so subsequent source updates or new runs are unobstructed.
        self.exec_ok(
            worker_token,
            work,
            &format!("{tag}-release"),
            "claim.release",
            json!({
                "session_id": worker_session,
                "expected_session_version": "1",
                "claim_id": claim["claim_id"],
                "expected_fence": claim["fence"],
                "expected_lease_version": claim["lease_version"],
            }),
        )
        .await;

        (receipt, output_digest)
    }

    async fn publish_export(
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
            "provider-a",
            key,
            "delivery.export.publish",
            json!({
                "session_id": sup_session,
                "expected_session_version": self.session_version(SUPERVISOR_TOKEN, sup_session).await,
                "consumer_work_id": consumer_work_id,
                "expected_consumer_contract_hash": consumer_prep["data"]["contract_hash"],
                "expected_consumer_ownership_version": consumer_prep["data"]["ownership_version"],
                "receipt_id": receipt_id,
                "expected_artifact_sha256": artifact_sha256,
            }),
        )
        .await
    }

    async fn adopt_export(
        &self,
        token: &str,
        consumer_work_id: &str,
        session_id: &str,
        export: &Value,
        key: &str,
    ) -> Result<Value, PgError> {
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
    }

    async fn work_runtime(&self, work_id: &str) -> (String, Option<String>, i64) {
        let row = self
            .admin
            .query_one(
                "SELECT state, selected_completion_id, work_version
                 FROM awr_team.work_runtime
                 WHERE tenant_id=$1 AND project_id=$2 AND scope_id='main' AND work_id=$3",
                &[&TENANT, &PROJECT, &work_id],
            )
            .await
            .unwrap();
        (row.get(0), row.get(1), row.get(2))
    }

    async fn dependency_edge(&self, token: &str, work_id: &str) -> Value {
        let mut q = query("dependencies.list");
        q.work_id = Some(work_id.into());
        self.reads.query(TENANT, PROJECT, token, q).await.unwrap()["data"]["items"][0].clone()
    }

    async fn record_delivery_wait(&self, token: &str, work: &str, recipient: &str) -> Value {
        let session = self
            .start_session(token, work, &format!("{work}-follow-up"))
            .await;
        let mut q = query("work.prepare");
        q.work_id = Some(work.into());
        q.session_id = Some(session.clone());
        let prepared = self.reads.query(TENANT, PROJECT, token, q).await.unwrap();
        let args = json!({
            "session_id":session,
            "expected_session_version":self.session_version(token, &session).await,
            "context_hash":prepared["data"]["context_hash"],
            "next_action":format!("Confirm receipt with {recipient}."),
            "open_loops":[],
            "progress":{
                "phase":"delivered","summary":format!("Sent the approved package to {recipient}."),
                "waits":[{
                    "waiting_on":{"kind":"group","name":recipient},
                    "what":"Delivery acknowledgement","since_unix_ms":1_748_736_000_000_i64,
                    "release_condition":"The recipient confirms delivery.",
                }],
            },
        });
        self.exec_ok(
            token,
            work,
            &format!("{work}-record-delivery"),
            "session.checkpoint",
            args,
        )
        .await
    }

    async fn snapshot_observation(&self, token: &str, work: &str) -> Value {
        let mut q = query("work.snapshot");
        q.work_id = Some(work.into());
        self.reads.query(TENANT, PROJECT, token, q).await.unwrap()["data"]["observation"].take()
    }

    async fn delivery(&self, work_id: &str) -> Value {
        let mut q = query("delivery.inspect");
        q.work_id = Some(work_id.into());
        let view = self
            .reads
            .query(TENANT, PROJECT, SUPERVISOR_TOKEN, q)
            .await
            .unwrap();
        view["data"]["delivery"].clone()
    }

    async fn assert_awaiting_new_execution(&self, work_id: &str) {
        let mut q = query("work.observe");
        q.work_id = Some(work_id.into());
        let observation = self
            .reads
            .query(TENANT, PROJECT, SUPERVISOR_TOKEN, q)
            .await
            .unwrap();
        assert!(observation["data"]["collaboration"].is_object());
        assert_eq!(observation["data"]["session_execution"], Value::Null);
        assert_eq!(observation["data"]["collaboration"]["review"], Value::Null);
        let delivery = self.delivery(work_id).await;
        assert_eq!(delivery["awr_acceptance"]["complete"], false);
        assert_eq!(
            delivery["awr_acceptance"]["selected_completion_id"],
            Value::Null
        );
        let facts = &delivery["five_facts"];
        assert_eq!(facts["implemented"]["status"], "missing");
        assert_eq!(facts["implemented"]["execution_id"], Value::Null);
        assert_eq!(facts["implemented"]["artifact_digest"], Value::Null);
        assert!(
            matches!(
                facts["approved"]["status"].as_str(),
                Some("missing" | "invalidated")
            ),
            "{work_id} still shows a current approval: {:?}",
            facts["approved"]
        );
        assert_eq!(facts["goal_closable"], false);
    }

    async fn latest_invalidation_event(&self, provider_work_id: &str) -> Value {
        let row = self
            .admin
            .query_one(
                "SELECT change_kind, reevaluate_json, leave_valid_json, unaffected_json, body_json
                 FROM awr_team.selective_invalidation_events
                 WHERE tenant_id=$1 AND project_id=$2 AND provider_work_id=$3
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

    /// Bring all 3 workstreams to a fully completed V1 baseline:
    /// provider-a -> V1 exports published & adopted by consumer-current (current_contract)
    /// and consumer-fixed (fixed_delivery), both completed, plus independent-c completed.
    async fn complete_v1_baseline(&self) -> (String, Value, Value, Value) {
        let (v1_receipt, v1_sha) = self
            .complete_work(
                PROVIDER_TOKEN,
                "provider-a",
                "ws-provider",
                "src/provider",
                "provider-schema-v1",
                "v1-provider",
            )
            .await;
        let pub_session = self
            .start_session(SUPERVISOR_TOKEN, "provider-a", "v1-pub-session")
            .await;
        let export_current = self
            .publish_export(
                &pub_session,
                "consumer-current",
                v1_receipt["receipt_id"].as_str().unwrap(),
                &v1_sha,
                "v1-export-current",
            )
            .await;
        let export_fixed = self
            .publish_export(
                &pub_session,
                "consumer-fixed",
                v1_receipt["receipt_id"].as_str().unwrap(),
                &v1_sha,
                "v1-export-fixed",
            )
            .await;

        let adopt_cur_sess = self
            .start_session(CONSUMER_TOKEN, "consumer-current", "adopt-cur-v1-sess")
            .await;
        let adopt_cur = self
            .adopt_export(
                CONSUMER_TOKEN,
                "consumer-current",
                &adopt_cur_sess,
                &export_current,
                "adopt-cur-v1",
            )
            .await
            .unwrap();
        assert_eq!(adopt_cur["execution_authorized"], false);

        let adopt_fix_sess = self
            .start_session(CONSUMER_TOKEN, "consumer-fixed", "adopt-fix-v1-sess")
            .await;
        let adopt_fix = self
            .adopt_export(
                CONSUMER_TOKEN,
                "consumer-fixed",
                &adopt_fix_sess,
                &export_fixed,
                "adopt-fix-v1",
            )
            .await
            .unwrap();
        assert_eq!(adopt_fix["execution_authorized"], false);

        self.complete_work(
            CONSUMER_TOKEN,
            "consumer-current",
            "ws-consumer-current",
            "src/consumer-current",
            "consumer-current-built-on-v1",
            "v1-consumer-current",
        )
        .await;
        self.complete_work(
            CONSUMER_TOKEN,
            "consumer-fixed",
            "ws-consumer-fixed",
            "src/consumer-fixed",
            "consumer-fixed-built-on-v1",
            "v1-consumer-fixed",
        )
        .await;
        self.complete_work(
            INDEPENDENT_TOKEN,
            "independent-c",
            "ws-independent",
            "src/independent",
            "independent-stream-artifact",
            "v1-independent",
        )
        .await;

        (pub_session, v1_receipt, export_current, export_fixed)
    }
}

/// 1. 3-workstream V1 -> V2 schema change (contract update via source.activate):
/// `current_contract` consumer invalidated with `upstream_contract_changed`,
/// `fixed_delivery` consumer stays valid, independent stream unaffected.
#[tokio::test]
async fn three_workstream_schema_change_invalidates_current_contract_preserves_fixed_and_ignores_independent()
 {
    let f = Box::pin(setup_three_streams()).await;
    let (_pub_session, _v1_receipt, _export_current, export_fixed) =
        Box::pin(f.complete_v1_baseline()).await;

    let fixed_before = f.work_runtime("consumer-fixed").await;
    let independent_before = f.work_runtime("independent-c").await;

    // Update provider-a contract V1 -> V2 and activate via source.activate.
    let mut v2_bundle = f.bundle.clone();
    v2_bundle
        .contracts
        .iter_mut()
        .find(|c| c.contract.work_id.as_str() == "provider-a")
        .unwrap()
        .contract
        .acceptance
        .push("verified provider-a schema v2".into());
    v2_bundle.validate(PROJECT).unwrap();
    let cand = f
        .sources
        .ingest(IngestRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            actor_id: "provider-agent".into(),
            parser_version: "workstreams/6".into(),
            files: vec![SourceFile {
                path: "workstreams.json".into(),
                bytes: serde_json::to_vec(&v2_bundle).unwrap(),
            }],
        })
        .await
        .unwrap();
    f.sources
        .approve(
            TENANT,
            PROJECT,
            &cand.proposal_id,
            "supervisor",
            &cand.manifest_digest,
        )
        .await
        .unwrap();
    f.sources
        .activate_workstreams(
            TENANT,
            PROJECT,
            "supervisor",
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

    // Current-contract consumer is reopened and diagnosed as upstream_contract_changed.
    let (cur_state, cur_selected, _) = f.work_runtime("consumer-current").await;
    assert_eq!(cur_state, "unclaimed");
    assert!(cur_selected.is_none());

    let cur_prep = f.prepare(CONSUMER_TOKEN, "consumer-current").await;
    assert_eq!(cur_prep["data"]["adopted_dependencies"][0]["valid"], false);
    assert_eq!(
        cur_prep["data"]["adopted_dependencies"][0]["needs_readoption"],
        true
    );
    assert_eq!(
        cur_prep["data"]["adopted_dependencies"][0]["invalidation_reason"],
        "upstream_contract_changed"
    );

    let cur_edge = f.dependency_edge(CONSUMER_TOKEN, "consumer-current").await;
    assert_eq!(cur_edge["adoption_valid"], false);
    assert_eq!(cur_edge["validity"], "unavailable");
    assert_eq!(cur_edge["invalidation_reason"], "upstream_contract_changed");
    assert_eq!(cur_edge["reason"], "upstream_contract_changed");

    // Fixed-delivery consumer stays completely valid, completed, and artifact-readable.
    assert_eq!(f.work_runtime("consumer-fixed").await, fixed_before);
    let fix_prep = f.prepare(CONSUMER_TOKEN, "consumer-fixed").await;
    assert_eq!(fix_prep["data"]["adopted_dependencies"][0]["valid"], true);
    assert_eq!(
        fix_prep["data"]["adopted_dependencies"][0]["invalidation_reason"],
        Value::Null
    );
    let fix_edge = f.dependency_edge(CONSUMER_TOKEN, "consumer-fixed").await;
    assert_eq!(fix_edge["validity"], "valid");
    assert_eq!(fix_edge["adoption_valid"], true);
    let mut read_fixed = query("artifact.content");
    read_fixed.work_id = Some("consumer-fixed".into());
    read_fixed.export_id = Some(export_fixed["export_id"].as_str().unwrap().into());
    let content = f
        .reads
        .query(TENANT, PROJECT, CONSUMER_TOKEN, read_fixed)
        .await
        .unwrap();
    assert_eq!(content["data"]["text"], "provider-schema-v1");
    assert_eq!(content["data"]["execution_authorized"], false);
    assert_eq!(content["data"]["upstream_source_access"], false);

    // Independent stream 3 is completely untouched.
    assert_eq!(f.work_runtime("independent-c").await, independent_before);

    // Audit row persisted in awr_team.selective_invalidation_events.
    let audit = f.latest_invalidation_event("provider-a").await;
    assert_eq!(audit["change_kind"], "new_version_or_progress");
    assert_eq!(audit["body"]["reason"], "upstream_contract_changed");
    assert_eq!(audit["reevaluate"], json!(["consumer-current"]));
    assert_eq!(audit["leave_valid"], json!(["consumer-fixed"]));
    assert_eq!(audit["unaffected"], json!(["independent-c"]));

    // Proactive revalidation notice surfaces ONLY consumer-current without starting any agent.
    let notices = f
        .reads
        .dependency_revalidation_notices(TENANT, PROJECT, CONSUMER_TOKEN)
        .await
        .unwrap();
    assert_eq!(notices["data"]["execution_authorized"], false);
    assert_eq!(notices["data"]["automatic_resume"], false);
    let items = notices["data"]["items"].as_array().unwrap();
    assert_eq!(
        items.len(),
        1,
        "only consumer-current should require revalidation: {items:?}"
    );
    assert_eq!(items[0]["work_id"], "consumer-current");
    assert_eq!(items[0]["event_kind"], "dependency_revalidation_required");
    assert_eq!(items[0]["invalidation_reason"], "upstream_contract_changed");
    assert_eq!(items[0]["provider_work_id"], "provider-a");

    // Standard work.inbox also classifies the reopened consumer for revalidation.
    let inbox = f
        .reads
        .query(TENANT, PROJECT, CONSUMER_TOKEN, query("work.inbox"))
        .await
        .unwrap();
    let inbox_cur = inbox["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["work_id"] == "consumer-current")
        .expect("reopened consumer-current must surface in work.inbox");
    assert_eq!(inbox_cur["event_kind"], "dependency_revalidation_required");
    assert!(
        !inbox["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["work_id"] == "consumer-fixed" || i["work_id"] == "independent-c")
    );
}

/// 2. Supervisor correction and same-contract V2 completion:
/// `current_contract` consumer reopened & flagged `upstream_selection_changed` +
/// `selective_invalidation_events` persisted; `fixed_delivery` preserved; independent unaffected.
#[tokio::test]
async fn same_contract_upstream_selection_change_reopens_current_preserves_fixed_and_records_audit()
{
    let f = Box::pin(setup_three_streams()).await;
    // This fixture's legacy admin has no declared business duties. Give
    // the supervisor the same explicit duties as the project delivery lead.
    f.admin
        .execute(
            "UPDATE awr_team.project_memberships SET business_roles=$3
             WHERE tenant_id=$1 AND project_id=$2 AND actor_id='supervisor'",
            &[
                &TENANT,
                &PROJECT,
                &json!(["supervisor", "deliverer", "developer"]),
            ],
        )
        .await
        .unwrap();
    let (pub_session, v1_receipt, export_current, export_fixed) =
        Box::pin(f.complete_v1_baseline()).await;

    let current_report = f
        .record_delivery_wait(CONSUMER_TOKEN, "consumer-current", "Analytics")
        .await;
    let fixed_report = f
        .record_delivery_wait(CONSUMER_TOKEN, "consumer-fixed", "Accounting")
        .await;
    let independent_report = f
        .record_delivery_wait(INDEPENDENT_TOKEN, "independent-c", "Operations")
        .await;
    let delivered = f
        .snapshot_observation(CONSUMER_TOKEN, "consumer-current")
        .await;
    assert_eq!(
        delivered["progress"]["checkpoint_id"],
        current_report["checkpoint_id"]
    );
    assert_eq!(delivered["structured_waits"]["status"], "provided");

    // Model a persisted binding to the consumer's selected V1 disclosure.
    f.admin
        .execute(
            "INSERT INTO awr_team.dependency_bindings
                (tenant_id, project_id, downstream_work_id, upstream_work_id, binding_hash, valid)
             SELECT tenant_id, project_id, consumer_work_id, provider_work_id, disclosure_sha256, true
             FROM awr_team.workstream_artifact_adoptions
             WHERE tenant_id=$1 AND project_id=$2 AND consumer_work_id='consumer-current'
               AND provider_work_id='provider-a' AND selected",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap();

    let v1_id = v1_receipt["receipt_id"].as_str().unwrap();
    let provider_before = f.work_runtime("provider-a").await;
    assert_eq!(provider_before.1.as_deref(), Some(v1_id));
    let current_before = f.work_runtime("consumer-current").await;
    let fixed_before = f.work_runtime("consumer-fixed").await;
    let independent_before = f.work_runtime("independent-c").await;

    // An executor with a valid session and current versions cannot withdraw a delivery.
    let worker_session = f
        .start_session(PROVIDER_TOKEN, "provider-a", "worker-correction")
        .await;
    let worker_request = f
        .reopen_request(PROVIDER_TOKEN, &worker_session, "worker-reopen", v1_id)
        .await;
    let commands = f.reads.commands();
    let baseline = f.reopen_snapshot(v1_id).await;
    assert_eq!(baseline["original"]["id"], v1_id);
    assert_eq!(baseline["binding"]["valid"], true);
    assert_eq!(
        baseline["binding"]["hash"],
        export_current["disclosure_sha256"]
    );
    assert!(matches!(
        Box::pin(commands.execute(TENANT, PROJECT, PROVIDER_TOKEN, worker_request)).await,
        Err(PgError::Forbidden)
    ));
    assert_eq!(f.reopen_snapshot(v1_id).await, baseline);

    // Independent requests based on the same selected completion can withdraw it only once.
    let first = f
        .reopen_request(SUPERVISOR_TOKEN, &pub_session, "correct-schema", v1_id)
        .await;
    let mut second = first.clone();
    second.request_id = "correct-schema-again".into();
    let results = tokio::join!(
        Box::pin(commands.execute(TENANT, PROJECT, SUPERVISOR_TOKEN, first.clone())),
        Box::pin(commands.execute(TENANT, PROJECT, SUPERVISOR_TOKEN, second.clone())),
    );
    let (accepted, response) = match results {
        (Ok(result), Err(PgError::PreconditionsChanged)) => (first, result),
        (Err(PgError::PreconditionsChanged), Ok(result)) => (second, result),
        other => panic!("expected exactly one correction, got {other:?}"),
    };
    assert_eq!(response["replayed"], false);
    assert_eq!(response["execution_authorized"], false);
    let reopened = &response["receipt"]["data"];
    assert_eq!(reopened["work_id"], "provider-a");
    assert_eq!(reopened["previous_completion_id"], v1_id);
    assert_eq!(reopened["state"], "unclaimed");
    assert_eq!(
        reopened["work_version"],
        (provider_before.2 + 1).to_string()
    );
    assert_eq!(reopened["reason"], accepted.args["reason"]);
    let affected = reopened["reopened_consumers"].as_array().unwrap();
    assert_eq!(affected.len(), 1);
    assert_eq!(affected[0]["work_id"], "consumer-current");
    assert_eq!(
        affected[0]["previous_completion_id"],
        current_before.1.unwrap()
    );

    // The worker has no checkpoint. Its work and the affected consumer share
    // the provider's reopen revision even across different workstreams.
    let boundary = response["receipt"]["committed_project_revision"]
        .as_str()
        .unwrap();
    let worker = f.inspect_session(PROVIDER_TOKEN, &worker_session).await;
    assert_eq!(worker["latest_reopen_revision"], boundary);
    assert_eq!(worker["items"][0]["checkpoint_id"], Value::Null);
    assert_eq!(worker["items"][0]["checkpoint_predates_reopen"], false);
    let consumer = f
        .inspect_session(
            CONSUMER_TOKEN,
            current_report["session_id"].as_str().unwrap(),
        )
        .await;
    assert_eq!(consumer["latest_reopen_revision"], boundary);
    assert_eq!(consumer["items"][0]["checkpoint_predates_reopen"], true);

    // Both selections must already be cleared before a replacement exists.
    assert_eq!(
        f.work_runtime("provider-a").await,
        ("unclaimed".into(), None, provider_before.2 + 1)
    );
    assert_eq!(
        f.work_runtime("consumer-current").await,
        ("unclaimed".into(), None, current_before.2 + 1)
    );
    assert_eq!(f.work_runtime("consumer-fixed").await, fixed_before);
    assert_eq!(f.work_runtime("independent-c").await, independent_before);
    assert_eq!(
        f.dependency_edge(CONSUMER_TOKEN, "consumer-current").await["adoption_valid"],
        false
    );
    assert_eq!(
        f.dependency_edge(CONSUMER_TOKEN, "consumer-fixed").await["adoption_valid"],
        true
    );
    let withdrawn = f.reopen_snapshot(v1_id).await;
    assert_eq!(withdrawn["original"], baseline["original"]);
    assert_eq!(withdrawn["binding"]["valid"], false);
    assert_eq!(withdrawn["binding"]["hash"], baseline["binding"]["hash"]);
    f.assert_awaiting_new_execution("provider-a").await;
    f.assert_awaiting_new_execution("consumer-current").await;

    // Only the consumer following the withdrawn version loses its current report.
    let reopened_view = f
        .snapshot_observation(CONSUMER_TOKEN, "consumer-current")
        .await;
    assert_eq!(reopened_view["progress"], Value::Null);
    assert_eq!(reopened_view["checkpoint"], Value::Null);
    assert_eq!(reopened_view["structured_waits"]["status"], "not_provided");
    // The dependency itself still blocks adoption. Its wait must not inherit
    // the previous delivery's acknowledgement request or its timer.
    assert_eq!(reopened_view["dependencies_ready_advisory"], false);
    let health = &reopened_view["execution_health"];
    assert_eq!(health["state"], "waiting");
    assert_eq!(health["reason"], "dependency");
    assert_eq!(health["wait_since_unix_ms"], Value::Null);
    assert_eq!(health["last_progress_at_unix_ms"], Value::Null);
    for (token, work, report) in [
        (CONSUMER_TOKEN, "consumer-fixed", &fixed_report),
        (INDEPENDENT_TOKEN, "independent-c", &independent_report),
    ] {
        let inspection = f
            .inspect_session(token, report["session_id"].as_str().unwrap())
            .await;
        assert_eq!(inspection.get("latest_reopen_revision"), Some(&Value::Null));
        assert_eq!(inspection["items"][0]["checkpoint_predates_reopen"], false);
        let unchanged = f.snapshot_observation(token, work).await;
        assert_eq!(
            unchanged["progress"]["checkpoint_id"],
            report["checkpoint_id"]
        );
        assert_eq!(unchanged["progress"]["phase"], "delivered");
        assert_eq!(
            unchanged["structured_waits"]["checkpoint_id"],
            report["checkpoint_id"]
        );
        assert_eq!(unchanged["structured_waits"]["status"], "provided");
    }
    let graph = f
        .reads
        .query(TENANT, PROJECT, CONSUMER_TOKEN, query("work.graph"))
        .await
        .unwrap();
    let waits = |work: &str| {
        let node = graph["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|node| node["work_id"] == work)
            .unwrap();
        &node["structured_waits"]
    };
    assert_eq!(waits("consumer-current")["status"], "not_provided");
    assert_eq!(waits("consumer-current")["items"], Value::Null);
    assert_eq!(
        waits("consumer-fixed")["checkpoint_id"],
        fixed_report["checkpoint_id"]
    );
    assert_eq!(
        withdrawn["invalidations"],
        baseline["invalidations"].as_i64().unwrap() + 1
    );

    // A new review request cannot recycle the withdrawn execution's evidence.
    let mut args = json!({
        "session_id": pub_session,
        "expected_session_version": f.session_version(SUPERVISOR_TOKEN, &pub_session).await,
        "evidence_id": v1_receipt["evidence_id"],
    });
    assert!(matches!(
        f.exec(
            SUPERVISOR_TOKEN,
            "provider-a",
            "review-old-schema",
            "review.open",
            args.clone()
        )
        .await,
        Err(PgError::EvidenceInvalid)
    ));
    args["context_complete"] = json!(true);
    assert!(matches!(
        f.exec(
            SUPERVISOR_TOKEN,
            "provider-a",
            "restore-old-schema",
            "delivery.finalize",
            args
        )
        .await,
        Err(PgError::EvidenceInvalid)
    ));
    assert_eq!(f.reopen_snapshot(v1_id).await, withdrawn);

    let (v2_receipt, v2_sha) = Box::pin(f.complete_work(
        PROVIDER_TOKEN,
        "provider-a",
        "ws-provider",
        "src/provider",
        "provider-schema-v2-same-contract",
        "v2-provider-same-contract",
    ))
    .await;
    let v2_id = v2_receipt["receipt_id"].as_str().unwrap();
    assert_eq!(
        v2_receipt["contract_hash"], v1_receipt["contract_hash"],
        "V2 completion must be on the exact same contract hash"
    );
    assert_ne!(v2_id, v1_id);
    assert_ne!(v2_receipt["execution_id"], v1_receipt["execution_id"]);
    assert_ne!(v2_receipt["evidence_id"], v1_receipt["evidence_id"]);
    assert_eq!(
        v2_receipt["approval_basis"],
        "simulated_member_independent_review"
    );
    assert_eq!(f.work_runtime("provider-a").await.1.as_deref(), Some(v2_id));

    // Test each precondition separately against the new delivery.
    let corrected = f.reopen_snapshot(v1_id).await;
    assert_eq!(corrected["original"], baseline["original"]);
    assert_eq!(corrected["binding"], withdrawn["binding"]);
    let stale = f
        .reopen_request(SUPERVISOR_TOKEN, &pub_session, "withdraw-old-schema", v1_id)
        .await;
    let mut stale_version = stale.clone();
    stale_version.request_id = "withdraw-at-old-version".into();
    stale_version.args["expected_completion_id"] = json!(v2_id);
    stale_version.args["expected_work_version"] = accepted.args["expected_work_version"].clone();
    assert!(matches!(
        Box::pin(commands.execute(TENANT, PROJECT, SUPERVISOR_TOKEN, stale)).await,
        Err(PgError::PreconditionsChanged)
    ));
    assert!(matches!(
        Box::pin(commands.execute(TENANT, PROJECT, SUPERVISOR_TOKEN, stale_version)).await,
        Err(PgError::PreconditionsChanged)
    ));
    // An exact retry returns the historical receipt without repeating propagation.
    let replay = Box::pin(commands.execute(TENANT, PROJECT, SUPERVISOR_TOKEN, accepted))
        .await
        .unwrap();
    assert_eq!(replay["replayed"], true);
    assert_eq!(replay["execution_authorized"], false);
    assert_eq!(replay["receipt"], response["receipt"]);
    assert_eq!(f.reopen_snapshot(v1_id).await, corrected);

    // Current-contract consumer reopened and blocked until re-adoption.
    let (cur_state, cur_selected, _) = f.work_runtime("consumer-current").await;
    assert_eq!(cur_state, "unclaimed");
    assert!(cur_selected.is_none());

    let cur_edge = f.dependency_edge(CONSUMER_TOKEN, "consumer-current").await;
    assert_eq!(cur_edge["adoption_valid"], false);
    assert_eq!(cur_edge["validity"], "unavailable");
    assert_eq!(
        cur_edge["invalidation_reason"],
        "upstream_selection_changed"
    );
    assert_eq!(cur_edge["reason"], "upstream_selection_changed");

    let cur_prep = f.prepare(CONSUMER_TOKEN, "consumer-current").await;
    assert_eq!(cur_prep["data"]["adopted_dependencies"][0]["valid"], false);
    assert_eq!(
        cur_prep["data"]["adopted_dependencies"][0]["needs_readoption"],
        true
    );
    assert_eq!(
        cur_prep["data"]["adopted_dependencies"][0]["invalidation_reason"],
        "upstream_selection_changed"
    );

    // Fixed-delivery consumer stays valid and completed.
    assert_eq!(f.work_runtime("consumer-fixed").await, fixed_before);
    let fix_edge = f.dependency_edge(CONSUMER_TOKEN, "consumer-fixed").await;
    assert_eq!(fix_edge["validity"], "valid");
    assert_eq!(fix_edge["adoption_valid"], true);
    let mut read_fixed = query("artifact.content");
    read_fixed.work_id = Some("consumer-fixed".into());
    read_fixed.export_id = Some(export_fixed["export_id"].as_str().unwrap().into());
    assert_eq!(
        f.reads
            .query(TENANT, PROJECT, CONSUMER_TOKEN, read_fixed)
            .await
            .unwrap()["data"]["text"],
        "provider-schema-v1"
    );

    // Independent stream untouched.
    assert_eq!(f.work_runtime("independent-c").await, independent_before);

    // Audit row persisted in awr_team.selective_invalidation_events.
    let audit = f.latest_invalidation_event("provider-a").await;
    assert_eq!(audit["change_kind"], "current_selection_changed");
    assert_eq!(audit["body"]["reason"], "upstream_selection_changed");
    assert_eq!(audit["body"]["new_completion_id"], v2_id);
    assert_eq!(audit["body"]["reopened"], json!([]));
    assert_eq!(audit["reevaluate"], json!(["consumer-current"]));
    assert_eq!(audit["leave_valid"], json!(["consumer-fixed"]));
    assert_eq!(audit["unaffected"], json!(["independent-c"]));

    // Proactive revalidation notice reports upstream_selection_changed for consumer-current only.
    let notices = f
        .reads
        .dependency_revalidation_notices(TENANT, PROJECT, CONSUMER_TOKEN)
        .await
        .unwrap();
    let items = notices["data"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["work_id"], "consumer-current");
    assert_eq!(items[0]["event_kind"], "dependency_revalidation_required");
    assert_eq!(
        items[0]["invalidation_reason"],
        "upstream_selection_changed"
    );

    // Re-adopting a newly published V2 export restores consumer-current cleanly.
    let v2_export = f
        .publish_export(
            &pub_session,
            "consumer-current",
            v2_id,
            &v2_sha,
            "v2-export-cur",
        )
        .await;
    let readopt_sess = f
        .start_session(CONSUMER_TOKEN, "consumer-current", "readopt-v2-sess")
        .await;
    assert_eq!(
        f.reopen_snapshot(v1_id).await["binding"],
        withdrawn["binding"]
    );
    let adopted = f
        .adopt_export(
            CONSUMER_TOKEN,
            "consumer-current",
            &readopt_sess,
            &v2_export,
            "readopt-v2",
        )
        .await
        .unwrap();
    assert_eq!(adopted["receipt"]["data"]["adopted"], true);
    assert_eq!(adopted["receipt"]["data"]["execution_authorized"], false);
    let rebound = f.reopen_snapshot(v1_id).await;
    assert_eq!(rebound["binding"]["valid"], true);
    assert_eq!(rebound["binding"]["hash"], v2_export["disclosure_sha256"]);
    assert_ne!(rebound["binding"]["hash"], baseline["binding"]["hash"]);
    let readopted_edge = f.dependency_edge(CONSUMER_TOKEN, "consumer-current").await;
    assert_eq!(readopted_edge["adoption_valid"], true);
    assert_eq!(readopted_edge["adopted_version"]["receipt_id"], v2_id);
    assert_eq!(readopted_edge["invalidation_reason"], Value::Null);
    // The prior V1 execution consumed V1, so dependencies.list truthfully reports
    // execution_inputs_changed until consumer-current runs a fresh execution on V2.
    assert_eq!(readopted_edge["validity"], "upstream_changed");
    assert_eq!(readopted_edge["reason"], "execution_inputs_changed");
    f.assert_awaiting_new_execution("consumer-current").await;
    let readopted_prep = f.prepare(CONSUMER_TOKEN, "consumer-current").await;
    assert_eq!(
        readopted_prep["data"]["adopted_dependencies"][0]["valid"],
        true
    );
    assert_eq!(
        readopted_prep["data"]["adopted_dependencies"][0]["needs_readoption"],
        false
    );
    assert_eq!(
        readopted_prep["data"]["adopted_dependencies"][0]["invalidation_reason"],
        Value::Null
    );
    assert!(
        f.reads
            .dependency_revalidation_notices(TENANT, PROJECT, CONSUMER_TOKEN)
            .await
            .unwrap()["data"]["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // Only a fresh execution and independent review can finish the corrected consumer.
    let (rebuilt, _) = Box::pin(f.complete_work(
        CONSUMER_TOKEN,
        "consumer-current",
        "ws-consumer-current",
        "src/consumer-current",
        "consumer-current-built-on-v2",
        "v2-consumer-current",
    ))
    .await;
    let rebuilt_id = rebuilt["receipt_id"].as_str().unwrap();
    let original_id = affected[0]["previous_completion_id"].as_str().unwrap();
    assert_ne!(rebuilt_id, original_id);
    assert_eq!(
        rebuilt["approval_basis"],
        "simulated_member_independent_review"
    );
    for (work, receipt) in [("provider-a", &v2_receipt), ("consumer-current", &rebuilt)] {
        let delivery = f.delivery(work).await;
        assert_eq!(delivery["awr_acceptance"]["complete"], true);
        assert_eq!(
            delivery["awr_acceptance"]["selected_completion_id"],
            receipt["receipt_id"]
        );
        let facts = &delivery["five_facts"];
        assert_eq!(
            facts["implemented"]["execution_id"],
            receipt["execution_id"]
        );
        assert_eq!(facts["approved"]["status"], "simulated_only");
    }
    let current_edge = f.dependency_edge(CONSUMER_TOKEN, "consumer-current").await;
    assert_eq!(current_edge["validity"], "valid");
    assert_eq!(current_edge["consumed_version"]["receipt_id"], v2_id);
    assert_eq!(f.work_runtime("consumer-fixed").await, fixed_before);
    assert_eq!(f.work_runtime("independent-c").await, independent_before);
    let pinned_edge = f.dependency_edge(CONSUMER_TOKEN, "consumer-fixed").await;
    assert_eq!(pinned_edge["validity"], "valid");
    assert_eq!(pinned_edge["consumed_version"]["receipt_id"], v1_id);

    // Check the recorded inputs of each receipt, including the original consumer history.
    for (completion, expected) in [
        (rebuilt_id, v2_id),
        (original_id, v1_id),
        (fixed_before.1.as_deref().unwrap(), v1_id),
    ] {
        let actual: String = f
            .admin
            .query_one(
                "SELECT predecessor_completion_id FROM awr_team.completion_dependencies
             WHERE tenant_id=$1 AND project_id=$2 AND completion_id=$3
               AND predecessor_work_id='provider-a'",
                &[&TENANT, &PROJECT, &completion],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(actual, expected, "wrong input recorded for {completion}");
    }
}

/// 3. Export revocation (`delivery.export.revoke`) and artifact unavailability:
/// BOTH `current_contract` AND `fixed_delivery` consumers bound to that export are
/// blocked/reopened with `export_revoked` (and `artifact_unavailable` on corruption)
/// + `selective_invalidation_events` persisted; independent stream unaffected.
#[tokio::test]
async fn export_revocation_and_artifact_corruption_block_both_current_and_fixed_consumers() {
    let f = Box::pin(setup_three_streams()).await;
    let (pub_session, _v1_receipt, export_current, export_fixed) =
        Box::pin(f.complete_v1_baseline()).await;

    let independent_before = f.work_runtime("independent-c").await;

    // Revoke the fixed_delivery export first and verify immediate propagation.
    let revoked_fixed = f
        .exec_ok(
            SUPERVISOR_TOKEN,
            "provider-a",
            "revoke-fixed-export",
            "delivery.export.revoke",
            json!({
                "session_id": pub_session,
                "expected_session_version": "1",
                "export_id": export_fixed["export_id"],
                "expected_export_version": export_fixed["export_version"],
            }),
        )
        .await;
    assert_eq!(revoked_fixed["status"], "revoked");
    assert_eq!(revoked_fixed["invalidation_reason"], "export_revoked");
    assert_eq!(
        revoked_fixed["reopened_consumers"][0]["work_id"],
        "consumer-fixed"
    );

    let (fix_state, fix_selected, _) = f.work_runtime("consumer-fixed").await;
    assert_eq!(fix_state, "unclaimed");
    assert!(fix_selected.is_none());
    // consumer-current's distinct export is still active until revoked.
    assert_eq!(f.work_runtime("consumer-current").await.0, "completed");

    let audit_fixed = f.latest_invalidation_event("provider-a").await;
    assert_eq!(audit_fixed["change_kind"], "delivery_revoked");
    assert_eq!(audit_fixed["body"]["reason"], "export_revoked");
    assert_eq!(audit_fixed["reevaluate"], json!(["consumer-fixed"]));
    assert_eq!(audit_fixed["leave_valid"], json!(["consumer-current"]));
    assert_eq!(audit_fixed["unaffected"], json!(["independent-c"]));

    // Now revoke consumer-current's export as well.
    let revoked_current = f
        .exec_ok(
            SUPERVISOR_TOKEN,
            "provider-a",
            "revoke-current-export",
            "delivery.export.revoke",
            json!({
                "session_id": pub_session,
                "expected_session_version": "1",
                "export_id": export_current["export_id"],
                "expected_export_version": export_current["export_version"],
            }),
        )
        .await;
    assert_eq!(revoked_current["status"], "revoked");
    assert_eq!(
        revoked_current["reopened_consumers"][0]["work_id"],
        "consumer-current"
    );

    let (cur_state, cur_selected, _) = f.work_runtime("consumer-current").await;
    assert_eq!(cur_state, "unclaimed");
    assert!(cur_selected.is_none());

    // Both consumers report validity="unavailable" + exact invalidation_reason="export_revoked".
    for work in ["consumer-current", "consumer-fixed"] {
        let edge = f.dependency_edge(CONSUMER_TOKEN, work).await;
        assert_eq!(edge["validity"], "unavailable", "{work}");
        assert_eq!(edge["adoption_valid"], false, "{work}");
        assert_eq!(edge["invalidation_reason"], "export_revoked", "{work}");
        assert_eq!(edge["reason"], "adoption_unavailable", "{work}");

        let prep = f.prepare(CONSUMER_TOKEN, work).await;
        assert_eq!(
            prep["data"]["adopted_dependencies"][0]["valid"], false,
            "{work}"
        );
        assert_eq!(
            prep["data"]["adopted_dependencies"][0]["invalidation_reason"], "export_revoked",
            "{work}"
        );
    }

    // Proactive revalidation notices surface BOTH consumers with export_revoked.
    let notices = f
        .reads
        .dependency_revalidation_notices(TENANT, PROJECT, CONSUMER_TOKEN)
        .await
        .unwrap();
    let items = notices["data"]["items"].as_array().unwrap();
    let mut noticed_works: Vec<&str> = items
        .iter()
        .map(|i| {
            assert_eq!(i["event_kind"], "dependency_revalidation_required");
            assert_eq!(i["invalidation_reason"], "export_revoked");
            assert_eq!(i["execution_authorized"], false);
            i["work_id"].as_str().unwrap()
        })
        .collect();
    noticed_works.sort();
    assert_eq!(noticed_works, vec!["consumer-current", "consumer-fixed"]);

    // Independent stream remains completely untouched.
    assert_eq!(f.work_runtime("independent-c").await, independent_before);
}

/// 3B. Artifact unavailability (corrupt/missing bytes) diagnoses `artifact_unavailable`
/// on both `current_contract` and `fixed_delivery` policies.
#[tokio::test]
async fn artifact_corruption_diagnoses_artifact_unavailable_on_current_and_fixed() {
    let f2 = Box::pin(setup_three_streams()).await;
    let (v1_receipt, v1_sha) = f2
        .complete_work(
            PROVIDER_TOKEN,
            "provider-a",
            "ws-provider",
            "src/provider",
            "artifact-integrity-v1",
            "art-provider",
        )
        .await;
    let pub2 = f2
        .start_session(SUPERVISOR_TOKEN, "provider-a", "art-pub-sess")
        .await;
    let exp_cur = f2
        .publish_export(
            &pub2,
            "consumer-current",
            v1_receipt["receipt_id"].as_str().unwrap(),
            &v1_sha,
            "art-exp-cur",
        )
        .await;
    let exp_fix = f2
        .publish_export(
            &pub2,
            "consumer-fixed",
            v1_receipt["receipt_id"].as_str().unwrap(),
            &v1_sha,
            "art-exp-fix",
        )
        .await;
    let s1 = f2
        .start_session(CONSUMER_TOKEN, "consumer-current", "art-adopt-cur-sess")
        .await;
    let s2 = f2
        .start_session(CONSUMER_TOKEN, "consumer-fixed", "art-adopt-fix-sess")
        .await;
    f2.adopt_export(
        CONSUMER_TOKEN,
        "consumer-current",
        &s1,
        &exp_cur,
        "art-adopt-cur",
    )
    .await
    .unwrap();
    f2.adopt_export(
        CONSUMER_TOKEN,
        "consumer-fixed",
        &s2,
        &exp_fix,
        "art-adopt-fix",
    )
    .await
    .unwrap();

    // Corrupt artifact bytes so digest verification fails.
    f2.admin
        .execute(
            "UPDATE awr_team.artifacts SET content=$1 WHERE tenant_id=$2 AND project_id=$3",
            &[&b"tampered-bytes".to_vec(), &TENANT, &PROJECT],
        )
        .await
        .unwrap();

    for work in ["consumer-current", "consumer-fixed"] {
        let edge = f2.dependency_edge(CONSUMER_TOKEN, work).await;
        assert_eq!(edge["validity"], "unavailable", "{work}");
        assert_eq!(edge["adoption_valid"], false, "{work}");
        assert_eq!(
            edge["invalidation_reason"], "artifact_unavailable",
            "{work}"
        );
        assert_eq!(edge["reason"], "artifact_unavailable", "{work}");
    }
}

/// 4. Separate Discover / ReadContent / Adopt / RunExecution boundary negative tests:
/// withholding EACH of the 4 boundaries independently denies ONLY that operation
/// while preserving earlier stages, plus child delegation narrowing cannot escalate.
#[tokio::test]
async fn discover_read_adopt_run_boundaries_are_enforced_independently() {
    let f = Box::pin(setup_three_streams()).await;
    let (v1_receipt, v1_sha) = f
        .complete_work(
            PROVIDER_TOKEN,
            "provider-a",
            "ws-provider",
            "src/provider",
            "boundary-verified-artifact",
            "bnd-provider",
        )
        .await;
    let pub_session = f
        .start_session(SUPERVISOR_TOKEN, "provider-a", "bnd-pub-sess")
        .await;
    let export = f
        .publish_export(
            &pub_session,
            "consumer-current",
            v1_receipt["receipt_id"].as_str().unwrap(),
            &v1_sha,
            "bnd-export",
        )
        .await;
    let export_id = export["export_id"].as_str().unwrap().to_string();

    let consumer_session = f
        .start_session(CONSUMER_TOKEN, "consumer-current", "bnd-consumer-sess")
        .await;

    let deny_cap = |boundary: &str| VerifiableCapability::HostDeclared {
        host_id: "awr-boundary-policy".into(),
        capability_id: format!("cross_workstream:deny:{boundary}"),
        proof_digest: "0123456789abcdef0123456789abcdef".into(),
    };

    async fn replace_consumer_grant(
        admin: &Client,
        db: &str,
        grant_id: &str,
        caps: Vec<VerifiableCapability>,
        parent: Option<String>,
    ) {
        let actions = BTreeSet::from([
            AuthorizedAction::Inspect,
            AuthorizedAction::ClaimCoordination,
            AuthorizedAction::StartWork,
        ]);
        let scope = AuthorizationScope::Workstream {
            project_id: PROJECT.into(),
            workstream_id: Id::from(2).to_string(),
        };
        if parent.is_none() {
            admin
                .execute(
                    "UPDATE awr_team.agent_authorizations SET status='revoked'
                     WHERE tenant_id=$1 AND project_id=$2 AND subject_id='consumer-agent' AND status='active'",
                    &[&TENANT, &PROJECT],
                )
                .await
                .unwrap();
        }
        issue_agent_grant(
            db,
            grant_id,
            "person-consumer",
            "consumer-agent",
            "cli-consumer",
            "bind-consumer",
            scope,
            actions,
            caps,
            parent,
        )
        .await;
    }

    let discover_q = || {
        let mut q = query("delivery.exports");
        q.work_id = Some("consumer-current".into());
        q
    };
    let read_content_q = || {
        let mut q = query("artifact.content");
        q.work_id = Some("consumer-current".into());
        q.export_id = Some(export_id.clone());
        q
    };
    let read_segment_q = || {
        let mut q = query("artifact.segment");
        q.work_id = Some("consumer-current".into());
        q.export_id = Some(export_id.clone());
        q.expected_sha256 = Some(v1_sha.clone());
        q.max_context_bytes = Some(8);
        q
    };

    // Case A: Withhold Discover -> delivery.exports denied with Forbidden.
    replace_consumer_grant(
        &f.admin,
        &f.db,
        "grant-no-discover",
        vec![deny_cap("discover")],
        None,
    )
    .await;
    assert!(matches!(
        f.reads
            .query(TENANT, PROJECT, CONSUMER_TOKEN, discover_q())
            .await,
        Err(PgError::Forbidden)
    ));

    // Case B: Withhold ReadContent -> Discover succeeds; artifact.content & artifact.segment denied.
    replace_consumer_grant(
        &f.admin,
        &f.db,
        "grant-no-read",
        vec![deny_cap("read_content")],
        None,
    )
    .await;
    let discovered = f
        .reads
        .query(TENANT, PROJECT, CONSUMER_TOKEN, discover_q())
        .await
        .unwrap();
    assert_eq!(discovered["data"]["items"][0]["available"], true);
    assert_eq!(discovered["data"]["upstream_source_access"], false);
    assert!(matches!(
        f.reads
            .query(TENANT, PROJECT, CONSUMER_TOKEN, read_content_q())
            .await,
        Err(PgError::Forbidden)
    ));
    assert!(matches!(
        f.reads
            .query(TENANT, PROJECT, CONSUMER_TOKEN, read_segment_q())
            .await,
        Err(PgError::Forbidden)
    ));

    // Case C: Child delegation narrowing denies ReadContent even when parent grant is unrestricted.
    replace_consumer_grant(&f.admin, &f.db, "grant-parent-unrestricted", vec![], None).await;
    replace_consumer_grant(
        &f.admin,
        &f.db,
        "grant-child-no-read",
        vec![deny_cap("read_content")],
        Some("grant-parent-unrestricted".into()),
    )
    .await;
    assert!(
        f.reads
            .query(TENANT, PROJECT, CONSUMER_TOKEN, discover_q())
            .await
            .is_ok()
    );
    assert!(matches!(
        f.reads
            .query(TENANT, PROJECT, CONSUMER_TOKEN, read_content_q())
            .await,
        Err(PgError::Forbidden)
    ));

    // Case D: Withhold Adopt -> Discover & ReadContent succeed, delivery.adopt denied.
    replace_consumer_grant(
        &f.admin,
        &f.db,
        "grant-no-adopt",
        vec![deny_cap("adopt")],
        None,
    )
    .await;
    assert!(
        f.reads
            .query(TENANT, PROJECT, CONSUMER_TOKEN, discover_q())
            .await
            .is_ok()
    );
    let content = f
        .reads
        .query(TENANT, PROJECT, CONSUMER_TOKEN, read_content_q())
        .await
        .unwrap();
    assert_eq!(content["data"]["text"], "boundary-verified-artifact");
    assert_eq!(content["data"]["execution_authorized"], false);
    assert_eq!(content["data"]["upstream_source_access"], false);
    assert!(matches!(
        f.adopt_export(
            CONSUMER_TOKEN,
            "consumer-current",
            &consumer_session,
            &export,
            "bnd-adopt-denied",
        )
        .await,
        Err(PgError::Forbidden)
    ));

    // Case E: Withhold RunExecution -> Discover, ReadContent, Adopt, and Claim succeed,
    // while execution.prepare is denied with Forbidden!
    replace_consumer_grant(
        &f.admin,
        &f.db,
        "grant-no-run",
        vec![deny_cap("run_execution")],
        None,
    )
    .await;
    assert!(
        f.reads
            .query(TENANT, PROJECT, CONSUMER_TOKEN, discover_q())
            .await
            .is_ok()
    );
    assert!(
        f.reads
            .query(TENANT, PROJECT, CONSUMER_TOKEN, read_content_q())
            .await
            .is_ok()
    );
    let adopted = f
        .adopt_export(
            CONSUMER_TOKEN,
            "consumer-current",
            &consumer_session,
            &export,
            "bnd-adopt-allowed",
        )
        .await
        .unwrap();
    assert_eq!(adopted["receipt"]["data"]["adopted"], true);
    assert_eq!(adopted["receipt"]["data"]["execution_authorized"], false);
    assert_eq!(adopted["execution_authorized"], false);

    let p = f.prepare(CONSUMER_TOKEN, "consumer-current").await;
    let claim = f
        .exec_ok(
            CONSUMER_TOKEN,
            "consumer-current",
            "bnd-claim",
            "task.claim_available",
            json!({
                "session_id": consumer_session,
                "expected_session_version": "1",
                "expected_responsibility_version": p["data"]["responsibility"]["version"],
                "expected_work_version": p["data"]["runtime"]["work_version"].as_str().unwrap_or("0"),
                "ttl_seconds": 600,
            }),
        )
        .await;

    let p = f.prepare(CONSUMER_TOKEN, "consumer-current").await;
    assert!(matches!(
        f.exec(
            CONSUMER_TOKEN,
            "consumer-current",
            "bnd-exec-prepare-denied",
            "execution.prepare",
            json!({
                "session_id": consumer_session,
                "expected_session_version": "1",
                "claim_id": claim["claim_id"],
                "expected_fence": claim["fence"],
                "expected_lease_version": claim["lease_version"],
                "expected_work_version": p["data"]["runtime"]["work_version"],
                "input_digest": INPUT_DIGEST,
                "declared_scope": ["src/consumer-current"],
            }),
        )
        .await,
        Err(PgError::Forbidden)
    ));

    // Case F: Grant all 4 boundaries -> execution.prepare and execution.start succeed.
    replace_consumer_grant(&f.admin, &f.db, "grant-all-boundaries", vec![], None).await;
    let p = f.prepare(CONSUMER_TOKEN, "consumer-current").await;
    let intent = f
        .exec_ok(
            CONSUMER_TOKEN,
            "consumer-current",
            "bnd-exec-prepare-ok",
            "execution.prepare",
            json!({
                "session_id": consumer_session,
                "expected_session_version": "1",
                "claim_id": claim["claim_id"],
                "expected_fence": claim["fence"],
                "expected_lease_version": claim["lease_version"],
                "expected_work_version": p["data"]["runtime"]["work_version"],
                "input_digest": INPUT_DIGEST,
                "declared_scope": ["src/consumer-current"],
            }),
        )
        .await;
    let p = f.prepare(CONSUMER_TOKEN, "consumer-current").await;
    let started = f
        .exec(
            CONSUMER_TOKEN,
            "consumer-current",
            "bnd-exec-start-ok",
            "execution.start",
            json!({
                "session_id": consumer_session,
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
}

/// 5. Cycle rejection test on cross-workstream dependency graph:
/// verifies `validate_cross_stream_graph`, `SourceStore::ingest`, and
/// `delivery.export.publish` all reject cross-workstream cycles cleanly.
#[tokio::test]
async fn cross_workstream_dependency_cycles_are_rejected_before_publication() {
    let f = Box::pin(setup_three_streams()).await;

    // 5A. Direct graph validator: legal zigzag A1(S1) -> B1(S2) -> A2(S1) succeeds;
    // 2-stream and 3-stream cycles return explainable DependencyCycle paths.
    let catalog = &f.bundle.catalog;
    let bind = |work: &str, stream: u128| WorkstreamWorkBinding {
        project_id: PROJECT.into(),
        workstream_id: Id::from(stream),
        work_item_id: work.into(),
    };
    let ownership = vec![bind("A1", 1), bind("B1", 2), bind("C1", 3), bind("A2", 1)];
    let ids: Vec<String> = ownership.iter().map(|b| b.work_item_id.clone()).collect();
    let edge = |from: usize, to: usize| WorkstreamDependencyEdge {
        from: ownership[from].clone(),
        to: ownership[to].clone(),
        required: true,
    };

    assert!(
        validate_cross_stream_graph(catalog, &ids, &ownership, &[edge(0, 1), edge(1, 3)]).is_ok(),
        "legal cross-stream zigzag A1 -> B1 -> A2 must be accepted"
    );
    match validate_cross_stream_graph(
        catalog,
        &ids,
        &ownership,
        &[edge(0, 1), edge(1, 2), edge(2, 0)],
    ) {
        Err(PgError::DependencyCycle(path)) => {
            assert_eq!(path.first(), path.last());
            assert!(path.iter().any(|n| n == "A1"));
            assert!(path.iter().any(|n| n == "B1"));
            assert!(path.iter().any(|n| n == "C1"));
        }
        other => panic!("expected DependencyCycle for 3-stream loop, got {other:?}"),
    }

    // 5B. SourceStore::ingest rejects a cyclic cross-workstream WorkstreamBundle before publication.
    let mut cyclic_bundle = f.bundle.clone();
    {
        let provider = cyclic_bundle
            .contracts
            .iter_mut()
            .find(|c| c.contract.work_id.as_str() == "provider-a")
            .unwrap();
        provider.contract.codec = WorkContract::CODEC_V6.into();
        provider
            .contract
            .required_dependencies
            .push("consumer-current".into());
        provider.contract.dependency_acceptance.insert(
            "consumer-current".into(),
            DependencyAcceptanceMode::CrossWorkstream(CrossWorkstreamDependencyPolicy {
                review_assurance: CrossWorkstreamReviewAssurance::SimulatedMemberIndependent,
                version_policy: DeliveryVersionPolicy::CurrentContract,
            }),
        );
    }
    let ingest_res = f
        .sources
        .ingest(IngestRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            actor_id: "provider-agent".into(),
            parser_version: "workstreams/6".into(),
            files: vec![SourceFile {
                path: "workstreams.json".into(),
                bytes: serde_json::to_vec(&cyclic_bundle).unwrap(),
            }],
        })
        .await;
    match ingest_res {
        Err(PgError::DependencyCycle(_)) => {}
        Err(PgError::Protocol(ref msg)) if msg.contains("cycle") => {}
        other => panic!(
            "SourceStore::ingest must reject cross-workstream cycle before publication, got {other:?}"
        ),
    }

    // 5C. delivery.export.publish also refuses publication if a cyclic contract graph exists.
    let (v1_receipt, v1_sha) = f
        .complete_work(
            PROVIDER_TOKEN,
            "provider-a",
            "ws-provider",
            "src/provider",
            "cycle-guard-artifact",
            "cyc-provider",
        )
        .await;
    let pub_session = f
        .start_session(SUPERVISOR_TOKEN, "provider-a", "cyc-pub-sess")
        .await;
    let cyclic_provider = cyclic_bundle
        .contracts
        .iter()
        .find(|c| c.contract.work_id.as_str() == "provider-a")
        .unwrap()
        .contract
        .clone();
    f.admin
        .execute(
            "UPDATE awr_team.work_contracts SET contract_json=$1, contract_hash=$2
             WHERE tenant_id=$3 AND project_id=$4 AND work_id='provider-a'",
            &[
                &json!(cyclic_provider),
                &cyclic_provider.hash().unwrap(),
                &TENANT,
                &PROJECT,
            ],
        )
        .await
        .unwrap();
    let consumer_prep = f.prepare(SUPERVISOR_TOKEN, "consumer-current").await;
    let publish_res = f
        .exec(
            SUPERVISOR_TOKEN,
            "provider-a",
            "cyc-publish-denied",
            "delivery.export.publish",
            json!({
                "session_id": pub_session,
                "expected_session_version": "1",
                "consumer_work_id": "consumer-current",
                "expected_consumer_contract_hash": consumer_prep["data"]["contract_hash"],
                "expected_consumer_ownership_version": consumer_prep["data"]["ownership_version"],
                "receipt_id": v1_receipt["receipt_id"],
                "expected_artifact_sha256": v1_sha,
            }),
        )
        .await;
    assert!(
        matches!(publish_res, Err(PgError::DependencyCycle(_))),
        "delivery.export.publish must reject cyclic cross-stream graph, got {publish_res:?}"
    );
}
