#![cfg(feature = "pg-tests")]
//! PostgreSQL integration tests for five-fact completion separation, release &
//! rollback history, contract-gated manual attestation, post-delivery risk,
//! moved-target content proof validation, and durable webhook deduplication.

mod common;

use awr_team::delivery::*;
use awr_team::{
    CompletionStage, ExternalApprovalMapping, ManualAttestationPolicy, ProjectId, RequestId,
    ScopeId, TenantId, WorkContract, WorkId,
};
use awr_team_pg::{
    ApprovedFactStatus, DeliveryReleaseStore, EXPECTED_SCHEMA_VERSION, ImplementedFactStatus,
    MergedFactStatus, PgError, PostReleaseCheckStatus, RecordReleaseRequest, RecordRollbackRequest,
    ReleaseTrustLevel, ReleasedFactStatus, VerifiedFactStatus, WebhookDedupOutcome, check_schema,
    migrate,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use tokio_postgres::Client;

const PKG_BYTES: &[u8] = b"pkg-bytes-v1";
const LOG_BYTES: &[u8] = b"ci log output bytes v1!!";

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

const TENANT: &str = "tenant-5f";
const PROJECT: &str = "proj-5f";
const SNAPSHOT: &str = "snap-5f-1";
const ACTOR_DEV: &str = "actor-dev";
const ACTOR_REV: &str = "actor-rev";
const ACTOR_OPS: &str = "actor-ops";
const PERSON_DEV: &str = "person-dev";
const PERSON_REV: &str = "person-rev";

fn make_contract(
    work_id: &str,
    verification_requirements: Vec<String>,
    required_completion_stages: Vec<CompletionStage>,
    manual_attestation_policy: Option<ManualAttestationPolicy>,
) -> WorkContract {
    WorkContract {
        codec: WorkContract::CODEC.into(),
        work_id: WorkId::new(work_id).unwrap(),
        external_key: work_id.to_uppercase(),
        goals: vec!["deliver reliably".into()],
        hard_rules: vec!["never conflate merge with release".into()],
        scope_paths: vec!["src/service.rs".into()],
        acceptance: vec!["verified and delivered".into()],
        required_dependencies: vec![],
        completion_policy: "review".into(),
        verification_requirements,
        dependency_acceptance: BTreeMap::new(),
        execution_settlement: None,
        examples: None,
        logical_resources: vec![],
        required_completion_stages,
        manual_attestation_policy,
    }
}

async fn seed_project(admin: &Client, tenant: &str, project: &str, snapshot: &str) {
    admin
        .execute(
            "INSERT INTO awr_team.tenants(id, name, status) VALUES ($1, $1, 'active') ON CONFLICT DO NOTHING",
            &[&tenant],
        )
        .await
        .unwrap();
    for (actor, kind) in [
        (ACTOR_DEV, "agent"),
        (ACTOR_REV, "human"),
        (ACTOR_OPS, "human"),
        ("actor-sys", "system"),
    ] {
        admin
            .execute(
                "INSERT INTO awr_team.actors(tenant_id, id, kind, display_name, status)
                 VALUES ($1, $2, $3, $2, 'active') ON CONFLICT DO NOTHING",
                &[&tenant, &actor, &kind],
            )
            .await
            .unwrap();
    }
    admin
        .execute(
            "INSERT INTO awr_team.projects(tenant_id, id, key, mode, coordinator_epoch, status)
             VALUES ($1, $2, $2, 'team', 'ep-1', 'active')",
            &[&tenant, &project],
        )
        .await
        .unwrap();
    admin
        .execute(
            "INSERT INTO awr_team.work_scopes(tenant_id, project_id, id, name, status)
             VALUES ($1, $2, 'main', 'Main', 'active')",
            &[&tenant, &project],
        )
        .await
        .unwrap();
    admin
        .execute(
            "INSERT INTO awr_team.source_snapshots(
                tenant_id, project_id, id, manifest_digest, source_ref_json, parser_version, created_by
             ) VALUES ($1, $2, $3, repeat('1', 64), '{}'::jsonb, 'v1', $4)",
            &[&tenant, &project, &snapshot, &ACTOR_OPS],
        )
        .await
        .unwrap();
    admin
        .execute(
            "UPDATE awr_team.projects SET active_snapshot_id = $3 WHERE tenant_id = $1 AND id = $2",
            &[&tenant, &project, &snapshot],
        )
        .await
        .unwrap();
    for person in [PERSON_DEV, PERSON_REV] {
        admin
            .execute(
                "INSERT INTO awr_team.persons(tenant_id, project_id, id, display_name, status)
                 VALUES ($1, $2, $3, $3, 'active') ON CONFLICT DO NOTHING",
                &[&tenant, &project, &person],
            )
            .await
            .unwrap();
    }
}

async fn seed_work(
    admin: &Client,
    tenant: &str,
    project: &str,
    snapshot: &str,
    contract: &WorkContract,
) -> String {
    let work_id = contract.work_id.as_str();
    let hash = contract.hash().unwrap();
    let contract_json = serde_json::to_value(contract).unwrap();
    admin
        .execute(
            "INSERT INTO awr_team.work_items(tenant_id, project_id, id, external_key)
             VALUES ($1, $2, $3, $4)",
            &[&tenant, &project, &work_id, &contract.external_key],
        )
        .await
        .unwrap();
    admin
        .execute(
            "INSERT INTO awr_team.work_contracts(
                tenant_id, project_id, snapshot_id, scope_id, work_id,
                contract_hash, definition_state, title, contract_json
             ) VALUES ($1, $2, $3, 'main', $4, $5, 'enabled', $4, $6)",
            &[
                &tenant,
                &project,
                &snapshot,
                &work_id,
                &hash,
                &contract_json,
            ],
        )
        .await
        .unwrap();
    admin
        .execute(
            "INSERT INTO awr_team.work_runtime(tenant_id, project_id, scope_id, work_id, state)
             VALUES ($1, $2, 'main', $3, 'in_progress')",
            &[&tenant, &project, &work_id],
        )
        .await
        .unwrap();
    hash
}

async fn seed_implemented_and_verified(
    admin: &Client,
    work_id: &str,
    contract_hash: &str,
    checks: &[&str],
) -> (String, String) {
    let exec_id = format!("exec-{work_id}");
    let art_id = format!("art-{work_id}");
    let ev_id = format!("ev-{work_id}");
    let result_digest = sha256_hex(PKG_BYTES);
    let input_digest = "b".repeat(64);
    admin
        .execute(
            "INSERT INTO awr_team.executions(
                tenant_id, project_id, id, work_id, fence, contract_hash,
                input_digest, executor_actor_id, state, result_digest
             ) VALUES ($1, $2, $3, $4, 1, $5, $6, $7, 'succeeded', $8)",
            &[
                &TENANT,
                &PROJECT,
                &exec_id,
                &work_id,
                &contract_hash,
                &input_digest,
                &ACTOR_DEV,
                &result_digest,
            ],
        )
        .await
        .unwrap();
    admin
        .execute(
            "INSERT INTO awr_team.artifacts(
                tenant_id, project_id, id, object_key, sha256, byte_length, media_type, state, created_by, content
             ) VALUES ($1, $2, $3, 'obj/pkg', $4, $5, 'application/octet-stream', 'finalized', $6, $7)",
            &[
                &TENANT,
                &PROJECT,
                &art_id,
                &result_digest,
                &(PKG_BYTES.len() as i64),
                &ACTOR_DEV,
                &PKG_BYTES,
            ],
        )
        .await
        .unwrap();
    let payload = json!({
        "passed": true,
        "verified_checks": checks,
    });
    let ev_digest = canonical_evidence_digest(
        work_id,
        contract_hash,
        Some(&input_digest),
        Some(&result_digest),
        Some(&result_digest),
        &payload,
    );
    admin
        .execute(
            "INSERT INTO awr_team.evidence(
                tenant_id, project_id, id, work_id, execution_id, artifact_id, contract_hash,
                input_digest, output_digest, execution_result_digest, evidence_kind, trust_basis,
                digest, payload_json, created_by
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $9, 'report', 'trusted_executor', $10, $11, $12)",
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
                &ACTOR_DEV,
            ],
        )
        .await
        .unwrap();
    (art_id, ev_id)
}

