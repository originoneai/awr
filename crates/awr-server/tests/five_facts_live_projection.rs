#![cfg(feature = "pg-tests")]
//! End-to-end live `awr-server` HTTP + PostgreSQL integration tests proving that
//! `work.observe`, `work.snapshot`, `delivery.inspect`, and `completion.inspect`
//! project live `five_facts` from PostgreSQL across:
//! 1. Strict verification checks (missing required checks -> revoked evidence -> fresh active re-run)
//! 2. Merged (not yet released) -> Released -> Rolled Back transitions.

#[path = "../../awr-team-pg/tests/common/mod.rs"]
mod common;
#[path = "../../awr-team-pg/tests/fixtures/workstream_access.rs"]
mod fixture;

use awr_core::{Id, Workstream, WorkstreamCatalog, WorkstreamState};
use awr_server::delivery_adapter::trait_adapter::{
    AdapterReleaseObservation, AdapterRollbackObservation,
};
use awr_server::service::{ProjectBinding, ServiceConfig};
use awr_team::delivery::{
    ArtifactEntry, ArtifactManifest, CandidateBinding, DELIVERY_PROTOCOL,
    DELIVERY_PROTOCOL_VERSION, DeliveryCandidate, DeliveryEnvelope, DeliveryRecord, DeliveryTarget,
    FactProvenance, FactSource, IntegrationObservation, IntegrationOutcome, RevisionFormat,
    RevisionRef, TargetPrecondition,
};
use awr_team::{
    CompletionStage, ProjectId, RequestId, ScopeId, SourceActivationPlan, TenantId, WorkContract,
    WorkId, WorkstreamBundle, WorkstreamContract,
};
use awr_team_pg::{IngestRequest, SourceFile, SourceStore, WorkstreamReadStore};
use fixture::{A, PROJECT, TENANT, enable_writes};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio_postgres::Client;

const LIVE_BYTES: &[u8] = b"live-five-facts-artifact-bytes-1";

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn canonical_evidence_digest(
    work_id: &str,
    contract_hash: &str,
    input_digest: Option<&str>,
    output_digest: Option<&str>,
    execution_result_digest: Option<&str>,
    payload: &Value,
) -> String {
    let canonical = awr_team::canonical_json(&json!({
        "work_id": work_id,
        "contract_hash": contract_hash,
        "input_digest": input_digest,
        "output_digest": output_digest,
        "execution_result_digest": execution_result_digest,
        "payload": payload,
    }))
    .unwrap();
    sha256_hex(&canonical)
}