async fn seed_review_approval(
    admin: &Client,
    work_id: &str,
    contract_hash: &str,
    round_id: &str,
    round_state: &str,
    independence_kind: &str,
    approval_basis: &str,
) {
    let decision_id = format!("dec-{round_id}");
    let (author_client_id, round_origins, reviewer_client_id, member_basis): (
        Option<&str>,
        Option<serde_json::Value>,
        Option<&str>,
        Option<serde_json::Value>,
    ) = if independence_kind == "simulated_member_independent" {
        let make_origin = |actor: &str, client: &str, member: &str, binding: &str| {
            json!({
                "codec": "awr-member-origin-v1",
                "actor_id": actor,
                "client_id": client,
                "actor_kind": "agent",
                "actor_membership_version": "1",
                "member_id": member,
                "member_actor_kind": "agent",
                "member_membership_version": "1",
                "binding_id": binding,
                "member_identity": {"kind": "simulated_member", "controller_ref": "ctrl-1"}
            })
        };
        let exec_origin = make_origin(ACTOR_DEV, "cli-dev", PERSON_DEV, "bind-dev");
        let rev_origin = make_origin(ACTOR_REV, "cli-rev", PERSON_REV, "bind-rev");
        let origins = json!({
            "codec": "awr-member-review-origins-v1",
            "executor": exec_origin.clone(),
            "submitter": exec_origin.clone(),
            "opener": exec_origin,
        });
        (
            Some("cli-dev"),
            Some(origins.clone()),
            Some("cli-rev"),
            Some(json!({
                "codec": "awr-simulated-member-review-v1",
                "policy": "caller_managed_execution_and_simulated_member_review",
                "origins": origins,
                "reviewer": rev_origin,
                "authority": {
                    "delegation_id": "del-1",
                    "membership_version": "1",
                    "workstream_grant_versions": {},
                    "snapshot_id": SNAPSHOT,
                },
                "approval_basis": approval_basis,
                "human_approval": false,
                "team_independent_acceptance": false,
            })),
        )
    } else {
        (None, None, None, None)
    };
    let ev_row = admin
        .query_opt(
            "SELECT id, digest, execution_id, output_digest, execution_result_digest
             FROM awr_team.evidence
             WHERE tenant_id = $1 AND project_id = $2 AND work_id = $3
             ORDER BY created_at DESC, id DESC LIMIT 1",
            &[&TENANT, &PROJECT, &work_id],
        )
        .await
        .unwrap();
    let (ev_id, bundle_hash, exec_id, art_digest, exec_result_digest): (
        Option<String>,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
    ) = match ev_row {
        Some(r) => (Some(r.get(0)), r.get(1), r.get(2), r.get(3), r.get(4)),
        None => (None, "c".repeat(64), None, None, None),
    };
    admin
        .execute(
            "INSERT INTO awr_team.review_rounds(
                tenant_id, project_id, id, work_id, round_index, bundle_hash,
                contract_hash, author_actor_id, author_person_id, author_client_id,
                member_origins_json, state, evidence_id, execution_id, artifact_digest,
                execution_result_digest
             ) VALUES ($1, $2, $3, $4, 1, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)",
            &[
                &TENANT,
                &PROJECT,
                &round_id,
                &work_id,
                &bundle_hash,
                &contract_hash,
                &ACTOR_DEV,
                &PERSON_DEV,
                &author_client_id,
                &round_origins,
                &round_state,
                &ev_id,
                &exec_id,
                &art_digest,
                &exec_result_digest,
            ],
        )
        .await
        .unwrap();
    admin
        .execute(
            "INSERT INTO awr_team.review_decisions(
                tenant_id, project_id, id, review_round_id, work_id, bundle_hash,
                reviewer_actor_id, reviewer_person_id, reviewer_client_id, decision, reason,
                independence_kind, approval_basis, member_review_basis_json
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, 'approve', 'verified', $10, $11, $12)",
            &[
                &TENANT,
                &PROJECT,
                &decision_id,
                &round_id,
                &work_id,
                &bundle_hash,
                &ACTOR_REV,
                &PERSON_REV,
                &reviewer_client_id,
                &independence_kind,
                &approval_basis,
                &member_basis,
            ],
        )
        .await
        .unwrap();
}

async fn seed_integration_observation_with_proof(
    admin: &Client,
    work_id: &str,
    contract_hash: &str,
    required_checks: Vec<String>,
    fact_source: FactSource,
    result_commit: &str,
    witness: Option<IntegrationContentWitness>,
) {
    let base_rev = "1".repeat(40);
    let source_rev = "2".repeat(40);
    let manifest = ArtifactManifest {
        entries: vec![ArtifactEntry {
            artifact_id: "pkg".into(),
            sha256: "a".repeat(64),
            byte_length: "12".into(),
            locator: "git-blob:src/service.rs".into(),
        }],
    };
    let binding = CandidateBinding {
        tenant_id: TenantId::new(TENANT).unwrap(),
        project_id: ProjectId::new(PROJECT).unwrap(),
        scope_id: ScopeId::new("main").unwrap(),
        workstream_id: awr_core::Id::from(1).to_string(),
        work_id: WorkId::new(work_id).unwrap(),
        candidate_id: RequestId::new(format!("cand-{work_id}")).unwrap(),
        candidate_version: "1".into(),
        contract_hash: contract_hash.to_owned(),
        manifest_digest: manifest.digest().unwrap(),
        source_revision: Some(RevisionRef {
            resource: "repo:demo".into(),
            format: RevisionFormat::GitSha1,
            value: source_rev,
        }),
        source_fetch_ref: None,
        required_checks,
        target: DeliveryTarget {
            resource: "repo:demo".into(),
            reference: Some("refs/heads/main".into()),
            precondition: TargetPrecondition::Exact(RevisionRef {
                resource: "repo:demo".into(),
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
    let proof_fact_id = format!("fact-proof-{work_id}");

    admin
        .execute(
            "INSERT INTO awr_team.delivery_connectors(
                tenant_id, project_id, id, scope_id, workstream_id, work_id,
                provider, resource, principal_actor_id, principal_client_id,
                fact_source, version, coordinator_epoch, enabled, inspection_generation, configured_by_actor_id
             ) VALUES ($1,$2,$3,'main',$4,$5,'github','repo:demo','actor-sys','cli-sys',$6,1,'ep-1',true,1,$7)",
            &[
                &TENANT,
                &PROJECT,
                &connector_id,
                &awr_core::Id::from(1).to_string(),
                &work_id,
                &fact_source.as_str(),
                &ACTOR_OPS,
            ],
        )
        .await
        .unwrap();
    admin
        .execute(
            "INSERT INTO awr_team.delivery_candidates(
                tenant_id, project_id, binding_digest, work_id, candidate_id, candidate_version, body_json
             ) VALUES ($1,$2,$3,$4,$5,'1',$6)",
            &[
                &TENANT,
                &PROJECT,
                &binding_digest,
                &work_id,
                &format!("cand-{work_id}"),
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
             ) VALUES ($1,$2,$3,$4,1,1,$5,1,$6,1,'ep-1','actor-sys','cli-sys',repeat('f',64),clock_timestamp() + interval '1 hour')",
            &[&TENANT, &PROJECT, &inspection_id, &connector_id, &binding_digest, &SNAPSHOT],
        )
        .await
        .unwrap();
    admin
        .execute(
            "INSERT INTO awr_team.delivery_inbox(
                tenant_id, project_id, id, connector_id, event_id, inspection_id,
                input_digest, state, receipt_json
             ) VALUES ($1,$2,$3,$4,'evt-obs',$5,repeat('e',64),'applied','{}'::jsonb)",
            &[&TENANT, &PROJECT, &inbox_id, &connector_id, &inspection_id],
        )
        .await
        .unwrap();

    let provenance = FactProvenance {
        source: fact_source,
        reference: format!("report:{work_id}"),
        observed_at_unix_ms: Some(1_700_000_000_000),
        recorded_at_unix_ms: 1_700_000_000_000,
    };
    let result_revision = RevisionRef {
        resource: "repo:demo".into(),
        format: RevisionFormat::GitSha1,
        value: result_commit.to_owned(),
    };
    let observation = IntegrationObservation {
        binding: binding.clone(),
        request_id: None,
        external_reference: format!("target:{work_id}"),
        outcome: IntegrationOutcome::Applied,
        result_revision: Some(result_revision.clone()),
        contains_manifest_digest: Some(binding.manifest_digest.clone()),
        provenance: provenance.clone(),
    };
    let obs_env = DeliveryEnvelope {
        protocol: DELIVERY_PROTOCOL.into(),
        protocol_version: DELIVERY_PROTOCOL_VERSION,
        record: DeliveryRecord::IntegrationObservation(observation.clone()),
    };
    admin
        .execute(
            "INSERT INTO awr_team.delivery_facts(tenant_id, project_id, id, inbox_id, slot, envelope_json)
             VALUES ($1,$2,$3,$4,'slot-obs',$5)",
            &[&TENANT, &PROJECT, &obs_fact_id, &inbox_id, &serde_json::to_value(&obs_env).unwrap()],
        )
        .await
        .unwrap();
    admin
        .execute(
            "INSERT INTO awr_team.delivery_fact_heads(tenant_id, project_id, connector_id, work_id, slot, generation, fact_id)
             VALUES ($1,$2,$3,$4,'slot-obs',1,$5)",
            &[&TENANT, &PROJECT, &connector_id, &work_id, &obs_fact_id],
        )
        .await
        .unwrap();

    if let Some(witness) = witness {
        let proof_env = DeliveryEnvelope {
            protocol: DELIVERY_PROTOCOL.into(),
            protocol_version: DELIVERY_PROTOCOL_VERSION,
            record: DeliveryRecord::IntegrationContentProof(IntegrationContentProof {
                binding,
                request_id: None,
                observation_reference: observation.external_reference,
                result_revision: Some(result_revision),
                witness,
                provenance,
            }),
        };
        admin
            .execute(
                "INSERT INTO awr_team.delivery_facts(tenant_id, project_id, id, inbox_id, slot, envelope_json)
                 VALUES ($1,$2,$3,$4,'slot-proof',$5)",
                &[
                    &TENANT,
                    &PROJECT,
                    &proof_fact_id,
                    &inbox_id,
                    &serde_json::to_value(&proof_env).unwrap(),
                ],
            )
            .await
            .unwrap();
        admin
            .execute(
                "INSERT INTO awr_team.delivery_fact_heads(tenant_id, project_id, connector_id, work_id, slot, generation, fact_id)
                 VALUES ($1,$2,$3,$4,'slot-proof',1,$5)",
                &[&TENANT, &PROJECT, &connector_id, &work_id, &proof_fact_id],
            )
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn five_facts_strictly_separate_merged_from_released_per_contract_stages() {
    let (_guard, admin, db) = common::fresh_team_schema().await;
    seed_project(&admin, TENANT, PROJECT, SNAPSHOT).await;
    let store =
        DeliveryReleaseStore::from_config(common::with_app_role(&common::test_config(), &db));

    // 1. Online feature requires all 5 stages.
    let online_contract = make_contract(
        "work-online",
        vec!["ci.test".into()],
        vec![
            CompletionStage::Implemented,
            CompletionStage::Verified,
            CompletionStage::Approved,
            CompletionStage::Merged,
            CompletionStage::ReleasedOrDelivered,
        ],
        None,
    );
    let online_hash = seed_work(&admin, TENANT, PROJECT, SNAPSHOT, &online_contract).await;
    seed_implemented_and_verified(&admin, "work-online", &online_hash, &["ci.test"]).await;
    seed_review_approval(
        &admin,
        "work-online",
        &online_hash,
        "rr-online",
        "approved",
        "team_independent",
        "human_independent_review",
    )
    .await;
    seed_integration_observation_with_proof(
        &admin,
        "work-online",
        &online_hash,
        vec!["ci.test".into()],
        FactSource::AdapterObservation,
        &"2".repeat(40),
        None,
    )
    .await;

    let before_release = store
        .five_fact_projection(TENANT, PROJECT, "work-online")
        .await
        .unwrap();
    assert_eq!(
        before_release.implemented.status,
        ImplementedFactStatus::Satisfied
    );
    assert_eq!(
        before_release.verified.status,
        VerifiedFactStatus::Satisfied
    );
    assert_eq!(
        before_release.approved.status,
        ApprovedFactStatus::Satisfied
    );
    assert_eq!(before_release.merged.status, MergedFactStatus::Satisfied);
    assert_eq!(
        before_release.released_or_delivered.status,
        ReleasedFactStatus::Pending,
        "merged must NEVER imply released_or_delivered"
    );
    assert!(!before_release.goal_closable);
    assert_eq!(
        before_release.missing_required_stages,
        vec![CompletionStage::ReleasedOrDelivered]
    );

    // 2. Library contract only requires [implemented, verified, approved, merged].
    let lib_contract = make_contract(
        "work-library",
        vec!["ci.test".into()],
        vec![
            CompletionStage::Implemented,
            CompletionStage::Verified,
            CompletionStage::Approved,
            CompletionStage::Merged,
        ],
        None,
    );
    let lib_hash = seed_work(&admin, TENANT, PROJECT, SNAPSHOT, &lib_contract).await;
    seed_implemented_and_verified(&admin, "work-library", &lib_hash, &["ci.test"]).await;
    seed_review_approval(
        &admin,
        "work-library",
        &lib_hash,
        "rr-lib",
        "approved",
        "team_independent",
        "human_independent_review",
    )
    .await;
    seed_integration_observation_with_proof(
        &admin,
        "work-library",
        &lib_hash,
        vec!["ci.test".into()],
        FactSource::AdapterObservation,
        &"2".repeat(40),
        None,
    )
    .await;

    let lib_proj = store
        .five_fact_projection(TENANT, PROJECT, "work-library")
        .await
        .unwrap();
    assert_eq!(lib_proj.merged.status, MergedFactStatus::Satisfied);
    assert_eq!(
        lib_proj.released_or_delivered.status,
        ReleasedFactStatus::NotApplicable
    );
    assert!(lib_proj.goal_closable);
    assert!(lib_proj.missing_required_stages.is_empty());

    // 3. Documentation contract requires [implemented, approved, released_or_delivered] (no merge).
    let doc_contract = make_contract(
        "work-doc",
        vec![],
        vec![
            CompletionStage::Implemented,
            CompletionStage::Approved,
            CompletionStage::ReleasedOrDelivered,
        ],
        None,
    );
    let doc_hash = seed_work(&admin, TENANT, PROJECT, SNAPSHOT, &doc_contract).await;
    seed_implemented_and_verified(&admin, "work-doc", &doc_hash, &[]).await;
    seed_review_approval(
        &admin,
        "work-doc",
        &doc_hash,
        "rr-doc",
        "approved",
        "team_independent",
        "human_independent_review",
    )
    .await;
    store
        .record_release(&RecordReleaseRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            work_id: "work-doc".into(),
            completion_receipt_id: None,
            target_environment: "docs-portal".into(),
            recipient: Some("customers".into()),
            release_version: "2026.12.18".into(),
            artifact_digest: "a".repeat(64),
            delivery_receipt_ref: "cdn://docs/2026.12.18".into(),
            post_release_check_status: PostReleaseCheckStatus::NotRequired,
            trust_level: ReleaseTrustLevel::AdapterObservation,
            automatically_verified: true,
            recorded_by_actor_id: "actor-sys".into(),
            reason: None,
        })
        .await
        .unwrap();
    let doc_proj = store
        .five_fact_projection(TENANT, PROJECT, "work-doc")
        .await
        .unwrap();
    assert_eq!(doc_proj.merged.status, MergedFactStatus::NotApplicable);
    assert_eq!(
        doc_proj.released_or_delivered.status,
        ReleasedFactStatus::Satisfied
    );
    assert!(doc_proj.goal_closable);

    // 4. Now record an adapter-observed release for work-online and verify closure flips true.
    store
        .record_release(&RecordReleaseRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            work_id: "work-online".into(),
            completion_receipt_id: None,
            target_environment: "production".into(),
            recipient: None,
            release_version: "v1.0.0".into(),
            artifact_digest: "a".repeat(64),
            delivery_receipt_ref: "deploy://prod/run-1".into(),
            post_release_check_status: PostReleaseCheckStatus::Passed,
            trust_level: ReleaseTrustLevel::AdapterObservation,
            automatically_verified: true,
            recorded_by_actor_id: "actor-sys".into(),
            reason: None,
        })
        .await
        .unwrap();
    let after_release = store
        .five_fact_projection(TENANT, PROJECT, "work-online")
        .await
        .unwrap();
    assert_eq!(
        after_release.released_or_delivered.status,
        ReleasedFactStatus::Satisfied
    );
    assert_eq!(
        after_release
            .released_or_delivered
            .current_effective_version
            .as_deref(),
        Some("v1.0.0")
    );
    assert!(after_release.released_or_delivered.automatically_verified);
    assert!(after_release.goal_closable);
}

#[tokio::test]
async fn release_and_rollback_history_switches_effective_version_while_retaining_full_history() {
    let (_guard, admin, db) = common::fresh_team_schema().await;
    seed_project(&admin, TENANT, PROJECT, SNAPSHOT).await;
    let store =
        DeliveryReleaseStore::from_config(common::with_app_role(&common::test_config(), &db));

    let contract = make_contract(
        "work-rb",
        vec![],
        vec![
            CompletionStage::Implemented,
            CompletionStage::Approved,
            CompletionStage::ReleasedOrDelivered,
        ],
        None,
    );
    let hash = seed_work(&admin, TENANT, PROJECT, SNAPSHOT, &contract).await;
    seed_implemented_and_verified(&admin, "work-rb", &hash, &[]).await;
    seed_review_approval(
        &admin,
        "work-rb",
        &hash,
        "rr-rb",
        "approved",
        "team_independent",
        "human_independent_review",
    )
    .await;

    let r1 = store
        .record_release(&RecordReleaseRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            work_id: "work-rb".into(),
            completion_receipt_id: None,
            target_environment: "production".into(),
            recipient: None,
            release_version: "v1.0.0".into(),
            artifact_digest: "1".repeat(64),
            delivery_receipt_ref: "deploy://prod/v1".into(),
            post_release_check_status: PostReleaseCheckStatus::Passed,
            trust_level: ReleaseTrustLevel::AdapterObservation,
            automatically_verified: true,
            recorded_by_actor_id: "actor-sys".into(),
            reason: None,
        })
        .await
        .unwrap();
    let r2 = store
        .record_release(&RecordReleaseRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            work_id: "work-rb".into(),
            completion_receipt_id: None,
            target_environment: "production".into(),
            recipient: None,
            release_version: "v2.0.0".into(),
            artifact_digest: "2".repeat(64),
            delivery_receipt_ref: "deploy://prod/v2".into(),
            post_release_check_status: PostReleaseCheckStatus::Passed,
            trust_level: ReleaseTrustLevel::AdapterObservation,
            automatically_verified: true,
            recorded_by_actor_id: "actor-sys".into(),
            reason: None,
        })
        .await
        .unwrap();
    let rb = store
        .record_rollback(&RecordRollbackRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            work_id: "work-rb".into(),
            rollback_of_release_id: r2.release_id.clone(),
            restored_release_version: "v1.0.0".into(),
            restored_artifact_digest: "1".repeat(64),
            delivery_receipt_ref: "deploy://prod/rollback-to-v1".into(),
            post_release_check_status: PostReleaseCheckStatus::Passed,
            trust_level: ReleaseTrustLevel::AdapterObservation,
            automatically_verified: true,
            recorded_by_actor_id: "actor-sys".into(),
            reason: "Elevated error rate on v2.0.0".into(),
        })
        .await
        .unwrap();

    let history = store
        .list_releases(TENANT, PROJECT, "work-rb", Some("production"))
        .await
        .unwrap();
    assert_eq!(history.len(), 3);
    assert_eq!(history[0].release_id, r1.release_id);
    assert!(!history[0].is_current_effective);
    assert_eq!(history[1].release_id, r2.release_id);
    assert!(!history[1].is_current_effective);
    assert_eq!(history[2].release_id, rb.release_id);
    assert!(history[2].is_current_effective);
    assert_eq!(
        history[2].rollback_of_release_id.as_deref(),
        Some(r2.release_id.as_str())
    );

    let proj = store
        .five_fact_projection(TENANT, PROJECT, "work-rb")
        .await
        .unwrap();
    assert_eq!(
        proj.released_or_delivered.status,
        ReleasedFactStatus::RolledBack
    );
    assert_eq!(
        proj.released_or_delivered
            .current_effective_version
            .as_deref(),
        Some("v1.0.0")
    );
    assert_eq!(proj.released_or_delivered.history.len(), 3);
    assert!(
        !proj.goal_closable,
        "a rolled-back release must not mark the goal closable"
    );

    // Immutability trigger rejects DELETE or field overwrite.
    assert!(
        admin
            .execute(
                "DELETE FROM awr_team.delivery_releases WHERE release_id = $1",
                &[&r1.release_id],
            )
            .await
            .is_err()
    );
    assert!(
        admin
            .execute(
                "UPDATE awr_team.delivery_releases SET release_version = 'tampered' WHERE release_id = $1",
                &[&r1.release_id],
            )
            .await
            .is_err()
    );

    // Subsequent forward fix release restores satisfied status while retaining all 4 history rows.
    let r3 = store
        .record_release(&RecordReleaseRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            work_id: "work-rb".into(),
            completion_receipt_id: None,
            target_environment: "production".into(),
            recipient: None,
            release_version: "v2.0.1".into(),
            artifact_digest: "3".repeat(64),
            delivery_receipt_ref: "deploy://prod/v2.0.1".into(),
            post_release_check_status: PostReleaseCheckStatus::Passed,
            trust_level: ReleaseTrustLevel::AdapterObservation,
            automatically_verified: true,
            recorded_by_actor_id: "actor-sys".into(),
            reason: Some("Hotfix restored service".into()),
        })
        .await
        .unwrap();
    let proj_after = store
        .five_fact_projection(TENANT, PROJECT, "work-rb")
        .await
        .unwrap();
    assert_eq!(
        proj_after.released_or_delivered.status,
        ReleasedFactStatus::Satisfied
    );
    assert_eq!(
        proj_after
            .released_or_delivered
            .current_effective_release_id
            .as_deref(),
        Some(r3.release_id.as_str())
    );
    assert_eq!(proj_after.released_or_delivered.history.len(), 4);
    assert!(proj_after.goal_closable);
}