struct Server {
    query_url: String,
    command_url: String,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn start(store: WorkstreamReadStore) -> Server {
    store.check_schema().await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let config = ServiceConfig {
        version: 1,
        listen: address,
        allowed_hosts: vec![],
        allowed_web_origins: vec![],
        oauth: None,
        web_sso: None,
        projects: vec![ProjectBinding {
            key: "one".into(),
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
        }],
    };
    let router = awr_server::service::router(config, address, store).unwrap();
    let task = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    Server {
        query_url: format!("http://{address}/v1/projects/one/query"),
        command_url: format!("http://{address}/v1/projects/one/command"),
        task,
    }
}

fn http() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

async fn query_http(server: &Server, body: Value) -> Value {
    let response = http()
        .post(&server.query_url)
        .bearer_auth(A)
        .json(&body)
        .send()
        .await
        .unwrap();
    let status = response.status();
    let payload: Value = response.json().await.unwrap();
    assert_eq!(status, 200, "unexpected HTTP status {status}: {payload}");
    payload
}

async fn command_http(server: &Server, body: Value) -> (reqwest::StatusCode, Value) {
    let response = http()
        .post(&server.command_url)
        .bearer_auth(A)
        .json(&body)
        .send()
        .await
        .unwrap();
    let status = response.status();
    let payload: Value = response.json().await.unwrap();
    (status, payload)
}

async fn command_http_ok(
    server: &Server,
    work_id: &str,
    request_id: &str,
    op: &str,
    args: Value,
) -> Value {
    let prepared = query_http(
        server,
        json!({ "protocol_version": 1, "op": "work.prepare", "work_id": work_id }),
    )
    .await;
    let body = json!({
        "protocol_version": 1,
        "request_id": request_id,
        "op": op,
        "workstream_id": prepared["workstream_id"],
        "work_id": work_id,
        "coordinator_epoch": prepared["coordinator_epoch"],
        "expected_project_revision": prepared["project_revision"],
        "expected_authority_version": prepared["authority_version"],
        "expected_ownership_version": prepared["data"]["ownership_version"],
        "expected_contract_hash": prepared["data"]["contract_hash"],
        "args": args,
    });
    let (status, payload) = command_http(server, body).await;
    assert_eq!(status, 200, "{op} failed with HTTP {status}: {payload}");
    payload
}

async fn fetch_all_live_five_facts(server: &Server, work_id: &str) -> Value {
    let observe = query_http(
        server,
        json!({ "protocol_version": 1, "op": "work.observe", "work_id": work_id }),
    )
    .await;
    let snapshot = query_http(
        server,
        json!({
            "protocol_version": 1,
            "op": "work.snapshot",
            "work_id": work_id,
            "max_context_bytes": 262144
        }),
    )
    .await;
    let delivery = query_http(
        server,
        json!({ "protocol_version": 1, "op": "delivery.inspect", "work_id": work_id }),
    )
    .await;
    let completion = query_http(
        server,
        json!({ "protocol_version": 1, "op": "completion.inspect", "work_id": work_id }),
    )
    .await;

    let observe_ff = observe["data"]["five_facts"].clone();
    let snapshot_ff = snapshot["data"]["observation"]["five_facts"].clone();
    let delivery_ff = delivery["data"]["delivery"]["five_facts"].clone();
    let completion_ff = completion["data"]["five_facts"].clone();

    assert!(
        observe_ff.is_object(),
        "work.observe must include live five_facts: {observe}"
    );
    assert_eq!(
        snapshot_ff, observe_ff,
        "work.snapshot observation.five_facts must match work.observe five_facts"
    );
    assert_eq!(
        delivery_ff, observe_ff,
        "delivery.inspect delivery.five_facts must match work.observe five_facts"
    );
    assert_eq!(
        completion_ff, observe_ff,
        "completion.inspect five_facts must match work.observe five_facts"
    );
    observe_ff
}

async fn publish_five_stage_contract(db: &str, work_id: &str) -> (String, String) {
    let contract = WorkContract {
        codec: WorkContract::CODEC.into(),
        work_id: WorkId::new(work_id).unwrap(),
        external_key: work_id.into(),
        goals: vec!["ship live five-fact release flow".into()],
        hard_rules: vec!["preserve strict stage separation".into()],
        scope_paths: vec!["src".into()],
        acceptance: vec!["verified and released cleanly".into()],
        required_dependencies: vec![],
        dependency_acceptance: Default::default(),
        execution_settlement: None,
        examples: None,
        logical_resources: vec![],
        required_completion_stages: vec![
            CompletionStage::Implemented,
            CompletionStage::Verified,
            CompletionStage::Approved,
            CompletionStage::Merged,
            CompletionStage::ReleasedOrDelivered,
        ],
        manual_attestation_policy: None,
        completion_policy: "review".into(),
        verification_requirements: vec!["ci.test".into(), "ci.export".into()],
    };
    let expected_hash = contract.hash().unwrap();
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
                    external_key: "alpha".into(),
                    title: "alpha".into(),
                    state: WorkstreamState::Active,
                    authority_version: 1,
                    goal_keys: vec!["alpha".into()],
                    acceptance_contracts: vec![],
                },
                Workstream {
                    id: Id::from(2),
                    project_id: PROJECT.into(),
                    external_key: "private-beta".into(),
                    title: "private-beta".into(),
                    state: WorkstreamState::Active,
                    authority_version: 1,
                    goal_keys: vec!["private-beta".into()],
                    acceptance_contracts: vec![],
                },
            ],
        },
        contracts: vec![WorkstreamContract {
            workstream_id: Id::from(1),
            contract,
        }],
    };
    let source = SourceStore::from_config(common::with_app_role(&common::test_config(), db));
    let ingested = source
        .ingest(IngestRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            actor_id: "agent".into(),
            parser_version: "workstreams/1".into(),
            files: vec![SourceFile {
                path: "workstreams.json".into(),
                bytes: serde_json::to_vec(&bundle).unwrap(),
            }],
        })
        .await
        .unwrap();
    source
        .approve(
            TENANT,
            PROJECT,
            &ingested.proposal_id,
            "reviewer",
            &ingested.manifest_digest,
        )
        .await
        .unwrap();
    let activation = source
        .activate_workstreams(
            TENANT,
            PROJECT,
            "agent",
            &ingested.proposal_id,
            &SourceActivationPlan {
                candidate_digest: ingested.manifest_digest.clone(),
                parser_version: ingested.parser_version.clone(),
                expected_authority_epoch: ingested.base_epoch.clone(),
                approved_candidate_digest: ingested.manifest_digest.clone(),
            },
        )
        .await
        .unwrap();
    (expected_hash, activation.snapshot_id)
}