#[tokio::test]
async fn operator_recorded_manual_attestation_is_contract_gated_and_never_auto_verified() {
    let (_guard, admin, db) = common::fresh_team_schema().await;
    seed_project(&admin, TENANT, PROJECT, SNAPSHOT).await;
    let store =
        DeliveryReleaseStore::from_config(common::with_app_role(&common::test_config(), &db));

    // Contract WITHOUT manual_attestation_policy -> OperatorRecorded release MUST be denied.
    let strict_contract = make_contract(
        "work-strict",
        vec![],
        vec![CompletionStage::ReleasedOrDelivered],
        None,
    );
    seed_work(&admin, TENANT, PROJECT, SNAPSHOT, &strict_contract).await;

    let denied = store
        .record_release(&RecordReleaseRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            work_id: "work-strict".into(),
            completion_receipt_id: None,
            target_environment: "staging".into(),
            recipient: None,
            release_version: "v1".into(),
            artifact_digest: "a".repeat(64),
            delivery_receipt_ref: "ticket://CHG-1".into(),
            post_release_check_status: PostReleaseCheckStatus::NotRequired,
            trust_level: ReleaseTrustLevel::OperatorRecorded,
            automatically_verified: false,
            recorded_by_actor_id: ACTOR_OPS.into(),
            reason: Some("Manual deploy".into()),
        })
        .await;
    assert!(matches!(denied, Err(PgError::Forbidden)));

    // Contract WITH explicit opt-in for operator-recorded release and integration.
    let opted_contract = make_contract(
        "work-manual",
        vec![],
        vec![
            CompletionStage::Merged,
            CompletionStage::ReleasedOrDelivered,
        ],
        Some(ManualAttestationPolicy {
            allow_operator_recorded_release: true,
            allow_operator_recorded_integration: true,
            external_approval_identity_map: vec![ExternalApprovalMapping {
                provider: "github".into(),
                external_identity: "ops-lead".into(),
                awr_actor_id: ACTOR_OPS.into(),
                person_id: Some("person-ops".into()),
            }],
        }),
    );
    let opted_hash = seed_work(&admin, TENANT, PROJECT, SNAPSHOT, &opted_contract).await;

    // Masquerading as automatically_verified = true is rejected at app layer...
    let forged = store
        .record_release(&RecordReleaseRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            work_id: "work-manual".into(),
            completion_receipt_id: None,
            target_environment: "staging".into(),
            recipient: None,
            release_version: "v1".into(),
            artifact_digest: "a".repeat(64),
            delivery_receipt_ref: "ticket://CHG-2".into(),
            post_release_check_status: PostReleaseCheckStatus::Passed,
            trust_level: ReleaseTrustLevel::OperatorRecorded,
            automatically_verified: true,
            recorded_by_actor_id: ACTOR_OPS.into(),
            reason: Some("Forged auto verify".into()),
        })
        .await;
    assert!(matches!(forged, Err(PgError::EvidenceInvalid)));

    // ...AND rejected directly by the PostgreSQL CHECK constraint!
    let db_check = admin
        .execute(
            "INSERT INTO awr_team.delivery_releases(
                tenant_id, project_id, release_id, work_id, target_environment,
                release_version, artifact_digest, delivery_receipt_ref,
                post_release_check_status, trust_level, automatically_verified, recorded_by_actor_id
             ) VALUES ($1,$2,'rel-forged','work-manual','staging','v1',repeat('a',64),
                       'ticket://CHG-2','passed','operator_recorded',TRUE,$3)",
            &[&TENANT, &PROJECT, &ACTOR_OPS],
        )
        .await;
    assert!(
        db_check.is_err(),
        "DB CHECK constraint must forbid operator_recorded with automatically_verified=TRUE"
    );

    // Honest OperatorRecorded with automatically_verified = false succeeds.
    let recorded = store
        .record_release(&RecordReleaseRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            work_id: "work-manual".into(),
            completion_receipt_id: None,
            target_environment: "staging".into(),
            recipient: None,
            release_version: "v1".into(),
            artifact_digest: "a".repeat(64),
            delivery_receipt_ref: "ticket://CHG-2".into(),
            post_release_check_status: PostReleaseCheckStatus::Passed,
            trust_level: ReleaseTrustLevel::OperatorRecorded,
            automatically_verified: false,
            recorded_by_actor_id: ACTOR_OPS.into(),
            reason: Some("Verified via release ticket".into()),
        })
        .await
        .unwrap();
    assert_eq!(recorded.trust_level, ReleaseTrustLevel::OperatorRecorded);
    assert!(!recorded.automatically_verified);

    // OperatorRecorded integration is also reflected honestly with automatically_verified = false.
    seed_integration_observation_with_proof(
        &admin,
        "work-manual",
        &opted_hash,
        vec![],
        FactSource::OperatorRecorded,
        &"9".repeat(40),
        None,
    )
    .await;
    let proj = store
        .five_fact_projection(TENANT, PROJECT, "work-manual")
        .await
        .unwrap();
    assert_eq!(proj.merged.status, MergedFactStatus::Satisfied);
    assert_eq!(
        proj.merged.trust_level.as_deref(),
        Some("operator_recorded")
    );
    assert!(!proj.merged.automatically_verified);
    assert_eq!(
        proj.released_or_delivered.trust_level,
        Some(ReleaseTrustLevel::OperatorRecorded)
    );
    assert!(!proj.released_or_delivered.automatically_verified);
    assert!(proj.goal_closable);
}

#[tokio::test]
async fn equivalent_moved_target_diff_and_post_delivery_risk_are_projected_accurately() {
    let (_guard, admin, db) = common::fresh_team_schema().await;
    seed_project(&admin, TENANT, PROJECT, SNAPSHOT).await;
    let store =
        DeliveryReleaseStore::from_config(common::with_app_role(&common::test_config(), &db));

    // 1. Unverified target checks on EquivalentMovedTargetDiff MUST block merged satisfaction.
    let unchecked_contract = make_contract(
        "work-unchecked",
        vec!["ci.target".into()],
        vec![CompletionStage::Merged],
        None,
    );
    let unchecked_hash = seed_work(&admin, TENANT, PROJECT, SNAPSHOT, &unchecked_contract).await;
    seed_integration_observation_with_proof(
        &admin,
        "work-unchecked",
        &unchecked_hash,
        vec!["ci.target".into()],
        FactSource::AdapterObservation,
        &"9".repeat(40),
        Some(IntegrationContentWitness::EquivalentMovedTargetDiff {
            source_snapshot: "3".repeat(40),
            result_snapshot: "4".repeat(40),
            base_revision: "1".repeat(40),
            target_parent_revision: "5".repeat(40),
            expected_merged_tree: "4".repeat(40),
            patch_equivalence_digest: "6".repeat(64),
            target_checks_verified: false,
        }),
    )
    .await;
    let unchecked_proj = store
        .five_fact_projection(TENANT, PROJECT, "work-unchecked")
        .await
        .unwrap();
    assert_ne!(unchecked_proj.merged.status, MergedFactStatus::Satisfied);
    assert!(!unchecked_proj.goal_closable);

    // 2. Verified target checks on EquivalentMovedTargetDiff satisfy merged.
    let checked_contract = make_contract(
        "work-checked",
        vec!["ci.target".into()],
        vec![CompletionStage::Merged],
        None,
    );
    let checked_hash = seed_work(&admin, TENANT, PROJECT, SNAPSHOT, &checked_contract).await;
    seed_integration_observation_with_proof(
        &admin,
        "work-checked",
        &checked_hash,
        vec!["ci.target".into()],
        FactSource::AdapterObservation,
        &"9".repeat(40),
        Some(IntegrationContentWitness::EquivalentMovedTargetDiff {
            source_snapshot: "3".repeat(40),
            result_snapshot: "4".repeat(40),
            base_revision: "1".repeat(40),
            target_parent_revision: "5".repeat(40),
            expected_merged_tree: "4".repeat(40),
            patch_equivalence_digest: "6".repeat(64),
            target_checks_verified: true,
        }),
    )
    .await;
    let checked_proj = store
        .five_fact_projection(TENANT, PROJECT, "work-checked")
        .await
        .unwrap();
    assert_eq!(checked_proj.merged.status, MergedFactStatus::Satisfied);
    assert_eq!(
        checked_proj.merged.content_proof_kind.as_deref(),
        Some("equivalent_moved_target_diff")
    );
    assert_eq!(checked_proj.merged.target_checks_verified, Some(true));
    assert!(checked_proj.merged.automatically_verified);
    assert!(checked_proj.goal_closable);

    // 3. Simulated review is reported as SimulatedOnly, never Satisfied.
    let sim_contract = make_contract("work-sim", vec![], vec![CompletionStage::Approved], None);
    let sim_hash = seed_work(&admin, TENANT, PROJECT, SNAPSHOT, &sim_contract).await;
    seed_implemented_and_verified(&admin, "work-sim", &sim_hash, &[]).await;
    seed_review_approval(
        &admin,
        "work-sim",
        &sim_hash,
        "rr-sim",
        "approved",
        "simulated_member_independent",
        "simulated_member_independent_review",
    )
    .await;
    let sim_proj = store
        .five_fact_projection(TENANT, PROJECT, "work-sim")
        .await
        .unwrap();
    assert_eq!(sim_proj.approved.status, ApprovedFactStatus::SimulatedOnly);
    assert!(!sim_proj.goal_closable);

    // 4. Post-delivery risk flags invalidated approval and revoked export while keeping release history.
    let risk_contract = make_contract(
        "work-risk",
        vec![],
        vec![
            CompletionStage::Approved,
            CompletionStage::ReleasedOrDelivered,
        ],
        None,
    );
    let risk_hash = seed_work(&admin, TENANT, PROJECT, SNAPSHOT, &risk_contract).await;
    let (art_id, _) = seed_implemented_and_verified(&admin, "work-risk", &risk_hash, &[]).await;
    seed_review_approval(
        &admin,
        "work-risk",
        &risk_hash,
        "rr-risk",
        "invalidated",
        "team_independent",
        "human_independent_review",
    )
    .await;
    admin
        .execute(
            "INSERT INTO awr_team.completion_receipts(
                tenant_id, project_id, id, work_id, scope_id, contract_hash,
                result_digest, dependency_binding_hash, evidence_bundle_hash, policy, approved_by_json
             ) VALUES ($1,$2,'rcpt-risk','work-risk','main',$3,repeat('a',64),repeat('b',64),repeat('c',64),'review','[]'::jsonb)",
            &[&TENANT, &PROJECT, &risk_hash],
        )
        .await
        .unwrap();
    admin
        .execute(
            "INSERT INTO awr_team.workstream_artifact_exports(
                tenant_id, project_id, id, provider_work_id, consumer_work_id, receipt_id,
                artifact_id, disclosure_sha256, manifest_json, proof_json, status,
                published_by_actor_id, published_by_client_id,
                revoked_by_actor_id, revoked_by_client_id, revoked_at
             ) VALUES ($1,$2,'exp-revoked','work-risk','work-checked','rcpt-risk',$3,
                       repeat('7',64),'{}'::jsonb,'{}'::jsonb,'revoked',$4,'cli-1',$4,'cli-1',clock_timestamp())",
            &[&TENANT, &PROJECT, &art_id, &ACTOR_OPS],
        )
        .await
        .unwrap();
    store
        .record_release(&RecordReleaseRequest {
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
            work_id: "work-risk".into(),
            completion_receipt_id: Some("rcpt-risk".into()),
            target_environment: "production".into(),
            recipient: None,
            release_version: "v1.0.0".into(),
            artifact_digest: "a".repeat(64),
            delivery_receipt_ref: "deploy://prod/risk".into(),
            post_release_check_status: PostReleaseCheckStatus::Passed,
            trust_level: ReleaseTrustLevel::AdapterObservation,
            automatically_verified: true,
            recorded_by_actor_id: "actor-sys".into(),
            reason: None,
        })
        .await
        .unwrap();
    let risk_proj = store
        .five_fact_projection(TENANT, PROJECT, "work-risk")
        .await
        .unwrap();
    assert!(risk_proj.post_delivery_risk.has_risk);
    assert_eq!(
        risk_proj.post_delivery_risk.revoked_export_ids,
        vec!["exp-revoked"]
    );
    assert_eq!(
        risk_proj.post_delivery_risk.invalidated_review_round_ids,
        vec!["rr-risk"]
    );
    assert_eq!(risk_proj.approved.status, ApprovedFactStatus::Invalidated);
    assert_eq!(risk_proj.released_or_delivered.history.len(), 1);
    assert!(!risk_proj.goal_closable);
}