async fn insert_evidence(
    admin: &Client,
    work_id: &str,
    ev_id: &str,
    exec_id: &str,
    art_id: &str,
    contract_hash: &str,
    result_digest: &str,
    payload: Value,
) -> String {
    let input_digest = "b".repeat(64);
    let ev_digest = canonical_evidence_digest(
        work_id,
        contract_hash,
        Some(&input_digest),
        Some(result_digest),
        Some(result_digest),
        &payload,
    );
    admin
        .execute(
            "INSERT INTO awr_team.evidence(
                tenant_id, project_id, id, work_id, execution_id, artifact_id, contract_hash,
                input_digest, output_digest, execution_result_digest, evidence_kind, trust_basis,
                digest, payload_json, created_by
             ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$9,'report','trusted_executor',$10,$11,'agent')",
            &[
                &TENANT,
                &PROJECT,
                &ev_id,
                &work_id,
                &exec_id,
                &art_id,
                &contract_hash,
                &input_digest,
                &result_digest,
                &ev_digest,
                &payload,
            ],
        )
        .await
        .unwrap();
    ev_digest
}

async fn seed_merge_observation(
    admin: &Client,
    snapshot_id: &str,
    work_id: &str,
    contract_hash: &str,
    commit: &str,
) {
    let manifest = ArtifactManifest {
        entries: vec![ArtifactEntry {
            artifact_id: "pkg".into(),
            sha256: "a".repeat(64),
            byte_length: "32".into(),
            locator: "git-blob:src/service.rs".into(),
        }],
    };
    let revision = RevisionRef {
        resource: "repo:live".into(),
        format: RevisionFormat::GitSha1,
        value: commit.to_owned(),
    };
    let binding = CandidateBinding {
        tenant_id: TenantId::new(TENANT).unwrap(),
        project_id: ProjectId::new(PROJECT).unwrap(),
        scope_id: ScopeId::new("main").unwrap(),
        workstream_id: Id::from(1).to_string(),
        work_id: WorkId::new(work_id).unwrap(),
        candidate_id: RequestId::new("cand-live-a").unwrap(),
        candidate_version: "1".into(),
        contract_hash: contract_hash.to_owned(),
        manifest_digest: manifest.digest().unwrap(),
        source_revision: Some(revision.clone()),
        source_fetch_ref: None,
        required_checks: vec!["ci.test".into(), "ci.export".into()],
        target: DeliveryTarget {
            resource: "repo:live".into(),
            reference: Some("refs/heads/main".into()),
            precondition: TargetPrecondition::Exact(RevisionRef {
                resource: "repo:live".into(),
                format: RevisionFormat::GitSha1,
                value: "0".repeat(40),
            }),
        },
    };
    let candidate = DeliveryCandidate {
        binding: binding.clone(),
        manifest,
    };
    let binding_digest = binding.digest().unwrap();

    admin
        .execute(
            "INSERT INTO awr_team.delivery_connectors(
                tenant_id, project_id, id, scope_id, workstream_id, work_id,
                provider, resource, principal_actor_id, principal_client_id,
                fact_source, version, coordinator_epoch, enabled, inspection_generation, configured_by_actor_id
             ) VALUES ($1,$2,'conn-live','main',$3,$4,'local_git','repo:live','agent','cli-a',
                       'adapter_observation',1,'epoch-a',true,1,'agent')",
            &[&TENANT, &PROJECT, &Id::from(1).to_string(), &work_id],
        )
        .await
        .unwrap();
    admin
        .execute(
            "INSERT INTO awr_team.delivery_candidates(
                tenant_id, project_id, binding_digest, work_id, candidate_id, candidate_version, body_json
             ) VALUES ($1,$2,$3,$4,'cand-live-a','1',$5)",
            &[
                &TENANT,
                &PROJECT,
                &binding_digest,
                &work_id,
                &serde_json::to_value(&candidate).unwrap(),
            ],
        )
        .await
        .unwrap();
    admin
        .execute(
            "INSERT INTO awr_team.delivery_inspections(
                tenant_id, project_id, id, connector_id, connector_version, generation,
                binding_digest, selection_version, source_snapshot_id, ownership_version,
                coordinator_epoch, actor_id, client_id, authority_binding, expires_at
             ) VALUES ($1,$2,'insp-live','conn-live',1,1,$3,1,$4,1,'epoch-a','agent','cli-a',
                       repeat('f',64),clock_timestamp() + interval '1 hour')",
            &[&TENANT, &PROJECT, &binding_digest, &snapshot_id],
        )
        .await
        .unwrap();
    admin
        .execute(
            "INSERT INTO awr_team.delivery_inbox(
                tenant_id, project_id, id, connector_id, event_id, inspection_id,
                input_digest, state, receipt_json
             ) VALUES ($1,$2,'inbox-live','conn-live','evt-live-1','insp-live',
                       repeat('e',64),'applied','{}'::jsonb)",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap();
    let obs = IntegrationObservation {
        binding: binding.clone(),
        request_id: None,
        external_reference: "target:live-a".into(),
        outcome: IntegrationOutcome::Applied,
        result_revision: Some(revision),
        contains_manifest_digest: Some(binding.manifest_digest),
        provenance: FactProvenance {
            source: FactSource::AdapterObservation,
            reference: "report:live-a".into(),
            observed_at_unix_ms: Some(1_700_000_000_000),
            recorded_at_unix_ms: 1_700_000_000_000,
        },
    };
    let envelope = DeliveryEnvelope {
        protocol: DELIVERY_PROTOCOL.into(),
        protocol_version: DELIVERY_PROTOCOL_VERSION,
        record: DeliveryRecord::IntegrationObservation(obs),
    };
    admin
        .execute(
            "INSERT INTO awr_team.delivery_facts(
                tenant_id, project_id, id, inbox_id, slot, envelope_json
             ) VALUES ($1,$2,'fact-merge-1','inbox-live','slot-obs',$3)",
            &[&TENANT, &PROJECT, &serde_json::to_value(&envelope).unwrap()],
        )
        .await
        .unwrap();
    admin
        .execute(
            "INSERT INTO awr_team.delivery_fact_heads(
                tenant_id, project_id, connector_id, work_id, slot, generation, fact_id
             ) VALUES ($1,$2,'conn-live',$3,'slot-obs',1,'fact-merge-1')",
            &[&TENANT, &PROJECT, &work_id],
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn live_http_read_endpoints_project_five_facts_across_verification_merge_release_and_rollback()
 {
    let (_guard, admin, db, store) = fixture::setup().await;
    enable_writes(&admin).await;
    let work_id = "a";
    let (contract_hash, snapshot_id) = publish_five_stage_contract(&db, work_id).await;
    let server = start(store).await;

    let result_digest = sha256_hex(LIVE_BYTES);
    let exec_id = "exec-live-a";
    let art_id = "art-live-a";
    admin
        .execute(
            "INSERT INTO awr_team.executions(
                tenant_id, project_id, id, work_id, fence, contract_hash,
                input_digest, executor_actor_id, state, result_digest
             ) VALUES ($1,$2,$3,$4,1,$5,$6,'agent','succeeded',$7)",
            &[
                &TENANT,
                &PROJECT,
                &exec_id,
                &work_id,
                &contract_hash,
                &"b".repeat(64),
                &result_digest,
            ],
        )
        .await
        .unwrap();
    admin
        .execute(
            "INSERT INTO awr_team.artifacts(
                tenant_id, project_id, id, object_key, sha256, byte_length, media_type, state, created_by, content
             ) VALUES ($1,$2,$3,'obj/live-a',$4,$5,'application/octet-stream','finalized','agent',$6)",
            &[
                &TENANT,
                &PROJECT,
                &art_id,
                &result_digest,
                &(LIVE_BYTES.len() as i64),
                &LIVE_BYTES,
            ],
        )
        .await
        .unwrap();

    // Step 0a: Evidence with missing required checks MUST fail closed over live HTTP.
    insert_evidence(
        &admin,
        work_id,
        "ev-missing-checks",
        exec_id,
        art_id,
        &contract_hash,
        &result_digest,
        json!({ "passed": true, "verified_checks": [] }),
    )
    .await;
    let missing_ff = fetch_all_live_five_facts(&server, work_id).await;
    assert_eq!(missing_ff["implemented"]["status"], "satisfied");
    assert_eq!(missing_ff["verified"]["status"], "missing");
    assert_eq!(
        missing_ff["verified"]["missing_required_checks"],
        json!(["ci.test", "ci.export"])
    );
    assert_eq!(missing_ff["goal_closable"], false);

    // Step 0b: Passing evidence revoked -> status becomes "revoked" over live HTTP.
    insert_evidence(
        &admin,
        work_id,
        "ev-revoked-checks",
        exec_id,
        art_id,
        &contract_hash,
        &result_digest,
        json!({ "passed": true, "verified_checks": ["ci.test", "ci.export"] }),
    )
    .await;
    admin
        .execute(
            "UPDATE awr_team.evidence
             SET status = 'revoked', revoked_at = clock_timestamp(),
                 revoked_by_actor_id = 'reviewer', revoked_reason = 'invalidated runner'
             WHERE tenant_id = $1 AND project_id = $2 AND id IN ('ev-missing-checks', 'ev-revoked-checks')",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap();
    let revoked_ff = fetch_all_live_five_facts(&server, work_id).await;
    assert_eq!(revoked_ff["verified"]["status"], "revoked");
    assert_eq!(revoked_ff["goal_closable"], false);
    assert_eq!(
        revoked_ff["verified"]["revoked_evidence_ids"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // Step 0c: Fresh active re-run + independent review + merge (Stage 1: MERGED, not yet released).
    let active_ev_digest = insert_evidence(
        &admin,
        work_id,
        "ev-active-rerun",
        exec_id,
        art_id,
        &contract_hash,
        &result_digest,
        json!({ "passed": true, "verified_checks": ["ci.test", "ci.export"] }),
    )
    .await;
    for person in ["person-dev", "person-rev"] {
        admin
            .execute(
                "INSERT INTO awr_team.persons(tenant_id, project_id, id, display_name, status)
                 VALUES ($1,$2,$3,$3,'active') ON CONFLICT DO NOTHING",
                &[&TENANT, &PROJECT, &person],
            )
            .await
            .unwrap();
    }
    admin
        .execute(
            "INSERT INTO awr_team.review_rounds(
                tenant_id, project_id, id, work_id, round_index, bundle_hash,
                contract_hash, author_actor_id, author_person_id, state,
                evidence_id, execution_id, artifact_digest, execution_result_digest
             ) VALUES ($1,$2,'rr-live-1',$3,1,$4,$5,'agent','person-dev','approved',
                       'ev-active-rerun',$6,$7,$7)",
            &[
                &TENANT,
                &PROJECT,
                &work_id,
                &active_ev_digest,
                &contract_hash,
                &exec_id,
                &result_digest,
            ],
        )
        .await
        .unwrap();
    admin
        .execute(
            "INSERT INTO awr_team.review_decisions(
                tenant_id, project_id, id, review_round_id, work_id, bundle_hash,
                reviewer_actor_id, reviewer_person_id, decision, reason,
                independence_kind, approval_basis
             ) VALUES ($1,$2,'dec-live-1','rr-live-1',$3,$4,'reviewer','person-rev',
                       'approve','looks good','team_independent','human_independent_review')",
            &[&TENANT, &PROJECT, &work_id, &active_ev_digest],
        )
        .await
        .unwrap();
    let commit = "1".repeat(40);
    seed_merge_observation(&admin, &snapshot_id, work_id, &contract_hash, &commit).await;

    let merged_ff = fetch_all_live_five_facts(&server, work_id).await;
    assert_eq!(merged_ff["work_id"], work_id);
    assert_eq!(merged_ff["contract_hash"], contract_hash);
    assert_eq!(merged_ff["implemented"]["status"], "satisfied");
    assert_eq!(merged_ff["verified"]["status"], "satisfied");
    assert_eq!(merged_ff["approved"]["status"], "satisfied");
    assert_eq!(
        merged_ff["approved"]["independence_kind"],
        "team_independent"
    );
    assert_eq!(merged_ff["merged"]["status"], "satisfied");
    assert_eq!(merged_ff["merged"]["target_commit"], commit);
    assert_eq!(merged_ff["merged"]["automatically_verified"], true);
    assert_eq!(merged_ff["released_or_delivered"]["status"], "pending");
    assert_eq!(
        merged_ff["released_or_delivered"]["history"],
        json!([]),
        "merged work must have no fabricated release receipt"
    );
    assert_eq!(merged_ff["goal_closable"], false);
    assert_eq!(
        merged_ff["missing_required_stages"],
        json!(["released_or_delivered"])
    );

    // Stage 2: RELEASED via real HTTP /v1/projects/one/command (`delivery.release.record`),
    // fed through `AdapterReleaseObservation` rather than direct storage writes.
    // First confirm contract-gated manual attestation rejects disallowed `operator_recorded`.
    let prepared_before_release = query_http(
        &server,
        json!({ "protocol_version": 1, "op": "work.prepare", "work_id": work_id }),
    )
    .await;
    let (denied_status, denied_body) = command_http(
        &server,
        json!({
            "protocol_version": 1,
            "request_id": "rel-manual-denied",
            "op": "delivery.release.record",
            "workstream_id": prepared_before_release["workstream_id"],
            "work_id": work_id,
            "coordinator_epoch": prepared_before_release["coordinator_epoch"],
            "expected_project_revision": prepared_before_release["project_revision"],
            "expected_authority_version": prepared_before_release["authority_version"],
            "expected_ownership_version": prepared_before_release["data"]["ownership_version"],
            "expected_contract_hash": prepared_before_release["data"]["contract_hash"],
            "args": {
                "session_id": "session-a",
                "expected_session_version": "1",
                "target_environment": "production",
                "release_version": "v2.1.0-manual",
                "artifact_digest": result_digest.clone(),
                "delivery_receipt_ref": "manual://prod/v2.1.0",
                "post_release_check_status": "passed",
                "trust_level": "operator_recorded",
                "automatically_verified": false,
                "reason": "manual attempt without contract policy"
            }
        }),
    )
    .await;
    assert_eq!(
        denied_status, 403,
        "operator_recorded release without contract policy must be Forbidden: {denied_body}"
    );

    let (forged_status, forged_body) = command_http(
        &server,
        json!({
            "protocol_version": 1,
            "request_id": "rel-manual-forged",
            "op": "delivery.release.record",
            "workstream_id": prepared_before_release["workstream_id"],
            "work_id": work_id,
            "coordinator_epoch": prepared_before_release["coordinator_epoch"],
            "expected_project_revision": prepared_before_release["project_revision"],
            "expected_authority_version": prepared_before_release["authority_version"],
            "expected_ownership_version": prepared_before_release["data"]["ownership_version"],
            "expected_contract_hash": prepared_before_release["data"]["contract_hash"],
            "args": {
                "session_id": "session-a",
                "expected_session_version": "1",
                "target_environment": "production",
                "release_version": "v2.1.0-forged",
                "artifact_digest": result_digest.clone(),
                "delivery_receipt_ref": "manual://prod/forged",
                "post_release_check_status": "passed",
                "trust_level": "operator_recorded",
                "automatically_verified": true
            }
        }),
    )
    .await;
    assert_ne!(
        forged_status, 200,
        "operator_recorded + automatically_verified=true must fail closed: {forged_body}"
    );

    let release_obs = AdapterReleaseObservation {
        provider_id: "deploy_adapter".into(),
        work_id: work_id.into(),
        target_environment: "production".into(),
        recipient: Some("prod-cluster".into()),
        release_version: "v2.1.0".into(),
        artifact_digest: result_digest.clone(),
        delivery_receipt_ref: "deploy://prod/v2.1.0".into(),
        post_release_check_status: "passed".into(),
        automatically_verified: true,
        completion_receipt_id: None,
        reason: Some("production rollout verified".into()),
        observed_at_unix_ms: 1_700_000_000_000,
    };
    let release_args = release_obs
        .to_record_release_command_args("session-a", "1")
        .unwrap();
    let release_reply = command_http_ok(
        &server,
        work_id,
        "rel-prod-1",
        "delivery.release.record",
        release_args.clone(),
    )
    .await;
    assert_eq!(release_reply["replayed"], false);
    let release_id = release_reply["receipt"]["data"]["release_id"]
        .as_str()
        .unwrap()
        .to_owned();
    // Exact idempotent replay on HTTP command endpoint returns the original release receipt.
    let replay_body = json!({
        "protocol_version": 1,
        "request_id": "rel-prod-1",
        "op": "delivery.release.record",
        "workstream_id": prepared_before_release["workstream_id"],
        "work_id": work_id,
        "coordinator_epoch": prepared_before_release["coordinator_epoch"],
        "expected_project_revision": prepared_before_release["project_revision"],
        "expected_authority_version": prepared_before_release["authority_version"],
        "expected_ownership_version": prepared_before_release["data"]["ownership_version"],
        "expected_contract_hash": prepared_before_release["data"]["contract_hash"],
        "args": release_args,
    });
    let (replay_status, replay_payload) = command_http(&server, replay_body).await;
    assert_eq!(replay_status, 200, "exact replay failed: {replay_payload}");
    assert_eq!(replay_payload["replayed"], true);
    assert_eq!(replay_payload["receipt"]["data"]["release_id"], release_id);

    let released_ff = fetch_all_live_five_facts(&server, work_id).await;
    assert_eq!(released_ff["merged"]["status"], "satisfied");
    assert_eq!(released_ff["released_or_delivered"]["status"], "satisfied");
    assert_eq!(
        released_ff["released_or_delivered"]["current_effective_release_id"],
        release_id
    );
    assert_eq!(
        released_ff["released_or_delivered"]["current_effective_version"],
        "v2.1.0"
    );
    assert_eq!(
        released_ff["released_or_delivered"]["target_environment"],
        "production"
    );
    assert_eq!(
        released_ff["released_or_delivered"]["trust_level"],
        "adapter_observation"
    );
    assert_eq!(
        released_ff["released_or_delivered"]["automatically_verified"],
        true
    );
    assert_eq!(
        released_ff["released_or_delivered"]["history"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(released_ff["goal_closable"], true);
    assert_eq!(released_ff["missing_required_stages"], json!([]));

    // Stage 3: ROLLED BACK via real HTTP /v1/projects/one/command (`delivery.release.rollback`).
    let rollback_obs = AdapterRollbackObservation {
        provider_id: "deploy_adapter".into(),
        work_id: work_id.into(),
        rollback_of_release_id: release_id.clone(),
        restored_release_version: "v2.0.9".into(),
        restored_artifact_digest: "9".repeat(64),
        delivery_receipt_ref: "deploy://prod/rollback-v2.0.9".into(),
        post_release_check_status: "passed".into(),
        automatically_verified: true,
        reason: "latency regression on production canary".into(),
        observed_at_unix_ms: 1_700_000_060_000,
    };
    let rollback_reply = command_http_ok(
        &server,
        work_id,
        "rel-prod-rb-1",
        "delivery.release.rollback",
        rollback_obs
            .to_record_rollback_command_args("session-a", "1")
            .unwrap(),
    )
    .await;
    assert_eq!(rollback_reply["replayed"], false);
    let rollback_id = rollback_reply["receipt"]["data"]["release_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let rolled_back_ff = fetch_all_live_five_facts(&server, work_id).await;
    assert_eq!(rolled_back_ff["merged"]["status"], "satisfied");
    assert_eq!(
        rolled_back_ff["released_or_delivered"]["status"],
        "rolled_back"
    );
    assert_eq!(
        rolled_back_ff["released_or_delivered"]["current_effective_release_id"],
        rollback_id
    );
    assert_eq!(
        rolled_back_ff["released_or_delivered"]["current_effective_version"],
        "v2.0.9"
    );
    assert_eq!(
        rolled_back_ff["released_or_delivered"]["target_environment"],
        "production"
    );
    let history = rolled_back_ff["released_or_delivered"]["history"]
        .as_array()
        .unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0]["release_id"], release_id);
    assert_eq!(history[0]["is_current_effective"], false);
    assert_eq!(history[1]["release_id"], rollback_id);
    assert_eq!(history[1]["rollback_of_release_id"], release_id);
    assert_eq!(history[1]["is_current_effective"], true);
    assert_eq!(rolled_back_ff["goal_closable"], false);
    assert_eq!(
        rolled_back_ff["missing_required_stages"],
        json!(["released_or_delivered"])
    );
}