#[tokio::test]
async fn durable_webhook_dedup_survives_store_reinstantiation_and_enforces_rls() {
    let (_guard, admin, db) = common::fresh_team_schema().await;
    seed_project(&admin, TENANT, PROJECT, SNAPSHOT).await;
    seed_project(&admin, "tenant-other", "proj-other", "snap-other").await;

    let app_cfg = common::with_app_role(&common::test_config(), &db);
    let store1 = DeliveryReleaseStore::from_config(app_cfg.clone());
    let digest = "d".repeat(64);

    assert_eq!(
        store1
            .record_webhook_receipt_dedup(TENANT, PROJECT, "github", "evt-42", "push", &digest)
            .await
            .unwrap(),
        WebhookDedupOutcome::Accepted
    );
    assert_eq!(
        store1
            .record_webhook_receipt_dedup(TENANT, PROJECT, "github", "evt-42", "push", &digest)
            .await
            .unwrap(),
        WebhookDedupOutcome::Duplicate
    );

    // Simulate full process restart / second coordinator instance with a brand-new store & pool.
    let store2 = DeliveryReleaseStore::from_config(app_cfg.clone());
    assert_eq!(
        store2
            .record_webhook_receipt_dedup(TENANT, PROJECT, "github", "evt-42", "push", &digest)
            .await
            .unwrap(),
        WebhookDedupOutcome::Duplicate
    );
    let receipt = store2
        .get_webhook_receipt(TENANT, PROJECT, "github", "evt-42")
        .await
        .unwrap()
        .expect("receipt must persist across store instances");
    assert!(!receipt.authoritative_fact);
    assert_eq!(receipt.delivery_digest, digest);

    // Different tenant/project can receive the same external event_id independently.
    assert_eq!(
        store2
            .record_webhook_receipt_dedup(
                "tenant-other",
                "proj-other",
                "github",
                "evt-42",
                "push",
                &digest,
            )
            .await
            .unwrap(),
        WebhookDedupOutcome::Accepted
    );

    // DB CHECK enforces authoritative_fact = FALSE unconditionally.
    assert!(
        admin
            .execute(
                "INSERT INTO awr_team.delivery_webhook_receipts(
                    tenant_id, project_id, provider, event_id, event_kind, delivery_digest, authoritative_fact
                 ) VALUES ($1,$2,'github','evt-forged','push',repeat('e',64),TRUE)",
                &[&TENANT, &PROJECT],
            )
            .await
            .is_err()
    );

    // RLS + FORCE RLS default-deny verification for awr_app without scope GUCs.
    for table in ["delivery_releases", "delivery_webhook_receipts"] {
        let rls = admin
            .query_one(
                "SELECT relrowsecurity, relforcerowsecurity FROM pg_class c
                 JOIN pg_namespace n ON n.oid = c.relnamespace
                 WHERE n.nspname = 'awr_team' AND c.relname = $1",
                &[&table],
            )
            .await
            .unwrap();
        assert!(rls.get::<_, bool>(0) && rls.get::<_, bool>(1));
    }
    let app = common::app_client(&db).await;
    assert_eq!(
        app.query_one(
            "SELECT count(*) FROM awr_team.delivery_webhook_receipts",
            &[]
        )
        .await
        .unwrap()
        .get::<_, i64>(0),
        0,
        "default-deny RLS must hide rows without scope GUCs"
    );
    assert_eq!(
        app.query_one("SELECT count(*) FROM awr_team.delivery_releases", &[])
            .await
            .unwrap()
            .get::<_, i64>(0),
        0,
        "default-deny RLS must hide delivery_releases rows without scope GUCs"
    );
}

#[tokio::test]
async fn migration_v75_registers_cleanly_and_is_idempotent() {
    let (_guard, admin, _db) = common::fresh_team_schema().await;
    migrate(&admin).await.unwrap();
    check_schema(&admin).await.unwrap();
    assert_eq!(
        admin
            .query_one("SELECT version FROM awr_team.schema_state", &[])
            .await
            .unwrap()
            .get::<_, i32>(0),
        EXPECTED_SCHEMA_VERSION
    );
}

async fn check_required_evidence(revoke: bool) {
    let (_g, admin, db) = common::fresh_team_schema().await;
    seed_project(&admin, TENANT, PROJECT, SNAPSHOT).await;
    let store =
        DeliveryReleaseStore::from_config(common::with_app_role(&common::test_config(), &db));
    let id = "work-evidence";
    let c = make_contract(
        id,
        vec!["ci.test".into(), "ci.export".into()],
        vec![CompletionStage::Verified],
        None,
    );
    let hash = seed_work(&admin, TENANT, PROJECT, SNAPSHOT, &c).await;
    let checks: &[&str] = if revoke {
        &["ci.test", "ci.export"]
    } else {
        &[]
    };
    let (_, evidence) = seed_implemented_and_verified(&admin, id, &hash, checks).await;
    if revoke {
        let before = store
            .five_fact_projection(TENANT, PROJECT, id)
            .await
            .unwrap();
        assert!(before.goal_closable);
        let changed=admin.execute("UPDATE awr_team.evidence SET status='revoked', revoked_at=clock_timestamp(),revoked_by_actor_id=$1,revoked_reason='invalid test environment' WHERE id=$2",&[&ACTOR_REV,&evidence]).await.unwrap();
        assert_eq!(changed, 1);
    }
    let after = store
        .five_fact_projection(TENANT, PROJECT, id)
        .await
        .unwrap();
    eprintln!(
        "required=2, provided={}, revoked={revoke}, verdict={:?} closable={}",
        checks.len(),
        after.verified.status,
        after.goal_closable
    );
    assert!(!after.goal_closable);
}
#[tokio::test]
async fn review_check_missing_required_checks() {
    check_required_evidence(false).await;
}
#[tokio::test]
async fn review_check_revoked_only_report() {
    check_required_evidence(true).await;
}

#[tokio::test]
async fn verification_missing_partial_failed_revoked_and_rerun_recovery() {
    let (_guard, admin, db) = common::fresh_team_schema().await;
    seed_project(&admin, TENANT, PROJECT, SNAPSHOT).await;
    let store =
        DeliveryReleaseStore::from_config(common::with_app_role(&common::test_config(), &db));

    // Helper to append an active evidence row bound to the same execution/artifact.
    async fn insert_evidence_row(
        admin: &Client,
        work_id: &str,
        ev_id: &str,
        exec_id: &str,
        art_id: &str,
        contract_hash: &str,
        output_digest: &str,
        payload: serde_json::Value,
    ) {
        let input_digest = "b".repeat(64);
        let ev_digest = canonical_evidence_digest(
            work_id,
            contract_hash,
            Some(&input_digest),
            Some(output_digest),
            Some(output_digest),
            &payload,
        );
        admin
            .execute(
                "INSERT INTO awr_team.evidence(
                    tenant_id, project_id, id, work_id, execution_id, artifact_id, contract_hash,
                    input_digest, output_digest, execution_result_digest, evidence_kind, trust_basis,
                    digest, payload_json, created_by
                 ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $9, 'report', 'trusted_executor', $10, $11, $12)",
                &[
                    &TENANT,
                    &PROJECT,
                    &ev_id,
                    &work_id,
                    &exec_id,
                    &art_id,
                    &contract_hash,
                    &input_digest,
                    &output_digest,
                    &ev_digest,
                    &payload,
                    &ACTOR_DEV,
                ],
            )
            .await
            .unwrap();
    }

    // 1. Missing 1 of 2 required checks -> Missing, goal_closable = false.
    let work_id = "work-verify-lifecycle";
    let contract = make_contract(
        work_id,
        vec!["ci.test".into(), "ci.export".into()],
        vec![CompletionStage::Implemented, CompletionStage::Verified],
        None,
    );
    let hash = seed_work(&admin, TENANT, PROJECT, SNAPSHOT, &contract).await;
    let (art_id, first_ev) =
        seed_implemented_and_verified(&admin, work_id, &hash, &["ci.test"]).await;
    let exec_id = format!("exec-{work_id}");
    let out_digest = sha256_hex(PKG_BYTES);

    let partial = store
        .five_fact_projection(TENANT, PROJECT, work_id)
        .await
        .unwrap();
    assert_eq!(partial.verified.status, VerifiedFactStatus::Missing);
    assert_eq!(partial.verified.missing_required_checks, vec!["ci.export"]);
    assert!(partial.verified.failed_checks.is_empty());
    assert!(!partial.goal_closable);

    // 2. Named failed check -> Failed, goal_closable = false.
    insert_evidence_row(
        &admin,
        work_id,
        "ev-verify-fail-1",
        &exec_id,
        &art_id,
        &hash,
        &out_digest,
        json!({ "passed": false, "check": "ci.export" }),
    )
    .await;
    let failed = store
        .five_fact_projection(TENANT, PROJECT, work_id)
        .await
        .unwrap();
    assert_eq!(failed.verified.status, VerifiedFactStatus::Failed);
    assert_eq!(failed.verified.failed_checks, vec!["ci.export"]);
    assert!(!failed.goal_closable);

    // 3. Fresh active re-run passes the failed check -> Satisfied, goal_closable = true.
    insert_evidence_row(
        &admin,
        work_id,
        "ev-verify-pass-2",
        &exec_id,
        &art_id,
        &hash,
        &out_digest,
        json!({ "passed": true, "verified_checks": ["ci.test", "ci.export"] }),
    )
    .await;
    let recovered_from_fail = store
        .five_fact_projection(TENANT, PROJECT, work_id)
        .await
        .unwrap();
    assert_eq!(
        recovered_from_fail.verified.status,
        VerifiedFactStatus::Satisfied
    );
    assert!(recovered_from_fail.verified.failed_checks.is_empty());
    assert!(
        recovered_from_fail
            .verified
            .missing_required_checks
            .is_empty()
    );
    assert!(recovered_from_fail.goal_closable);

    // 4. Revoking all passing evidence rows -> Revoked, revoked_evidence_ids populated, goal_closable = false.
    for ev in [first_ev.as_str(), "ev-verify-fail-1", "ev-verify-pass-2"] {
        admin
            .execute(
                "UPDATE awr_team.evidence
                 SET status = 'revoked', revoked_at = clock_timestamp(),
                     revoked_by_actor_id = $1, revoked_reason = 'ci runner compromised'
                 WHERE tenant_id = $2 AND project_id = $3 AND id = $4",
                &[&ACTOR_REV, &TENANT, &PROJECT, &ev],
            )
            .await
            .unwrap();
    }
    let revoked = store
        .five_fact_projection(TENANT, PROJECT, work_id)
        .await
        .unwrap();
    assert_eq!(revoked.verified.status, VerifiedFactStatus::Revoked);
    assert_eq!(
        revoked.verified.missing_required_checks,
        vec!["ci.test", "ci.export"]
    );
    assert_eq!(revoked.verified.revoked_evidence_ids.len(), 3);
    assert!(revoked.verified.runs.is_empty());
    assert!(!revoked.goal_closable);

    // 5. Fresh active re-run after revocation -> Satisfied & goal_closable = true under the same rule.
    insert_evidence_row(
        &admin,
        work_id,
        "ev-verify-rerun-3",
        &exec_id,
        &art_id,
        &hash,
        &out_digest,
        json!({ "passed": true, "verified_checks": ["ci.test", "ci.export"] }),
    )
    .await;
    let recovered_from_revoke = store
        .five_fact_projection(TENANT, PROJECT, work_id)
        .await
        .unwrap();
    assert_eq!(
        recovered_from_revoke.verified.status,
        VerifiedFactStatus::Satisfied
    );
    assert!(
        recovered_from_revoke
            .verified
            .missing_required_checks
            .is_empty()
    );
    assert!(recovered_from_revoke.verified.failed_checks.is_empty());
    assert!(recovered_from_revoke.goal_closable);

    // 6. Contract with no named required_checks still rejects revoked-only evidence and recovers on re-run.
    let unnamed_id = "work-unnamed-revoke";
    let unnamed_contract = make_contract(
        unnamed_id,
        vec![],
        vec![CompletionStage::Implemented, CompletionStage::Verified],
        None,
    );
    let unnamed_hash = seed_work(&admin, TENANT, PROJECT, SNAPSHOT, &unnamed_contract).await;
    let (unnamed_art, unnamed_ev) =
        seed_implemented_and_verified(&admin, unnamed_id, &unnamed_hash, &[]).await;
    assert!(
        store
            .five_fact_projection(TENANT, PROJECT, unnamed_id)
            .await
            .unwrap()
            .goal_closable
    );
    admin
        .execute(
            "UPDATE awr_team.evidence
             SET status = 'revoked', revoked_at = clock_timestamp(),
                 revoked_by_actor_id = $1, revoked_reason = 'stale snapshot'
             WHERE tenant_id = $2 AND project_id = $3 AND id = $4",
            &[&ACTOR_REV, &TENANT, &PROJECT, &unnamed_ev],
        )
        .await
        .unwrap();
    let unnamed_revoked = store
        .five_fact_projection(TENANT, PROJECT, unnamed_id)
        .await
        .unwrap();
    assert_eq!(unnamed_revoked.verified.status, VerifiedFactStatus::Revoked);
    assert_eq!(
        unnamed_revoked.verified.revoked_evidence_ids,
        vec![unnamed_ev]
    );
    assert!(!unnamed_revoked.goal_closable);

    insert_evidence_row(
        &admin,
        unnamed_id,
        "ev-unnamed-rerun",
        &format!("exec-{unnamed_id}"),
        &unnamed_art,
        &unnamed_hash,
        &out_digest,
        json!({ "passed": true }),
    )
    .await;
    let unnamed_recovered = store
        .five_fact_projection(TENANT, PROJECT, unnamed_id)
        .await
        .unwrap();
    assert_eq!(
        unnamed_recovered.verified.status,
        VerifiedFactStatus::Satisfied
    );
    assert!(unnamed_recovered.goal_closable);
}

#[tokio::test]
async fn verification_distinguishes_auxiliary_log_from_mismatched_deliverable_and_recovers_on_rerun()
 {
    let (_guard, admin, db) = common::fresh_team_schema().await;
    seed_project(&admin, TENANT, PROJECT, SNAPSHOT).await;
    let store =
        DeliveryReleaseStore::from_config(common::with_app_role(&common::test_config(), &db));

    let work_id = "work-aux-digest";
    let contract = make_contract(
        work_id,
        vec!["ci.test".into()],
        vec![CompletionStage::Implemented, CompletionStage::Verified],
        None,
    );
    let hash = seed_work(&admin, TENANT, PROJECT, SNAPSHOT, &contract).await;
    let current_digest = sha256_hex(PKG_BYTES);
    let other_digest = "9".repeat(64);
    let log_digest = sha256_hex(LOG_BYTES);
    let input_digest = "b".repeat(64);
    let exec_id = "exec-aux-1";

    admin
        .execute(
            "INSERT INTO awr_team.executions(
                tenant_id, project_id, id, work_id, fence, contract_hash,
                input_digest, executor_actor_id, state, result_digest
             ) VALUES ($1,$2,$3,$4,1,$5,$6,$7,'succeeded',$8)",
            &[
                &TENANT,
                &PROJECT,
                &exec_id,
                &work_id,
                &hash,
                &input_digest,
                &ACTOR_DEV,
                &current_digest,
            ],
        )
        .await
        .unwrap();
    admin
        .execute(
            "INSERT INTO awr_team.artifacts(
                tenant_id, project_id, id, object_key, sha256, byte_length, media_type, state, created_by, content
             ) VALUES ($1,$2,'art-aux-log','obj/ci.log',$3,$4,'text/plain','finalized',$5,$6)",
            &[
                &TENANT,
                &PROJECT,
                &log_digest,
                &(LOG_BYTES.len() as i64),
                &ACTOR_DEV,
                &LOG_BYTES,
            ],
        )
        .await
        .unwrap();

    // 1. Unattached report declaring a DIFFERENT deliverable `output_digest` -> Stale, never Satisfied.
    let p1 =
        json!({ "passed": true, "output_digest": other_digest, "verified_checks": ["ci.test"] });
    let d1 = canonical_evidence_digest(
        work_id,
        &hash,
        Some(&input_digest),
        None,
        Some(&other_digest),
        &p1,
    );
    admin
        .execute(
            "INSERT INTO awr_team.evidence(
                tenant_id, project_id, id, work_id, execution_id, artifact_id, contract_hash,
                input_digest, output_digest, execution_result_digest, evidence_kind, trust_basis,
                digest, payload_json, created_by
             ) VALUES ($1,$2,'ev-wrong-deliverable',$3,NULL,NULL,$4,$5,NULL,$6,'report','trusted_executor',
                       $7,$8,$9)",
            &[
                &TENANT,
                &PROJECT,
                &work_id,
                &hash,
                &input_digest,
                &other_digest,
                &d1,
                &p1,
                &ACTOR_DEV,
            ],
        )
        .await
        .unwrap();
    let stale_unattached = store
        .five_fact_projection(TENANT, PROJECT, work_id)
        .await
        .unwrap();
    assert_eq!(stale_unattached.verified.status, VerifiedFactStatus::Stale);
    assert!(!stale_unattached.goal_closable);

    // 2. Arbitrary auxiliary log attachment with no execution_id and no matching deliverable digest -> still Stale.
    let p2 = json!({ "passed": true, "verified_checks": ["ci.test"] });
    let d2 = canonical_evidence_digest(
        work_id,
        &hash,
        Some(&input_digest),
        Some(&log_digest),
        None,
        &p2,
    );
    admin
        .execute(
            "INSERT INTO awr_team.evidence(
                tenant_id, project_id, id, work_id, execution_id, artifact_id, contract_hash,
                input_digest, output_digest, execution_result_digest, evidence_kind, trust_basis,
                digest, payload_json, created_by
             ) VALUES ($1,$2,'ev-unlinked-log',$3,NULL,'art-aux-log',$4,$5,$6,NULL,'report','trusted_executor',
                       $7,$8,$9)",
            &[
                &TENANT,
                &PROJECT,
                &work_id,
                &hash,
                &input_digest,
                &log_digest,
                &d2,
                &p2,
                &ACTOR_DEV,
            ],
        )
        .await
        .unwrap();
    let stale_log = store
        .five_fact_projection(TENANT, PROJECT, work_id)
        .await
        .unwrap();
    assert_eq!(stale_log.verified.status, VerifiedFactStatus::Stale);
    assert!(!stale_log.goal_closable);

    // 3. Auxiliary log attachment paired with the MATCHING deliverable `execution_result_digest` -> Satisfied!
    let p3 =
        json!({ "passed": true, "output_digest": current_digest, "verified_checks": ["ci.test"] });
    let d3 = canonical_evidence_digest(
        work_id,
        &hash,
        Some(&input_digest),
        Some(&log_digest),
        Some(&current_digest),
        &p3,
    );
    admin
        .execute(
            "INSERT INTO awr_team.evidence(
                tenant_id, project_id, id, work_id, execution_id, artifact_id, contract_hash,
                input_digest, output_digest, execution_result_digest, evidence_kind, trust_basis,
                digest, payload_json, created_by
             ) VALUES ($1,$2,'ev-matched-with-log',$3,$4,'art-aux-log',$5,$6,$7,$8,'report','trusted_executor',
                       $9,$10,$11)",
            &[
                &TENANT,
                &PROJECT,
                &work_id,
                &exec_id,
                &hash,
                &input_digest,
                &log_digest,
                &current_digest,
                &d3,
                &p3,
                &ACTOR_DEV,
            ],
        )
        .await
        .unwrap();
    let recovered = store
        .five_fact_projection(TENANT, PROJECT, work_id)
        .await
        .unwrap();
    assert_eq!(recovered.verified.status, VerifiedFactStatus::Satisfied);
    assert!(recovered.goal_closable);
}

#[tokio::test]
async fn release_command_blocks_under_write_freeze_while_rollback_remains_available() {
    use awr_core::{Id, Workstream, WorkstreamCatalog, WorkstreamState};
    use awr_team::{SourceActivationPlan, WorkstreamBundle, WorkstreamContract};
    use awr_team_pg::{
        FreezeScopeKind, FreezeTriggerKind, IngestRequest, SourceFile, SourceStore,
        WorkstreamCommand, WorkstreamQuery, WorkstreamReadStore, WriteFreezeRequest,
        WriteFreezeStore, workstream_credential_hash,
    };

    let (_guard, admin, db) = common::fresh_team_schema().await;
    let token = "awr1.rel-admin.aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let hash = workstream_credential_hash(token).unwrap();
    admin
        .batch_execute(
            "INSERT INTO awr_team.tenants(id,name,status) VALUES('t-rel','Rel','active');
             INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status) VALUES
               ('t-rel','rel-admin','human','Admin','active'),
               ('t-rel','rel-rev','human','Reviewer','active');
             INSERT INTO awr_team.projects(tenant_id,id,key,mode,coordinator_epoch,status) VALUES
               ('t-rel','p-rel','p-rel','team','ep-rel','active');
             INSERT INTO awr_team.project_memberships(tenant_id,project_id,actor_id,role) VALUES
               ('t-rel','p-rel','rel-admin','admin'),
               ('t-rel','p-rel','rel-rev','reviewer');
             INSERT INTO awr_team.work_scopes(tenant_id,project_id,id,name,status) VALUES
               ('t-rel','p-rel','main','Main','active');",
        )
        .await
        .unwrap();
    admin
        .execute(
            "INSERT INTO awr_team.credentials(tenant_id,id,actor_id,client_id,secret_hash)
             VALUES('t-rel','rel-admin','rel-admin','cli-rel',$1)",
            &[&hash],
        )
        .await
        .unwrap();
    let contract = make_contract(
        "work-rel-freeze",
        vec![],
        vec![CompletionStage::ReleasedOrDelivered],
        None,
    );
    let bundle = WorkstreamBundle {
        codec: WorkstreamBundle::CODEC.into(),
        catalog: WorkstreamCatalog {
            version: 1,
            project_id: "p-rel".into(),
            legacy_default: None,
            workstreams: vec![Workstream {
                id: Id::from(1),
                project_id: "p-rel".into(),
                external_key: "main".into(),
                title: "main".into(),
                state: WorkstreamState::Active,
                authority_version: 1,
                goal_keys: vec!["main".into()],
                acceptance_contracts: vec![],
            }],
        },
        contracts: vec![WorkstreamContract {
            workstream_id: Id::from(1),
            contract,
        }],
    };
    let app_cfg = common::with_app_role(&common::test_config(), &db);
    let source = SourceStore::from_config(app_cfg.clone());
    let ingested = source
        .ingest(IngestRequest {
            tenant_id: "t-rel".into(),
            project_id: "p-rel".into(),
            actor_id: "rel-admin".into(),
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
            "t-rel",
            "p-rel",
            &ingested.proposal_id,
            "rel-rev",
            &ingested.manifest_digest,
        )
        .await
        .unwrap();
    source
        .activate_workstreams(
            "t-rel",
            "p-rel",
            "rel-admin",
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
    let ws_id = Id::from(1).to_string();
    admin
        .execute(
            "INSERT INTO awr_team.workstream_grants(tenant_id,project_id,actor_id,client_id,workstream_id,authority_version,can_read,can_write)
             VALUES('t-rel','p-rel','rel-admin','cli-rel',$1,1,true,true)",
            &[&ws_id],
        )
        .await
        .unwrap();
    admin
        .execute(
            "INSERT INTO awr_team.sessions(tenant_id,project_id,id,scope_id,work_id,actor_id,client_id,conversation_id,state,workstream_id,ownership_version)
             VALUES('t-rel','p-rel','sess-rel','main','work-rel-freeze','rel-admin','cli-rel','conv-rel','active',$1,1)",
            &[&ws_id],
        )
        .await
        .unwrap();

    let reads = WorkstreamReadStore::from_config(app_cfg.clone());
    let prepare_q: WorkstreamQuery = serde_json::from_value(json!({
        "protocol_version": 1,
        "op": "work.prepare",
        "work_id": "work-rel-freeze",
    }))
    .unwrap();
    let prep = reads
        .query("t-rel", "p-rel", token, prepare_q)
        .await
        .unwrap();
    let make_cmd = |req_id: &str, op: &str, args: serde_json::Value| -> WorkstreamCommand {
        serde_json::from_value(json!({
            "protocol_version": 1,
            "request_id": req_id,
            "op": op,
            "workstream_id": prep["workstream_id"],
            "work_id": "work-rel-freeze",
            "coordinator_epoch": prep["coordinator_epoch"],
            "expected_project_revision": prep["project_revision"],
            "expected_authority_version": prep["authority_version"],
            "expected_ownership_version": prep["data"]["ownership_version"],
            "expected_contract_hash": prep["data"]["contract_hash"],
            "args": args,
        }))
        .unwrap()
    };

    // 1. Record an initial release while unfrozen.
    let first_rel = reads
        .commands()
        .execute(
            "t-rel",
            "p-rel",
            token,
            make_cmd(
                "rel-cmd-1",
                "delivery.release.record",
                json!({
                    "session_id": "sess-rel",
                    "expected_session_version": "1",
                    "target_environment": "production",
                    "release_version": "v1.0.0",
                    "artifact_digest": "a".repeat(64),
                    "delivery_receipt_ref": "deploy://prod/v1.0.0",
                    "post_release_check_status": "passed",
                    "trust_level": "adapter_observation",
                    "automatically_verified": true,
                }),
            ),
        )
        .await
        .unwrap();
    let first_release_id = first_rel["receipt"]["data"]["release_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // 2. Activate a work-scoped write freeze.
    WriteFreezeStore::from_config(app_cfg.clone())
        .freeze(&WriteFreezeRequest {
            tenant_id: "t-rel".into(),
            project_id: "p-rel".into(),
            scope_kind: FreezeScopeKind::Work,
            target_id: "work-rel-freeze".into(),
            trigger_kind: FreezeTriggerKind::Manual,
            frozen_by_actor_id: "rel-admin".into(),
            reason: "Incident active".into(),
            release_condition: "Rollback verified".into(),
        })
        .await
        .unwrap();

    // 3. Forward release (`delivery.release.record`) MUST be blocked under freeze.
    let blocked = reads
        .commands()
        .execute(
            "t-rel",
            "p-rel",
            token,
            make_cmd(
                "rel-cmd-blocked",
                "delivery.release.record",
                json!({
                    "session_id": "sess-rel",
                    "expected_session_version": "1",
                    "target_environment": "production",
                    "release_version": "v1.1.0",
                    "artifact_digest": "b".repeat(64),
                    "delivery_receipt_ref": "deploy://prod/v1.1.0",
                    "post_release_check_status": "passed",
                    "trust_level": "adapter_observation",
                    "automatically_verified": true,
                }),
            ),
        )
        .await;
    assert!(
        matches!(blocked, Err(PgError::ProjectNotAvailable)),
        "delivery.release.record must be blocked under active freeze, got {blocked:?}"
    );

    // 4. Emergency rollback (`delivery.release.rollback`) remains allowed while frozen.
    let rb = reads
        .commands()
        .execute(
            "t-rel",
            "p-rel",
            token,
            make_cmd(
                "rel-cmd-rollback",
                "delivery.release.rollback",
                json!({
                    "session_id": "sess-rel",
                    "expected_session_version": "1",
                    "rollback_of_release_id": first_release_id,
                    "restored_release_version": "v0.9.9",
                    "restored_artifact_digest": "9".repeat(64),
                    "delivery_receipt_ref": "deploy://prod/rb-v0.9.9",
                    "post_release_check_status": "passed",
                    "trust_level": "adapter_observation",
                    "automatically_verified": true,
                    "reason": "Emergency incident mitigation during write freeze",
                }),
            ),
        )
        .await
        .unwrap();
    assert_eq!(rb["receipt"]["data"]["release_version"], "v0.9.9");
    assert_eq!(
        rb["receipt"]["data"]["rollback_of_release_id"],
        first_release_id
    );
}
