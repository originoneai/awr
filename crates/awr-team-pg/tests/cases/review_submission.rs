//! Synthetic authenticated PG regressions; no native business acceptance credit.
use super::*;
use awr_team::delivery::{
    ArtifactEntry, ArtifactManifest, DeliveryCandidate, FactSource, RevisionFormat,
    SOURCE_FETCH_REF_PATTERN,
};
use awr_team_pg::{
    ConfigureDeliveryConnector, DeliveryConnectorMapping, DeliveryReadSet, DeliverySourceLocator,
    DeliverySourceLocatorUpdate, DeliverySyncStore, PgResult, ReviewStore, SelectDeliveryCandidate,
};
use sha2::{Digest, Sha256};

#[path = "../fixtures/manifest_codec.rs"]
mod manifest_codec;

const CODE: &str = "export const filter = (records) => records.filter(x => x.open);\n";
const REPORT: &str = "The filter preserves input records. Two fixture tests passed.\n";

fn sha(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

fn read_set(p: &Value) -> DeliveryReadSet {
    serde_json::from_value(json!({"work_id":"a","workstream_id":p["workstream_id"],
        "coordinator_epoch":p["coordinator_epoch"],"source_snapshot_id":p["source_snapshot_id"],
        "authority_version":p["authority_version"],"ownership_version":p["data"]["ownership_version"],
        "contract_hash":p["data"]["contract_hash"]})).unwrap()
}

async fn connector(
    admin: &Client,
    db: &str,
    reads: &WorkstreamReadStore,
    request: &str,
    version: &str,
    enabled: bool,
) -> DeliverySyncStore {
    admin
        .batch_execute(
            "UPDATE awr_team.workstream_grants SET can_manage=true WHERE client_id='cli-a'",
        )
        .await
        .unwrap();
    let store = DeliverySyncStore::from_config(common::with_app_role(&common::test_config(), db));
    let p = prepare(reads, A, "a").await;
    store
        .configure_connector(
            TENANT,
            PROJECT,
            A,
            ConfigureDeliveryConnector {
                request_id: request.into(),
                read_set: read_set(&p),
                expected_connector_version: version.into(),
                mapping: DeliveryConnectorMapping {
                    connector_id: "shared-delivery".into(),
                    provider: "local_git".into(),
                    resource: "fixture://shared-repository".into(),
                    principal_actor_id: "runner".into(),
                    principal_client_id: "cli-runner".into(),
                    fact_source: FactSource::AdapterObservation,
                    enabled,
                    source_locator: Some(DeliverySourceLocatorUpdate::Set {
                        locator: DeliverySourceLocator {
                            contract: "awr-git-source-v1".into(),
                            url: "https://git.example.invalid/team/shared-repository.git".into(),
                        },
                    }),
                },
            },
        )
        .await
        .unwrap();
    store
}

async fn configure_source_locator(
    reads: &WorkstreamReadStore,
    request: &str,
    expected_version: &str,
    connector_id: &str,
    resource: &str,
    enabled: bool,
    source_locator: Option<DeliverySourceLocatorUpdate>,
) -> PgResult<Value> {
    let p = prepare(reads, A, "a").await;
    reads
        .commands()
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p,
                request,
                "delivery.connector.configure",
                json!({
                    "source_snapshot_id":p["source_snapshot_id"],
                    "expected_connector_version":expected_version,
                    "mapping":DeliveryConnectorMapping {
                    connector_id: connector_id.into(),
                    provider: "local_git".into(),
                    resource: resource.into(),
                    principal_actor_id: "runner".into(),
                    principal_client_id: "cli-runner".into(),
                    fact_source: FactSource::AdapterObservation,
                    enabled,
                    source_locator,
                }}),
            ),
        )
        .await
}

async fn claim(reads: &WorkstreamReadStore) -> Value {
    let p = prepare(reads, A, "a").await;
    reads
        .commands()
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p,
                "claim-submission",
                "task.claim_available",
                json!({"session_id":"session-a","expected_session_version":"1","ttl_seconds":3600,
            "expected_responsibility_version":p["data"]["responsibility"]["version"],
            "expected_work_version":p["data"]["runtime"]["work_version"].as_str().unwrap_or("0")}),
            ),
        )
        .await
        .unwrap()["receipt"]["data"]
        .clone()
}

async fn select(
    admin: &Client,
    reads: &WorkstreamReadStore,
    delivery: &DeliverySyncStore,
) -> SelectDeliveryCandidate {
    let manifest = ArtifactManifest {
        entries: vec![
            ArtifactEntry {
                artifact_id: "source-code".into(),
                sha256: sha(CODE),
                byte_length: CODE.len().to_string(),
                locator: "git-blob:src/filter.js".into(),
            },
            ArtifactEntry {
                artifact_id: "test-report".into(),
                sha256: sha(REPORT),
                byte_length: REPORT.len().to_string(),
                locator: "git-blob:reports/result.txt".into(),
            },
        ],
    };
    select_manifest(admin, reads, delivery, manifest).await
}

async fn select_manifest(
    admin: &Client,
    reads: &WorkstreamReadStore,
    delivery: &DeliverySyncStore,
    manifest: ArtifactManifest,
) -> SelectDeliveryCandidate {
    let claim = claim(reads).await;
    let p = prepare(reads, A, "a").await;
    let set = read_set(&p);
    let contract = current_contract(admin).await;
    let candidate: DeliveryCandidate = serde_json::from_value(json!({"binding":{
        "tenant_id":TENANT,"project_id":PROJECT,"scope_id":"main","workstream_id":set.workstream_id,
        "work_id":"a","candidate_id":"submission","candidate_version":"1","contract_hash":set.contract_hash,
        "manifest_digest":manifest.digest().unwrap(),"source_revision":{"resource":"fixture://shared-repository","format":"git_sha256","value":"a".repeat(64)},
        "required_checks":contract.verification_requirements,"target":{"resource":"fixture://shared-repository","reference":"main","precondition":{"kind":"missing"}}
    },"manifest":manifest})).unwrap();
    let request = SelectDeliveryCandidate {
        request_id: "select-submission".into(),
        read_set: set,
        expected_selected_digest: None,
        session_id: "session-a".into(),
        claim_id: claim["claim_id"].as_str().unwrap().into(),
        fence: claim["fence"].as_str().unwrap().into(),
        lease_version: claim["lease_version"].as_str().unwrap().into(),
        candidate,
    };
    delivery
        .select_candidate(TENANT, PROJECT, A, request.clone())
        .await
        .unwrap();
    request
}

async fn evidence(
    reads: &WorkstreamReadStore,
    key: &str,
    text: &str,
    candidate: Option<&str>,
) -> Value {
    let mut payload = json!({"passed":true,"output_digest":sha(text)});
    if let Some(value) = candidate {
        payload["delivery_candidate_digest"] = json!(value);
    }
    run(
        reads,
        A,
        key,
        "evidence.submit",
        json!({"session_id":"session-a","expected_session_version":"1",
        "dirty_tree":false,"artifact_text":text,"payload":payload}),
    )
    .await
}

async fn delivery_evidence(
    reads: &WorkstreamReadStore,
    key: &str,
    text: &str,
    digest: &str,
) -> Value {
    run(
        reads,
        A,
        key,
        "delivery.evidence.submit",
        json!({"session_id":"session-a","expected_session_version":"1",
        "dirty_tree":false,"artifact_text":text,
        "delivery_payload":{"delivery_candidate_digest":digest,"passed":true,"output_digest":sha(text)}}),
    )
    .await
}

fn opening(evidence: &Value) -> Value {
    json!({"session_id":"session-a","expected_session_version":"1","evidence_id":evidence["evidence_id"]})
}

async fn inspect_round(reads: &WorkstreamReadStore, round: &Value) -> Value {
    let mut q = query("review.inspect");
    q.work_id = Some("a".into());
    q.review_round_id = Some(round["round_id"].as_str().unwrap().into());
    reads
        .query(TENANT, PROJECT, REVIEWER_TOKEN, q)
        .await
        .unwrap()["data"]["review"]
        .clone()
}

fn decision(round: &Value, outcome: &str) -> Value {
    json!({"session_id":"session-reviewer","expected_session_version":"1",
        "round_id":round["round_id"],"decision":outcome,"reason":"Reviewed the exact submitted artifacts"})
}

async fn describe(reads: &WorkstreamReadStore, bearer: &str, work: &str) -> PgResult<Value> {
    let mut q = query("delivery.submission.describe");
    q.work_id = Some(work.into());
    reads.query(TENANT, PROJECT, bearer, q).await
}

async fn delivery_snapshot(admin: &Client) -> Value {
    admin.query_one("SELECT jsonb_build_object(
        'candidates',(SELECT jsonb_agg(to_jsonb(c) ORDER BY binding_digest) FROM awr_team.delivery_candidates c),
        'selections',(SELECT jsonb_agg(to_jsonb(s) ORDER BY work_id) FROM awr_team.delivery_selections s),
        'requests',(SELECT jsonb_agg(to_jsonb(r) ORDER BY request_id) FROM awr_team.delivery_sync_requests r))", &[])
        .await.unwrap().get(0)
}

#[tokio::test]
async fn discovered_submission_constructs_a_real_candidate_and_bound_readable_review() {
    let (_guard, admin, db, reads) = setup().await;
    seed_review_actors(&admin).await;
    connector(&admin, &db, &reads, "configure", "0", true).await;
    let before = rework_business_snapshot(&admin).await;
    let description = describe(&reads, A, "a").await.unwrap()["data"].clone();
    assert_eq!(rework_business_snapshot(&admin).await, before);
    assert_eq!(description["contract"], "awr-delivery-submission-v1");
    assert_eq!(description["stored_selection"], Value::Null);
    assert_eq!(description["execution_authorized"], false);
    assert_eq!(description["acceptance_ready"], false);
    assert!(serde_json::to_vec(&description).unwrap().len() < 16384);
    let schema = &description["command"]["args_schema"];
    assert_eq!(schema["additionalProperties"], false);
    assert!(schema["properties"].get("read_set").is_none());
    assert_eq!(
        schema["properties"]["candidate"]["properties"]["manifest"]["properties"]["entries"]["maxItems"],
        128
    );
    assert_eq!(
        schema["properties"]["candidate"]["properties"]["binding"]["properties"]["source_fetch_ref"]
            ["anyOf"][0]["pattern"],
        SOURCE_FETCH_REF_PATTERN
    );
    let resource = description["connectors"][0]["resource"].clone();
    let manifest = json!({"entries":[
        {"artifact_id":"source-code","sha256":sha(CODE),"byte_length":CODE.len().to_string(),"locator":"git-blob:src/filter.js"},
        {"artifact_id":"test-report","sha256":sha(REPORT),"byte_length":REPORT.len().to_string(),"locator":"git-blob:reports/result.txt"}]});
    let manifest_digest = manifest_codec::manifest_digest(&description, &manifest);
    let mut binding = description["binding_values"].clone();
    binding.as_object_mut().unwrap().extend(json!({
        "candidate_id":"described-submission","candidate_version":"1","manifest_digest":manifest_digest,
        "source_revision":{"resource":resource,"format":"git_sha256","value":"a".repeat(64)},
        "source_fetch_ref":"refs/heads/review/described-submission",
        "target":{"resource":resource,"reference":"refs/heads/main","precondition":{"kind":"missing"}}
    }).as_object().unwrap().clone());
    let candidate: DeliveryCandidate =
        serde_json::from_value(json!({"binding":binding,"manifest":manifest})).unwrap();
    assert!(candidate.binding.validate().is_ok());
    assert_eq!(candidate.manifest.digest().unwrap(), manifest_digest);
    let claim = claim(&reads).await;
    let p = prepare(&reads, A, "a").await;
    let mut args = json!({"source_snapshot_id":p["source_snapshot_id"],
        "session_id":"session-a","claim_id":claim["claim_id"],"fence":claim["fence"],
        "lease_version":claim["lease_version"],"expected_selected_digest":null,"candidate":candidate});
    let before = rework_business_snapshot(&admin).await;
    let delivery_before = delivery_snapshot(&admin).await;
    for incorrect in [
        // Reproduce the previously advertised preimage, without its outer envelope.
        manifest_codec::digest_json(
            &json!({"codec":"awr-delivery-manifest-v1","manifest":candidate.manifest}),
        ),
        "0".repeat(64),
    ] {
        let mut rejected = args.clone();
        rejected["candidate"]["binding"]["manifest_digest"] = json!(incorrect);
        let error = reads
            .commands()
            .execute(
                TENANT,
                PROJECT,
                A,
                command(
                    &p,
                    "select-described",
                    "delivery.candidate.select",
                    rejected,
                ),
            )
            .await
            .unwrap_err();
        assert!(error.is_manifest_digest_mismatch(), "{error:?}");
        assert_eq!(rework_business_snapshot(&admin).await, before);
        assert_eq!(delivery_snapshot(&admin).await, delivery_before);
    }
    for invalid_ref in [
        "refs/heads/review:described",
        "file:///private/repository",
        "refs/heads/$(touch-pwn)",
        "refs/heads/`touch-pwn`",
        "refs/heads/release;touch-pwn",
        "refs/heads/release'quote",
    ] {
        let mut rejected = args.clone();
        rejected["candidate"]["binding"]["source_fetch_ref"] = json!(invalid_ref);
        assert!(
            reads
                .commands()
                .execute(
                    TENANT,
                    PROJECT,
                    A,
                    command(
                        &p,
                        "select-described",
                        "delivery.candidate.select",
                        rejected,
                    ),
                )
                .await
                .is_err(),
            "accepted unsafe source fetch ref {invalid_ref:?}"
        );
        assert_eq!(rework_business_snapshot(&admin).await, before);
        assert_eq!(delivery_snapshot(&admin).await, delivery_before);
    }
    // A definite rejected input recorded no request; its corrected request can succeed.
    let selected = reads
        .commands()
        .execute(
            TENANT,
            PROJECT,
            A,
            command(
                &p,
                "select-described",
                description["command"]["op"].as_str().unwrap(),
                args.clone(),
            ),
        )
        .await
        .unwrap();
    let digest = selected["receipt"]["data"]["candidate_digest"]
        .as_str()
        .unwrap();
    assert_eq!(digest, candidate.binding.digest().unwrap());
    let state = describe(&reads, A, "a").await.unwrap()["data"].clone();
    assert_eq!(state["stored_selection"]["binding_digest"], digest);
    assert_eq!(state["stored_selection"]["current"], true);
    evidence(&reads, "described-code", CODE, Some(digest)).await;
    let report = evidence(&reads, "described-report", REPORT, Some(digest)).await;
    let round = run(
        &reads,
        A,
        "described-review",
        "delivery.submit_and_request_review",
        opening(&report),
    )
    .await;
    assert_eq!(round["state"], "open");
    let review = inspect_round(&reads, &round).await;
    assert_eq!(
        review["submission"]["source_navigation"]["source_fetch_ref"],
        "refs/heads/review/described-submission"
    );
    assert_eq!(
        review["submission"]["source_navigation"]["exact_revision"]["value"],
        "a".repeat(64)
    );
    assert_eq!(
        review["submission"]["source_navigation"]["source_fetch_ref_verified"],
        false
    );
    let navigation_note = review["submission"]["source_navigation"]["note"]
        .as_str()
        .unwrap();
    assert!(navigation_note.contains("ref can move or disappear"));
    assert!(navigation_note.contains("Invoke Git without a shell"));
    assert!(navigation_note.contains("pass source_fetch_ref as one argv value"));
    assert!(navigation_note.contains("verify the fetched commit equals exact_revision"));
    assert!(navigation_note.contains("never substitute the integration target.reference"));
    assert_eq!(
        review["submission"]["repository_verification_inferred"],
        false
    );
    let mut unauthorized = query("review.inspect");
    unauthorized.work_id = Some("a".into());
    unauthorized.review_round_id = Some(round["round_id"].as_str().unwrap().into());
    assert!(
        reads
            .query(TENANT, PROJECT, B, unauthorized.clone())
            .await
            .is_err()
    );
    assert!(
        reads
            .query(TENANT, PROJECT, NONE, unauthorized)
            .await
            .is_err()
    );
    // Discovery never admitted a command or broadened its current ownership checks.
    args["claim_id"] = json!("not-owned");
    let p = prepare(&reads, A, "a").await;
    assert!(
        reads
            .commands()
            .execute(
                TENANT,
                PROJECT,
                A,
                command(
                    &p,
                    "invalid-described-claim",
                    "delivery.candidate.select",
                    args
                )
            )
            .await
            .is_err()
    );
}

#[tokio::test]
async fn discovered_manifest_codec_preserves_utf8_empty_artifacts_and_array_order() {
    let (_guard, admin, _, reads) = setup().await;
    seed_review_actors(&admin).await;
    let description = describe(&reads, A, "a").await.unwrap()["data"].clone();
    let manifest = json!({"entries":[
        {"artifact_id":"empty","sha256":sha(""),"byte_length":"0","locator":"git-blob:empty.txt"},
        {"artifact_id":"结果","sha256":sha("客户 \"雪\"\\\n"),
            "byte_length":"客户 \"雪\"\\\n".len().to_string(),"locator":"artifact:结果-\"雪\"\\.txt"}]});
    let digest = manifest_codec::manifest_digest(&description, &manifest);
    let domain: ArtifactManifest = serde_json::from_value(manifest.clone()).unwrap();
    assert_eq!(domain.digest().unwrap(), digest);
    // Start from a different raw JSON key order, including nested entry objects.
    let mut reordered = manifest.clone();
    for entry in reordered["entries"].as_array_mut().unwrap() {
        let fields = entry.as_object().unwrap();
        let reversed = fields
            .iter()
            .rev()
            .map(|(key, value)| format!("{}:{}", serde_json::to_string(key).unwrap(), value))
            .collect::<Vec<_>>()
            .join(",");
        *entry = serde_json::from_str(&format!("{{{reversed}}}")).unwrap();
    }
    assert_eq!(
        manifest_codec::manifest_digest(&description, &reordered),
        digest
    );
    reordered["entries"].as_array_mut().unwrap().reverse();
    assert_ne!(
        manifest_codec::manifest_digest(&description, &reordered),
        digest
    );
    let mut binding = description["binding_values"].clone();
    binding.as_object_mut().unwrap().extend(json!({
        "candidate_id":"utf8-empty","candidate_version":"1","manifest_digest":digest,
        "source_revision":null,"target":{"resource":"fixture://artifacts","precondition":{"kind":"missing"}}
    }).as_object().unwrap().clone());
    let claim = claim(&reads).await;
    let p = prepare(&reads, A, "a").await;
    let selected = reads.commands().execute(TENANT, PROJECT, A,
        command(&p, "select-utf8", "delivery.candidate.select", json!({
            "source_snapshot_id":p["source_snapshot_id"],"session_id":"session-a",
            "claim_id":claim["claim_id"],"fence":claim["fence"],"lease_version":claim["lease_version"],
            "candidate":{"binding":binding,"manifest":manifest}}))).await.unwrap();
    assert_eq!(selected["receipt"]["data"]["state"], "selected");
}

#[tokio::test]
async fn submission_discovery_is_lazy_read_only_scoped_bounded_and_provider_neutral() {
    let (_guard, admin, db, reads) = setup().await;
    seed_review_actors(&admin).await;
    let before = rework_business_snapshot(&admin).await;
    let state = describe(&reads, A, "a").await.unwrap()["data"].clone();
    assert_eq!(state["connectors"], json!([]));
    assert_eq!(state["stored_selection"], Value::Null);
    assert!(state.get("local_git").is_none());
    assert!(
        state["material_inputs"]["target"]
            .as_str()
            .unwrap()
            .contains("never mean missing")
    );
    assert_eq!(rework_business_snapshot(&admin).await, before);
    let mut q = query("delivery.neutral.inspect");
    q.work_id = Some("a".into());
    let ordinary = reads.query(TENANT, PROJECT, A, q).await.unwrap();
    assert_eq!(ordinary["data"]["submission"]["delivery_required"], false);
    assert_eq!(
        ordinary["data"]["submission"]["guidance"]["action"]["op"],
        "delivery.neutral.inspect"
    );
    for (bearer, work) in [(B, "a"), (NONE, "a"), (A, "b-private"), (A, "missing")] {
        assert!(matches!(
            describe(&reads, bearer, work).await,
            Err(PgError::Forbidden)
        ));
    }
    let delivery = connector(&admin, &db, &reads, "configure", "0", true).await;
    let selection = select(&admin, &reads, &delivery).await;
    let before = rework_business_snapshot(&admin).await;
    let state = describe(&reads, A, "a").await.unwrap()["data"].clone();
    assert!(state.get("local_git").is_some());
    let mut q = query("delivery.neutral.inspect");
    q.work_id = Some("a".into());
    let ordinary = reads.query(TENANT, PROJECT, A, q).await.unwrap();
    for forbidden in [
        "cli-runner",
        "principal_actor_id",
        "repository-workers.toml",
        "args_schema",
    ] {
        // Private identities/configurations and the full contract are not eager.
        assert!(!ordinary.to_string().contains(forbidden));
    }
    assert_eq!(
        ordinary["data"]["submission"]["describe_query"],
        json!({"protocol_version":1,"op":"delivery.submission.describe","work_id":"a"})
    );
    assert_eq!(
        ordinary["data"]["submission"]["guidance"]["action"]["op"],
        "delivery.neutral.inspect"
    );
    let mut q = query("delivery.submission.describe");
    q.work_id = Some("a".into());
    q.max_context_bytes = Some(64);
    assert!(matches!(
        reads.query(TENANT, PROJECT, A, q).await,
        Err(PgError::ResponseTooLarge)
    ));
    assert_eq!(rework_business_snapshot(&admin).await, before);
    connector(&admin, &db, &reads, "disable", "1", false).await;
    let state = describe(&reads, A, "a").await.unwrap()["data"].clone();
    assert_eq!(state["connectors"][0]["enabled"], false);
    assert!(state.get("local_git").is_none());
    // Make the selection stale without rewriting it; current binding values must differ.
    admin
        .execute(
            "UPDATE awr_team.work_contracts SET contract_hash=$1 WHERE work_id='a'",
            &[&"f".repeat(64)],
        )
        .await
        .unwrap();
    let state = describe(&reads, A, "a").await.unwrap()["data"].clone();
    assert_eq!(state["binding_values"]["contract_hash"], "f".repeat(64));
    assert_eq!(state["stored_selection"]["current"], false);
    assert_eq!(
        state["stored_selection"]["binding_digest"],
        selection.candidate.binding.digest().unwrap()
    );
    assert!(state.get("candidate").is_none());
}

#[tokio::test]
async fn selected_delivery_distinguishes_binding_from_configured_repository_integration() {
    async fn observed(reads: &WorkstreamReadStore) -> Value {
        let mut q = query("work.observe");
        q.work_id = Some("a".into());
        q.session_id = Some("session-a".into());
        reads.query(TENANT, PROJECT, A, q).await.unwrap()
    }

    let (_guard, admin, db, reads) = setup().await;
    seed_review_actors(&admin).await;
    let mut contract = current_contract(&admin).await;
    contract.verification_requirements = vec!["local_git.manifest".into()];
    put_contract(&admin, &contract).await;
    let delivery =
        DeliverySyncStore::from_config(common::with_app_role(&common::test_config(), &db));
    let initial = observed(&reads).await;
    assert_eq!(initial["data"]["collaboration"]["delivery_required"], false);

    select(&admin, &reads, &delivery).await;
    let missing = observed(&reads).await;
    assert_eq!(missing["data"]["collaboration"]["delivery_required"], true);
    assert_eq!(
        missing["data"]["collaboration"]["integration_required"],
        false
    );
    assert_eq!(
        missing["data"]["collaboration"]["delivery_channel"]["registered_for_candidate"],
        false
    );
    assert_ne!(
        missing["data"]["guidance"]["code"],
        "delivery_configuration"
    );
    let mut inspection = query("delivery.neutral.inspect");
    inspection.work_id = Some("a".into());
    let inspection = reads.query(TENANT, PROJECT, A, inspection).await.unwrap();
    assert_eq!(
        missing["data"]["collaboration"]["delivery_required"],
        inspection["data"]["submission"]["delivery_required"]
    );

    connector(&admin, &db, &reads, "register-channel", "0", true).await;
    let registered = observed(&reads).await;
    assert_eq!(
        registered["data"]["collaboration"]["delivery_channel"]["registered_for_candidate"],
        true
    );
    assert_ne!(
        registered["data"]["guidance"]["code"],
        "delivery_configuration"
    );

    connector(&admin, &db, &reads, "disable-channel", "1", false).await;
    let disabled = observed(&reads).await;
    assert_eq!(disabled["data"]["collaboration"]["delivery_required"], true);
    assert_eq!(
        disabled["data"]["guidance"]["code"],
        "delivery_configuration"
    );

    configure_source_locator(
        &reads,
        "register-other-resource",
        "0",
        "other-resource-channel",
        "fixture://other-repository",
        true,
        None,
    )
    .await
    .unwrap();
    let unrelated = observed(&reads).await;
    assert_eq!(
        unrelated["data"]["collaboration"]["delivery_channel"]["registered_for_candidate"],
        false
    );

    connector(&admin, &db, &reads, "restore-channel", "2", true).await;
    let restored = observed(&reads).await;
    assert_eq!(
        restored["data"]["collaboration"]["delivery_channel"]["registered_for_candidate"],
        true
    );
    admin
        .batch_execute("UPDATE awr_team.delivery_connectors SET coordinator_epoch='old-epoch' WHERE id='shared-delivery'")
        .await
        .unwrap();
    let old_epoch = observed(&reads).await;
    assert_eq!(
        old_epoch["data"]["guidance"]["code"],
        "delivery_configuration"
    );
}

#[tokio::test]
async fn submission_description_never_reads_artifact_evidence_review_or_fact_history() {
    let (_guard, admin, db, reads) = setup().await;
    seed_review_actors(&admin).await;
    let delivery = connector(&admin, &db, &reads, "configure", "0", true).await;
    select(&admin, &reads, &delivery).await;
    let before = describe(&reads, A, "a").await.unwrap()["data"].clone();
    // Scoped to this disposable fixture database; ordinary inspection still requires
    // its normal table access. Description must use only current submission metadata.
    admin
        .batch_execute(
            "REVOKE SELECT ON awr_team.artifacts, awr_team.evidence,
        awr_team.review_rounds, awr_team.delivery_facts, awr_team.delivery_inbox FROM awr_app",
        )
        .await
        .unwrap();
    assert_eq!(describe(&reads, A, "a").await.unwrap()["data"], before);
    let mut q = query("delivery.neutral.inspect");
    q.work_id = Some("a".into());
    assert!(reads.query(TENANT, PROJECT, A, q).await.is_err());
}

#[tokio::test]
async fn configured_and_disabled_delivery_refuse_report_only_review_atomically() {
    let (_guard, admin, db, reads) = setup().await;
    seed_review_actors(&admin).await;
    connector(&admin, &db, &reads, "configure", "0", true).await;
    let report = evidence(&reads, "report-only", REPORT, None).await;
    for (i, op) in ["review.open", "delivery.submit_and_request_review"]
        .into_iter()
        .enumerate()
    {
        let before = rework_business_snapshot(&admin).await;
        let err = run_err(&reads, A, &format!("missing-{i}"), op, opening(&report)).await;
        assert!(err.is_review_submission_incomplete());
        assert_eq!(err.review_submission_reason(), Some("candidate_missing"));
        assert_eq!(rework_business_snapshot(&admin).await, before);
    }
    connector(&admin, &db, &reads, "disable", "1", false).await;
    let err = run_err(&reads, A, "disabled-open", "review.open", opening(&report)).await;
    assert!(err.is_review_submission_incomplete());
    assert_eq!(err.review_submission_reason(), Some("candidate_missing"));
    let mut q = query("delivery.neutral.inspect");
    q.work_id = Some("a".into());
    let state = reads.query(TENANT, PROJECT, A, q).await.unwrap()["data"].clone();
    assert_eq!(state["submission"]["delivery_required"], true);
    assert_eq!(state["submission"]["reason"], "candidate_missing");
    assert_eq!(
        state["submission"]["candidate_context"]["contract_hash"],
        report["contract_hash"]
    );
    assert_eq!(
        state["submission"]["guidance"]["action"]["op"],
        "delivery.submission.describe"
    );
    assert_eq!(state["submission"]["guidance"]["action"]["work_id"], "a");
    assert_eq!(
        state["submission"]["describe_query"],
        json!({"protocol_version":1,"op":"delivery.submission.describe","work_id":"a"})
    );
    assert_eq!(state["acceptance_ready"], false);
}

#[tokio::test]
async fn review_needs_every_bound_manifest_artifact_and_returns_exact_authorized_queries() {
    let (_guard, admin, db, reads) = setup().await;
    seed_review_actors(&admin).await;
    let delivery = connector(&admin, &db, &reads, "configure", "0", true).await;
    let selection = select(&admin, &reads, &delivery).await;
    let binding = selection.candidate.binding.digest().unwrap();
    let report = evidence(&reads, "report", REPORT, Some(&binding)).await;
    let before = rework_business_snapshot(&admin).await;
    let missing = run_err(&reads, A, "missing-file", "review.open", opening(&report)).await;
    assert_eq!(
        missing.review_submission_reason(),
        Some("manifest_content_unavailable")
    );
    assert_eq!(rework_business_snapshot(&admin).await, before);
    evidence(&reads, "wrong-source-binding", CODE, Some(&"f".repeat(64))).await;
    let err = run_err(&reads, A, "missing-code", "review.open", opening(&report)).await;
    assert!(err.is_review_submission_incomplete());
    // The manifest artifact exists but is not bound to the selected candidate,
    // so its content cannot be established as readable for this submission.
    assert_eq!(
        err.review_submission_reason(),
        Some("manifest_content_unavailable")
    );
    evidence(&reads, "code", CODE, Some(&binding)).await;
    let round = run(
        &reads,
        A,
        "open",
        "delivery.submit_and_request_review",
        opening(&report),
    )
    .await;
    let before = rework_business_snapshot(&admin).await;
    let review = inspect_round(&reads, &round).await;
    let submission = &review["submission"];
    assert_eq!(submission["inspectable"], true);
    assert_eq!(submission["candidate_current"], true);
    assert_eq!(submission["candidate_digest"], binding);
    assert_eq!(
        submission["source_revision"],
        serde_json::to_value(&selection.candidate.binding.source_revision).unwrap()
    );
    assert_eq!(submission["repository_verification_inferred"], false);
    assert_eq!(submission["source_navigation"]["available"], true);
    assert_eq!(
        submission["source_navigation"]["url"],
        "https://git.example.invalid/team/shared-repository.git"
    );
    assert_eq!(
        submission["source_navigation"]["exact_revision"],
        submission["source_revision"]
    );
    assert_eq!(submission["source_navigation"]["connector_version"], "1");
    assert!(
        submission["source_navigation"]
            .get("source_fetch_ref")
            .is_none()
    );
    assert_eq!(
        submission["source_navigation"]["awr_checkout_verified"],
        false
    );
    assert!(
        submission["source_navigation"]["note"]
            .as_str()
            .unwrap()
            .contains("server support for fetching an unadvertised SHA")
    );
    assert_eq!(submission["artifacts"].as_array().unwrap().len(), 2);
    let action = &submission["guidance"]["action"];
    assert_eq!(action["op"], action["query"]["op"]);
    let note = action["note"].as_str().unwrap();
    assert!(note.contains("not proof of complete source or code/verification"));
    assert!(
        note.contains(
            "this round's submission.source_revision needs an authorized-channel immutability + candidate-binding check"
        )
    );
    assert!(note.contains("else version unverified"));
    assert!(note.contains(
        "The independent reviewer then records the decision with review.decide (approve or reject, with a reason that states what was verified and what could not be"
    ));
    assert!(note.contains(
        "To check the source, read what the delivery service observed in delivery.neutral.inspect (the candidate, its adapter-observed facts and required checks)"
    ));
    assert!(note.contains("on governed work a rejection also needs a blocking finding"));
    assert!(
        note.contains("a limit to state in that reason, not a reason to withhold the decision")
    );
    assert!(note.contains("approval does not integrate or deliver anything"));
    assert!(note.contains("(delivery.integration.prepare, then delivery.finalize)"));
    assert!(!note.contains("the revision is immutable"));
    assert!(
        note.contains("If segment_query exists, join contiguous pages; verify full length/sha256")
    );
    for (reference, expected) in submission["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .zip([CODE, REPORT])
    {
        let q: awr_team_pg::WorkstreamQuery =
            serde_json::from_value(reference["query"].clone()).unwrap();
        let content = reads
            .query(TENANT, PROJECT, REVIEWER_TOKEN, q.clone())
            .await
            .unwrap();
        assert_eq!(content["data"]["text"], expected);
        assert_eq!(content["data"]["path_bypass"], false);
        assert!(reads.query(TENANT, PROJECT, NONE, q.clone()).await.is_err());
        assert!(reads.query(TENANT, PROJECT, B, q).await.is_err());
    }
    assert_eq!(rework_business_snapshot(&admin).await, before);
    let serialized = submission.to_string();
    assert!(!serialized.contains(CODE.trim()));
    assert!(!serialized.contains("git-blob:"));
    let approved = run(
        &reads,
        REVIEWER_TOKEN,
        "approve",
        "review.decide",
        decision(&round, "approve"),
    )
    .await;
    assert_eq!(approved["state"], "approved");
    assert_eq!(approved["task_complete"], false);
    // The decision step belongs to the reviewer of an open round: the same note reaches authors,
    // supervisors and deliverers through the neutral inspection, and a decided round has nothing
    // left to decide. Both keep the original cautions.
    let mut neutral = query("delivery.neutral.inspect");
    neutral.work_id = Some("a".into());
    let neutral = reads.query(TENANT, PROJECT, A, neutral).await.unwrap();
    let neutral_note = neutral["data"]["submission"]["guidance"]["action"]["note"]
        .as_str()
        .unwrap();
    assert!(neutral_note.contains("authorized-channel immutability + candidate-binding check"));
    assert!(!neutral_note.contains("review.decide"));
    let decided = inspect_round(&reads, &round).await;
    let decided_note = decided["submission"]["guidance"]["action"]["note"]
        .as_str()
        .unwrap();
    assert!(decided_note.contains("authorized-channel immutability + candidate-binding check"));
    assert!(!decided_note.contains("review.decide"));
    let mut limited = query("review.inspect");
    limited.work_id = Some("a".into());
    limited.review_round_id = Some(round["round_id"].as_str().unwrap().into());
    limited.max_context_bytes = Some(64);
    assert!(matches!(
        reads.query(TENANT, PROJECT, REVIEWER_TOKEN, limited).await,
        Err(PgError::ResponseTooLarge)
    ));
}

#[tokio::test]
async fn review_without_source_revision_requires_a_verifiable_binding_instead_of_guessing() {
    let (_guard, admin, db, reads) = setup().await;
    seed_review_actors(&admin).await;
    let delivery = connector(&admin, &db, &reads, "configure", "0", true).await;
    let mut selection = select(&admin, &reads, &delivery).await;
    let original = selection.candidate.binding.digest().unwrap();
    selection.request_id = "select-without-source-revision".into();
    selection.expected_selected_digest = Some(original);
    selection.candidate.binding.candidate_version = "2".into();
    selection.candidate.binding.source_revision = None;
    selection.read_set = read_set(&prepare(&reads, A, "a").await);
    let binding = selection.candidate.binding.digest().unwrap();
    delivery
        .select_candidate(TENANT, PROJECT, A, selection)
        .await
        .unwrap();
    evidence(&reads, "code", CODE, Some(&binding)).await;
    let report = evidence(&reads, "report", REPORT, Some(&binding)).await;
    let round = run(&reads, A, "open", "review.open", opening(&report)).await;
    let review = inspect_round(&reads, &round).await;
    let submission = &review["submission"];
    assert_eq!(submission["candidate_current"], true);
    assert_eq!(submission["source_revision"], Value::Null);
    assert_eq!(
        submission["source_navigation"]["reason"],
        "source_revision_missing"
    );
    let note = submission["guidance"]["action"]["note"].as_str().unwrap();
    assert!(note.contains("Extra content lacks submission.source_revision: do not guess"));
    assert!(note.contains(
        "The independent reviewer then records the decision with review.decide (approve or reject, with a reason that states what was verified and what could not be"
    ));
    assert!(note.contains(
        "A candidate without a source revision cannot be integrated (delivery.integration.prepare refuses it)"
    ));
    assert!(note.contains("approval does not integrate or deliver anything"));
    assert!(!note.contains("a limit to state in that reason"));
    assert!(
        note.contains("an authorized, verifiable binding shows immutability + candidate binding")
    );
    assert!(note.contains("version is unverified"));
    assert!(!note.contains("use this round's submission.source_revision"));
    assert!(!submission.to_string().contains("git-blob:"));
}

#[tokio::test]
async fn review_source_navigation_is_managed_versioned_exact_and_fail_closed() {
    let (_guard, admin, db, reads) = setup().await;
    seed_review_actors(&admin).await;
    let delivery = connector(&admin, &db, &reads, "configure", "0", true).await;
    let selection = select(&admin, &reads, &delivery).await;
    let binding = selection.candidate.binding.digest().unwrap();
    evidence(&reads, "code", CODE, Some(&binding)).await;
    let report = evidence(&reads, "report", REPORT, Some(&binding)).await;
    let round = run(&reads, A, "open", "review.open", opening(&report)).await;

    let exact = inspect_round(&reads, &round).await;
    assert_eq!(exact["submission"]["source_navigation"]["available"], true);
    assert_eq!(
        exact["submission"]["source_navigation"]["exact_revision"],
        serde_json::to_value(&selection.candidate.binding.source_revision).unwrap()
    );

    // A second current connector for the same resource is not guessed.
    configure_source_locator(
        &reads,
        "configure-ambiguous",
        "0",
        "second-delivery",
        "fixture://shared-repository",
        true,
        Some(DeliverySourceLocatorUpdate::Set {
            locator: DeliverySourceLocator {
                contract: "awr-git-source-v1".into(),
                url: "https://git.example.invalid/team/second.git".into(),
            },
        }),
    )
    .await
    .unwrap();
    let ambiguous = inspect_round(&reads, &round).await;
    assert_eq!(
        ambiguous["submission"]["source_navigation"]["reason"],
        "connector_ambiguous"
    );
    assert!(
        ambiguous["submission"]["source_navigation"]
            .get("url")
            .is_none()
    );
    configure_source_locator(
        &reads,
        "disable-ambiguous",
        "1",
        "second-delivery",
        "fixture://shared-repository",
        false,
        None,
    )
    .await
    .unwrap();

    // Existing clients can omit the new field. The request succeeds but an old
    // locator cannot silently follow the new connector version.
    configure_source_locator(
        &reads,
        "legacy-update",
        "1",
        "shared-delivery",
        "fixture://shared-repository",
        true,
        None,
    )
    .await
    .unwrap();
    let stale = inspect_round(&reads, &round).await;
    assert_eq!(
        stale["submission"]["source_navigation"]["reason"],
        "source_locator_stale"
    );

    configure_source_locator(
        &reads,
        "set-ssh",
        "2",
        "shared-delivery",
        "fixture://shared-repository",
        true,
        Some(DeliverySourceLocatorUpdate::Set {
            locator: DeliverySourceLocator {
                contract: "awr-git-source-v1".into(),
                url: "ssh://git@git.example.invalid/team/shared-repository.git".into(),
            },
        }),
    )
    .await
    .unwrap();
    let ssh = inspect_round(&reads, &round).await;
    assert_eq!(ssh["submission"]["source_navigation"]["available"], true);
    assert_eq!(
        ssh["submission"]["source_navigation"]["connector_version"],
        "3"
    );
    assert_eq!(
        ssh["submission"]["source_navigation"]["url"],
        "ssh://git@git.example.invalid/team/shared-repository.git"
    );

    // URL validation refuses credentials, local schemes, unsafe suffixes and
    // personal SSH usernames without changing the current version.
    for (index, url) in [
        "https://token@git.example.invalid/team/repository.git",
        "https://git.example.invalid/team/repository.git?token=secret",
        "https://git.example.invalid/team/repository.git#moving-ref",
        "ssh://git:secret@git.example.invalid/team/repository.git",
        "ssh://alice@git.example.invalid/team/repository.git",
        "https://git.example.invalid/team/repository.git ",
        "https://git.example.invalid/team\\repository.git",
        "https://git.example.invalid/team/repository.git\n",
        "ssh://git@git.example.invalid/team/repository.git ",
        "ssh://git@git.example.invalid/team\\repository.git",
        "file:///srv/private/repository.git",
        "http://git.example.invalid/team/repository.git",
    ]
    .into_iter()
    .enumerate()
    {
        assert!(
            configure_source_locator(
                &reads,
                &format!("invalid-url-{index}"),
                "3",
                "shared-delivery",
                "fixture://shared-repository",
                true,
                Some(DeliverySourceLocatorUpdate::Set {
                    locator: DeliverySourceLocator {
                        contract: "awr-git-source-v1".into(),
                        url: url.into(),
                    },
                }),
            )
            .await
            .is_err()
        );
    }
    assert_eq!(
        inspect_round(&reads, &round).await["submission"]["source_navigation"]["connector_version"],
        "3"
    );

    configure_source_locator(
        &reads,
        "clear-locator",
        "3",
        "shared-delivery",
        "fixture://shared-repository",
        true,
        Some(DeliverySourceLocatorUpdate::Clear),
    )
    .await
    .unwrap();
    let cleared = inspect_round(&reads, &round).await;
    assert_eq!(
        cleared["submission"]["source_navigation"]["reason"],
        "source_locator_not_configured"
    );
    assert!(
        cleared["submission"]["source_navigation"]
            .get("url")
            .is_none()
    );
    // The state a local Git project is in: a Git revision, no source locator. The reviewer is told
    // to decide and to state what could not be verified, not to wait for a check it cannot run.
    let cleared_note = cleared["submission"]["guidance"]["action"]["note"]
        .as_str()
        .unwrap();
    assert!(cleared_note.contains("authorized-channel immutability + candidate-binding check"));
    assert!(
        cleared_note
            .contains("a limit to state in that reason, not a reason to withhold the decision")
    );
    let approved_without_locator = run(
        &reads,
        REVIEWER_TOKEN,
        "approve-without-locator",
        "review.decide",
        decision(&round, "approve"),
    )
    .await;
    assert_eq!(approved_without_locator["state"], "approved");

    let mut unauthorized = query("review.inspect");
    unauthorized.work_id = Some("a".into());
    unauthorized.review_round_id = Some(round["round_id"].as_str().unwrap().into());
    assert!(
        reads
            .query(TENANT, PROJECT, B, unauthorized.clone())
            .await
            .is_err()
    );
    assert!(
        reads
            .query(TENANT, PROJECT, NONE, unauthorized)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn review_source_navigation_refuses_candidate_connector_resource_mismatch() {
    let (_guard, admin, db, reads) = setup().await;
    seed_review_actors(&admin).await;
    let delivery = connector(&admin, &db, &reads, "configure", "0", true).await;
    let mut selection = select(&admin, &reads, &delivery).await;
    let original = selection.candidate.binding.digest().unwrap();
    selection.request_id = "select-resource-mismatch".into();
    selection.expected_selected_digest = Some(original);
    selection.candidate.binding.candidate_version = "2".into();
    selection
        .candidate
        .binding
        .source_revision
        .as_mut()
        .unwrap()
        .resource = "fixture://different-repository".into();
    selection.read_set = read_set(&prepare(&reads, A, "a").await);
    let binding = selection.candidate.binding.digest().unwrap();
    delivery
        .select_candidate(TENANT, PROJECT, A, selection)
        .await
        .unwrap();
    evidence(&reads, "code", CODE, Some(&binding)).await;
    let report = evidence(&reads, "report", REPORT, Some(&binding)).await;
    let round = run(&reads, A, "open", "review.open", opening(&report)).await;
    let review = inspect_round(&reads, &round).await;
    assert_eq!(review["submission"]["candidate_current"], true);
    assert_eq!(review["submission"]["inspectable"], true);
    assert_eq!(
        review["submission"]["source_navigation"]["reason"],
        "connector_resource_mismatch"
    );
    assert!(
        review["submission"]["source_navigation"]
            .get("url")
            .is_none()
    );
}

#[tokio::test]
async fn opaque_artifact_revision_still_requires_immutability_and_candidate_binding_checks() {
    let (_guard, admin, db, reads) = setup().await;
    seed_review_actors(&admin).await;
    let delivery = connector(&admin, &db, &reads, "configure", "0", true).await;
    let mut selection = select(&admin, &reads, &delivery).await;
    let original = selection.candidate.binding.digest().unwrap();
    selection.request_id = "select-opaque-artifact-revision".into();
    selection.expected_selected_digest = Some(original);
    selection.candidate.binding.candidate_version = "2".into();
    let revision = selection
        .candidate
        .binding
        .source_revision
        .as_mut()
        .unwrap();
    revision.format = RevisionFormat::Artifact;
    revision.value = "opaque-release-42".into();
    selection.read_set = read_set(&prepare(&reads, A, "a").await);
    let binding = selection.candidate.binding.digest().unwrap();
    delivery
        .select_candidate(TENANT, PROJECT, A, selection)
        .await
        .unwrap();
    evidence(&reads, "code", CODE, Some(&binding)).await;
    let report = evidence(&reads, "report", REPORT, Some(&binding)).await;
    let round = run(&reads, A, "open", "review.open", opening(&report)).await;
    let review = inspect_round(&reads, &round).await;
    let submission = &review["submission"];
    assert_eq!(submission["source_revision"]["format"], "artifact");
    assert_eq!(submission["source_revision"]["value"], "opaque-release-42");
    assert_eq!(
        submission["source_navigation"]["reason"],
        "source_revision_unsupported"
    );
    let note = submission["guidance"]["action"]["note"].as_str().unwrap();
    assert!(note.contains("authorized-channel immutability + candidate-binding check"));
    assert!(note.contains("else version unverified"));
    assert!(note.contains(
        "The independent reviewer then records the decision with review.decide (approve or reject, with a reason that states what was verified and what could not be"
    ));
    assert!(note.contains(
        "To check the source, read what the delivery service observed in delivery.neutral.inspect (the candidate, its adapter-observed facts and required checks)"
    ));
    assert!(note.contains("on governed work a rejection also needs a blocking finding"));
    assert!(
        note.contains("a limit to state in that reason, not a reason to withhold the decision")
    );
    assert!(note.contains("approval does not integrate or deliver anything"));
    assert!(note.contains("(delivery.integration.prepare, then delivery.finalize)"));
    assert!(!note.contains("the revision is immutable"));
    assert!(!submission.to_string().contains("git-blob:"));
}

#[tokio::test]
async fn standalone_primary_report_keeps_exact_readable_code_manifest() {
    let (_guard, admin, db, reads) = setup().await;
    seed_review_actors(&admin).await;
    let delivery = connector(&admin, &db, &reads, "configure", "0", true).await;
    let mut selection = select_manifest(
        &admin,
        &reads,
        &delivery,
        ArtifactManifest {
            entries: vec![ArtifactEntry {
                artifact_id: "source-code".into(),
                sha256: sha(CODE),
                byte_length: CODE.len().to_string(),
                locator: "git-blob:src/filter.js".into(),
            }],
        },
    )
    .await;
    let binding = selection.candidate.binding.digest().unwrap();
    let report = evidence(&reads, "report", REPORT, Some(&binding)).await;
    evidence(&reads, "wrong-code", CODE, Some(&"f".repeat(64))).await;
    let before = rework_business_snapshot(&admin).await;
    assert!(
        run_err(&reads, A, "missing-code", "review.open", opening(&report))
            .await
            .is_review_submission_incomplete()
    );
    assert_eq!(rework_business_snapshot(&admin).await, before);
    evidence(&reads, "code", CODE, Some(&binding)).await;
    let round = run(&reads, A, "open", "review.open", opening(&report)).await;
    let review = inspect_round(&reads, &round).await;
    let submission = &review["submission"];
    assert_eq!(submission["inspectable"], true);
    assert_eq!(submission["candidate_current"], true);
    let artifacts = submission["artifacts"].as_array().unwrap();
    assert_eq!(artifacts.len(), 2);
    assert_eq!(artifacts[0]["manifest_artifact_id"], Value::Null);
    assert_eq!(artifacts[0]["primary_evidence"], true);
    assert_eq!(artifacts[0]["query"]["artifact_id"], report["artifact_id"]);
    assert_eq!(artifacts[1]["manifest_artifact_id"], "source-code");
    for (reference, expected) in artifacts.iter().zip([REPORT, CODE]) {
        let q: awr_team_pg::WorkstreamQuery =
            serde_json::from_value(reference["query"].clone()).unwrap();
        let content = reads
            .query(TENANT, PROJECT, REVIEWER_TOKEN, q.clone())
            .await
            .unwrap();
        assert_eq!(content["data"]["text"], expected);
        assert!(reads.query(TENANT, PROJECT, B, q).await.is_err());
    }
    // Another identical report must not replace the exact originally submitted ID.
    evidence(&reads, "duplicate-report", REPORT, Some(&binding)).await;
    admin
        .execute(
            "UPDATE awr_team.artifacts SET content=$2 WHERE id=$1",
            &[
                &report["artifact_id"].as_str().unwrap(),
                &b"changed report".to_vec(),
            ],
        )
        .await
        .unwrap();
    let before = rework_business_snapshot(&admin).await;
    assert!(
        run_err(&reads, A, "corrupt-open", "review.open", opening(&report))
            .await
            .is_review_submission_incomplete()
    );
    assert!(
        run_err(
            &reads,
            REVIEWER_TOKEN,
            "corrupt-approve",
            "review.decide",
            decision(&round, "approve")
        )
        .await
        .is_review_submission_incomplete()
    );
    let review = inspect_round(&reads, &round).await;
    assert_eq!(review["submission"]["inspectable"], false);
    assert_eq!(review["submission"]["artifacts"], json!([]));
    assert_eq!(rework_business_snapshot(&admin).await, before);
    admin
        .execute(
            "UPDATE awr_team.artifacts SET content=$2 WHERE id=$1",
            &[
                &report["artifact_id"].as_str().unwrap(),
                &REPORT.as_bytes().to_vec(),
            ],
        )
        .await
        .unwrap();
    let approved = run(
        &reads,
        REVIEWER_TOKEN,
        "approve",
        "review.decide",
        decision(&round, "approve"),
    )
    .await;
    assert_eq!(approved["state"], "approved");
    assert_eq!(approved["task_complete"], false);
    selection.request_id = "select-replacement".into();
    selection.expected_selected_digest = Some(binding.clone());
    selection.candidate.binding.candidate_version = "2".into();
    selection.read_set = read_set(&prepare(&reads, A, "a").await);
    delivery
        .select_candidate(TENANT, PROJECT, A, selection)
        .await
        .unwrap();
    let historical = inspect_round(&reads, &round).await;
    assert_eq!(historical["submission"]["candidate_digest"], binding);
    assert_eq!(historical["submission"]["inspectable"], true);
    assert_eq!(historical["submission"]["candidate_current"], false);
    assert!(
        run_err(&reads, A, "stale-open", "review.open", opening(&report))
            .await
            .is_review_submission_incomplete()
    );
}

#[tokio::test]
async fn original_large_stored_text_and_binary_have_readable_bounded_authorized_selectors() {
    use awr_team_pg::WorkstreamQuery;
    for length in [
        WorkstreamQuery::MAX_ARTIFACT_BYTES,
        WorkstreamQuery::MAX_ARTIFACT_BYTES + 1,
    ] {
        let (_guard, admin, db, reads) = setup().await;
        seed_review_actors(&admin).await;
        let delivery = connector(&admin, &db, &reads, "configure", "0", true).await;
        let mut text = "é".repeat(length / 2);
        if length % 2 != 0 {
            text.push('x');
        }
        let binary = vec![0xff; length];
        let escaped = "\u{0001}".repeat(length);
        let digest = |bytes: &[u8]| format!("{:x}", Sha256::digest(bytes));
        let contents = [
            text.as_bytes(),
            escaped.as_bytes(),
            binary.as_slice(),
            REPORT.as_bytes(),
        ];
        let manifest = ArtifactManifest {
            entries: contents
                .iter()
                .enumerate()
                .map(|(i, bytes)| ArtifactEntry {
                    artifact_id: format!("stored-{i}"),
                    sha256: digest(bytes),
                    byte_length: bytes.len().to_string(),
                    locator: format!("fixture://stored-{i}"),
                })
                .collect(),
        };
        let selection = select_manifest(&admin, &reads, &delivery, manifest).await;
        let binding = selection.candidate.binding.digest().unwrap();
        // Seed historical evidence through its real legacy store while scopes
        // are disabled, then restore scoped mode before any review or read.
        // Legacy writes remain forbidden when enabled. The authenticated 64 KiB
        // command envelope is unchanged; this is not an MCP upload test.
        admin
            .batch_execute("UPDATE awr_team.workstream_modes SET enabled=false")
            .await
            .unwrap();
        let legacy = ReviewStore::from_config(common::with_app_role(&common::test_config(), &db));
        for bytes in &contents[..3] {
            legacy.record_evidence(TENANT, PROJECT, "agent", "a",
                &selection.candidate.binding.contract_hash, None,
                &json!({"passed":true,"output_digest":digest(bytes),"delivery_candidate_digest":binding}),
                Some(bytes), None, false, None).await.unwrap();
        }
        admin
            .batch_execute("UPDATE awr_team.workstream_modes SET enabled=true")
            .await
            .unwrap();
        assert!(matches!(
            legacy
                .record_evidence(
                    TENANT,
                    PROJECT,
                    "agent",
                    "a",
                    &selection.candidate.binding.contract_hash,
                    None,
                    &json!({}),
                    Some(b"legacy"),
                    None,
                    false,
                    None
                )
                .await,
            Err(PgError::Unsupported(_))
        ));
        let report = evidence(&reads, "report", REPORT, Some(&binding)).await;
        if length > WorkstreamQuery::MAX_ARTIFACT_BYTES {
            let before = rework_business_snapshot(&admin).await;
            assert!(
                run_err(&reads, A, "oversized-open", "review.open", opening(&report))
                    .await
                    .is_review_submission_incomplete()
            );
            assert_eq!(rework_business_snapshot(&admin).await, before);
            continue;
        }
        let round = run(&reads, A, "open", "review.open", opening(&report)).await;
        let before = rework_business_snapshot(&admin).await;
        let review = inspect_round(&reads, &round).await;
        assert_eq!(review["submission"]["inspectable"], true);
        assert!(review["submission"].to_string().len() < 6000);
        let references = review["submission"]["artifacts"].as_array().unwrap();
        for (i, reference) in references.iter().enumerate() {
            let q: WorkstreamQuery = serde_json::from_value(reference["query"].clone()).unwrap();
            assert_eq!(q.max_context_bytes, (i < 3).then_some(length));
            q.validate().unwrap();
            let data = reads
                .query(TENANT, PROJECT, REVIEWER_TOKEN, q.clone())
                .await
                .unwrap()["data"]
                .clone();
            assert_eq!(data["sha256"], digest(contents[i]));
            assert_eq!(data["byte_length"], contents[i].len());
            if i == 2 {
                assert!(data["text"].is_null());
                assert!(
                    data["content_base64"].as_str() == Some(base64_for_binary(&binary).as_str())
                );
            } else {
                assert!(data["text"].as_str() == Some(std::str::from_utf8(contents[i]).unwrap()));
            }
            for token in [B, NONE] {
                assert!(
                    reads
                        .query(TENANT, PROJECT, token, q.clone())
                        .await
                        .is_err()
                );
            }
            let mut wrong_digest = q.clone();
            wrong_digest.expected_sha256 = Some("0".repeat(64));
            assert!(matches!(
                reads
                    .query(TENANT, PROJECT, REVIEWER_TOKEN, wrong_digest)
                    .await,
                Err(PgError::SnapshotDrift(_))
            ));
            if i < 3 {
                let mut default = q.clone();
                default.max_context_bytes = None;
                assert!(matches!(
                    reads.query(TENANT, PROJECT, REVIEWER_TOKEN, default).await,
                    Err(PgError::ContextIncomplete)
                ));
                let mut insufficient = q;
                insufficient.max_context_bytes = Some(length - 1);
                assert!(matches!(
                    reads
                        .query(TENANT, PROJECT, REVIEWER_TOKEN, insufficient)
                        .await,
                    Err(PgError::ContextIncomplete)
                ));
            }
        }
        assert_eq!(rework_business_snapshot(&admin).await, before);
    }
}

fn base64_for_binary(bytes: &[u8]) -> String {
    // This fixture is all 0xff; remainder bytes have deterministic padding.
    assert!(bytes.iter().all(|b| *b == 0xff));
    let mut value = "////".repeat(bytes.len() / 3);
    value.push_str(match bytes.len() % 3 {
        1 => "/w==",
        2 => "//8=",
        _ => "",
    });
    value
}

#[tokio::test]
async fn changed_selection_preserves_original_review_content_but_blocks_approval_and_allows_return()
{
    let (_guard, admin, db, reads) = setup().await;
    seed_review_actors(&admin).await;
    let delivery = connector(&admin, &db, &reads, "configure", "0", true).await;
    let mut selection = select(&admin, &reads, &delivery).await;
    let original = selection.candidate.binding.digest().unwrap();
    evidence(&reads, "code", CODE, Some(&original)).await;
    let report = evidence(&reads, "report", REPORT, Some(&original)).await;
    let round = run(&reads, A, "open", "review.open", opening(&report)).await;
    selection.request_id = "select-new".into();
    selection.expected_selected_digest = Some(original.clone());
    selection.candidate.binding.candidate_version = "2".into();
    selection
        .candidate
        .binding
        .source_revision
        .as_mut()
        .unwrap()
        .value = "b".repeat(64);
    selection.read_set = read_set(&prepare(&reads, A, "a").await);
    delivery
        .select_candidate(TENANT, PROJECT, A, selection)
        .await
        .unwrap();
    let review = inspect_round(&reads, &round).await;
    assert_eq!(review["submission"]["candidate_digest"], original);
    assert_eq!(
        review["submission"]["source_revision"]["value"],
        "a".repeat(64)
    );
    assert_eq!(review["submission"]["inspectable"], true);
    assert_eq!(review["submission"]["candidate_current"], false);
    assert_eq!(
        review["submission"]["source_navigation"]["reason"],
        "candidate_stale"
    );
    assert_eq!(
        review["submission"]["guidance"]["action"]["op"],
        "delivery.neutral.inspect"
    );
    assert!(
        review["submission"]["guidance"]["action"]
            .get("query")
            .is_none()
    );
    assert!(
        !review["submission"]["guidance"]
            .to_string()
            .contains("review.decide")
    );
    let before = rework_business_snapshot(&admin).await;
    assert!(
        run_err(
            &reads,
            REVIEWER_TOKEN,
            "stale-approve",
            "review.decide",
            decision(&round, "approve")
        )
        .await
        .is_review_submission_incomplete()
    );
    assert_eq!(rework_business_snapshot(&admin).await, before);
    let returned = run(
        &reads,
        REVIEWER_TOKEN,
        "return",
        "review.decide",
        decision(&round, "reject"),
    )
    .await;
    assert_eq!(returned["state"], "rejected");
}

#[tokio::test]
async fn evidence_inspection_checks_the_requested_report_even_when_a_newer_one_is_current() {
    let (_guard, admin, db, reads) = setup().await;
    seed_review_actors(&admin).await;
    let delivery = connector(&admin, &db, &reads, "configure", "0", true).await;
    let mut selection = select(&admin, &reads, &delivery).await;
    let original = selection.candidate.binding.digest().unwrap();
    evidence(&reads, "original-code", CODE, Some(&original)).await;
    let old = evidence(&reads, "original-report", REPORT, Some(&original)).await;
    selection.request_id = "replace".into();
    selection.expected_selected_digest = Some(original);
    selection.candidate.binding.candidate_version = "2".into();
    selection.read_set = read_set(&prepare(&reads, A, "a").await);
    let current = selection.candidate.binding.digest().unwrap();
    delivery
        .select_candidate(TENANT, PROJECT, A, selection)
        .await
        .unwrap();
    evidence(&reads, "new-code", CODE, Some(&current)).await;
    let latest = evidence(&reads, "new-report", REPORT, Some(&current)).await;
    let before = rework_business_snapshot(&admin).await;
    for (report, is_current) in [(&old, false), (&latest, true)] {
        let mut q = query("evidence.inspect");
        q.work_id = Some("a".into());
        q.evidence_id = Some(report["evidence_id"].as_str().unwrap().into());
        let inspection = reads.query(TENANT, PROJECT, A, q).await.unwrap();
        let evidence = &inspection["data"]["evidence"];
        assert_eq!(evidence["evidence_id"], report["evidence_id"]);
        assert_eq!(
            evidence["submission"],
            json!({"candidate_current": is_current, "inspectable": true})
        );
    }
    assert_eq!(rework_business_snapshot(&admin).await, before);
}

#[tokio::test]
async fn persisted_content_drift_cannot_open_or_approve_a_neutral_review() {
    let (_guard, admin, db, reads) = setup().await;
    seed_review_actors(&admin).await;
    let delivery = connector(&admin, &db, &reads, "configure", "0", true).await;
    let selection = select(&admin, &reads, &delivery).await;
    let binding = selection.candidate.binding.digest().unwrap();
    let code = evidence(&reads, "code", CODE, Some(&binding)).await;
    let report = evidence(&reads, "report", REPORT, Some(&binding)).await;
    let round = run(&reads, A, "open", "review.open", opening(&report)).await;
    let corrupt = b"unavailable-content-sentinel".to_vec();
    admin
        .execute(
            "UPDATE awr_team.artifacts SET content=$2 WHERE id=$1",
            &[&code["artifact_id"].as_str().unwrap(), &corrupt],
        )
        .await
        .unwrap();
    let before = rework_business_snapshot(&admin).await;
    assert!(
        run_err(&reads, A, "corrupt-open", "review.open", opening(&report))
            .await
            .is_review_submission_incomplete()
    );
    assert!(
        run_err(
            &reads,
            REVIEWER_TOKEN,
            "corrupt-approve",
            "review.decide",
            decision(&round, "approve")
        )
        .await
        .is_review_submission_incomplete()
    );
    let review = inspect_round(&reads, &round).await;
    assert_eq!(review["submission"]["inspectable"], false);
    assert_eq!(
        review["submission"]["reason"],
        "manifest_content_unavailable"
    );
    assert_eq!(review["submission"]["artifacts"], json!([]));
    assert!(!review.to_string().contains("unavailable-content-sentinel"));
    assert_eq!(rework_business_snapshot(&admin).await, before);
}

#[tokio::test]
async fn legacy_artifact_review_without_neutral_delivery_keeps_its_existing_policy() {
    let (_guard, admin, _db, reads) = setup().await;
    seed_review_actors(&admin).await;
    let report = evidence(&reads, "legacy-report", REPORT, None).await;
    let round = run(&reads, A, "legacy-open", "review.open", opening(&report)).await;
    // Even an identical later attachment cannot replace the reviewed evidence.
    let later = evidence(&reads, "later-report", REPORT, None).await;
    let review = inspect_round(&reads, &round).await;
    let submission = &review["submission"];
    assert_eq!(submission["delivery_required"], false);
    assert_eq!(submission["reason"], "legacy_evidence_review");
    assert_eq!(submission["candidate_current"], false);
    assert_eq!(submission["repository_verification_inferred"], false);
    assert_eq!(submission["artifacts"].as_array().unwrap().len(), 1);
    let primary = &submission["artifacts"][0];
    assert_eq!(primary["primary_evidence"], true);
    assert!(primary["manifest_artifact_id"].is_null());
    assert_eq!(primary["query"]["artifact_id"], report["artifact_id"]);
    assert_eq!(
        primary["query"]["expected_sha256"],
        report["artifact_digest"]
    );
    assert!(!review.to_string().contains(REPORT.trim()));
    assert!(
        !review
            .to_string()
            .contains(later["artifact_id"].as_str().unwrap())
    );
    let q: awr_team_pg::WorkstreamQuery = serde_json::from_value(primary["query"].clone()).unwrap();
    let read = reads
        .query(TENANT, PROJECT, REVIEWER_TOKEN, q.clone())
        .await
        .unwrap();
    assert_eq!(read["data"]["text"], REPORT);
    assert!(reads.query(TENANT, PROJECT, B, q).await.is_err());
    let approved = run(
        &reads,
        REVIEWER_TOKEN,
        "legacy-approve",
        "review.decide",
        decision(&round, "approve"),
    )
    .await;
    assert_eq!(approved["state"], "approved");
    assert_eq!(approved["task_complete"], false);
}

#[tokio::test]
async fn workspace_review_reads_large_primary_by_digest_and_withholds_drift_or_revocation() {
    let (_guard, admin, _, reads) = setup().await;
    seed_review_actors(&admin).await;
    let bytes = vec![0xff; 2049];
    let digest = hex_encode(&Sha256::digest(&bytes));
    let args = json!({
        "session_id":"session-a","expected_session_version":"1","dirty_tree":false,
        "artifact_hex":hex_encode(&bytes),"payload":{"passed":true,"output_digest":digest}
    });
    let primary = run(&reads, A, "primary", "evidence.submit", args.clone()).await;
    let round = run(&reads, A, "open", "review.open", opening(&primary)).await;
    run(&reads, A, "same-content", "evidence.submit", args).await;
    let review = inspect_round(&reads, &round).await;
    let submission = &review["submission"];
    let part = &submission["artifacts"][0]["segment_query"];
    assert_eq!(part["op"], "artifact.segment");
    assert_eq!(part["expected_sha256"], digest);
    assert_eq!(part["artifact_id"], primary["artifact_id"]);
    assert_eq!(submission["guidance"]["action"]["query"], *part);
    let first = reads
        .query(
            TENANT,
            PROJECT,
            REVIEWER_TOKEN,
            serde_json::from_value(part.clone()).unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(first["data"]["range"]["end_exclusive"], 2048);
    let last = reads
        .query(
            TENANT,
            PROJECT,
            REVIEWER_TOKEN,
            serde_json::from_value(first["data"]["next_query"].clone()).unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(last["data"]["end_of_artifact"], true);
    assert_eq!(last["data"]["range"]["start"], 2048);
    assert_eq!(last["data"]["content_base64"], "/w==");

    // Same length, wrong content. No replacement by equal digest or recency.
    let id = primary["artifact_id"].as_str().unwrap();
    let mut corrupt = bytes.clone();
    corrupt[0] = 0;
    for (content, count) in [(corrupt, 0), (bytes, 1)] {
        admin
            .execute(
                "UPDATE awr_team.artifacts SET content=$2 WHERE id=$1",
                &[&id, &content],
            )
            .await
            .unwrap();
        let reviewed = inspect_round(&reads, &round).await;
        assert_eq!(
            reviewed["submission"]["artifacts"]
                .as_array()
                .unwrap()
                .len(),
            count
        );
    }
    admin
        .execute(
            "UPDATE awr_team.evidence SET status='revoked',revoked_at=clock_timestamp(),
         revoked_by_actor_id='runner',revoked_reason='withdrawn' WHERE id=$1",
            &[&primary["evidence_id"].as_str().unwrap()],
        )
        .await
        .unwrap();
    let withdrawn = inspect_round(&reads, &round).await;
    assert_eq!(withdrawn["submission"]["artifacts"], json!([]));
    assert!(!withdrawn.to_string().contains(id));
}

#[tokio::test]
async fn settled_producer_gets_submission_guidance_without_hiding_wait_or_recovery() {
    use awr_team::{ExecutionSettlementMode, ExecutionSettlementPolicy};
    let (_guard, admin, db, reads) = setup().await;
    seed_review_actors(&admin).await;
    let mut contract = current_contract(&admin).await;
    contract.codec = WorkContract::CODEC_V3.into();
    contract.completion_policy = ExecutionSettlementPolicy::COMPLETION_POLICY.into();
    contract.execution_settlement = Some(ExecutionSettlementPolicy {
        mode: ExecutionSettlementMode::IndependentWorkspaceV2,
        workspace_id: "submission-workspace".into(),
    });
    put_contract(&admin, &contract).await;
    connector(&admin, &db, &reads, "configure", "0", true).await;
    let claim = claim(&reads).await;
    let execution = run(
        &reads,
        A,
        "prepare",
        "execution.prepare",
        json!({
            "session_id":"session-a","expected_session_version":"1",
            "claim_id":claim["claim_id"],"expected_fence":claim["fence"],
            "expected_lease_version":claim["lease_version"],
            "expected_work_version":prepare(&reads,A,"a").await["data"]["runtime"]["work_version"],
            "input_digest":INPUT,"declared_scope":["src"]
        }),
    )
    .await;
    let started = run(&reads, A, "start", "execution.start", json!({
        "session_id":"session-a","expected_session_version":"1",
        "execution_id":execution["execution_id"],"expected_execution_version":execution["execution_version"],
        "claim_id":claim["claim_id"],"expected_fence":claim["fence"],
        "expected_lease_version":claim["lease_version"],
        "expected_work_version":prepare(&reads,A,"a").await["data"]["runtime"]["work_version"],
        "execution_mode":"caller_managed"
    })).await;
    run(&reads, A, "report", "execution.report", json!({
        "session_id":"session-a","expected_session_version":"1",
        "execution_id":execution["execution_id"],"expected_execution_version":started["execution_version"],
        "outcome":"succeeded","output_digest":sha(REPORT),"observed_paths":["src/filter.js"],
        "note":"Stopped the admitted independent workspace after producing the fixture result.",
        "workspace_settlement":{"workspace_id":"submission-workspace","input_digest":INPUT,
            "environment_digest":"c".repeat(64),"claim_id":claim["claim_id"],
            "expected_fence":claim["fence"],"expected_lease_version":claim["lease_version"],
            "executor_stopped":true,"no_external_effects":true}
    })).await;
    let mut q = query("work.observe");
    q.work_id = Some("a".into());
    q.session_id = Some("session-a".into());
    let before = rework_business_snapshot(&admin).await;
    let observed = reads.query(TENANT, PROJECT, A, q.clone()).await.unwrap();
    assert_eq!(observed["data"]["guidance"]["code"], "submission");
    assert_eq!(
        observed["data"]["guidance"]["action"]["op"],
        "delivery.neutral.inspect"
    );
    let inbox = reads
        .query(TENANT, PROJECT, A, query("work.inbox"))
        .await
        .unwrap();
    let item = inbox["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["work_id"] == "a")
        .unwrap();
    assert_eq!(item["guidance"]["code"], "submission");
    assert_eq!(rework_business_snapshot(&admin).await, before);
    admin
        .batch_execute(
            "UPDATE awr_team.claims SET expires_at=clock_timestamp()-interval '1 second'",
        )
        .await
        .unwrap();
    assert_eq!(
        reads.query(TENANT, PROJECT, A, q.clone()).await.unwrap()["data"]["guidance"]["code"],
        "submission"
    );
    let p = prepare(&reads, A, "a").await;
    run(&reads, A, "wait", "session.checkpoint", json!({
        "session_id":"session-a","expected_session_version":"1","context_hash":p["data"]["context_hash"],
        "next_action":"Await product decision","open_loops":[],
        "progress":{"phase":"blocked","summary":"Waiting for product clarification","blockers":["Product decision"]}
    })).await;
    assert_eq!(
        reads.query(TENANT, PROJECT, A, q.clone()).await.unwrap()["data"]["guidance"]["code"],
        "blocked"
    );
    admin
        .batch_execute("UPDATE awr_team.work_runtime SET recovery_blocked=true WHERE work_id='a'")
        .await
        .unwrap();
    let protected = reads.query(TENANT, PROJECT, A, q).await.unwrap();
    assert_eq!(
        protected["data"]["guidance"]["action"]["op"],
        "work.recovery"
    );
    assert_ne!(protected["data"]["guidance"]["code"], "submission");
}

#[tokio::test]
async fn typed_delivery_evidence_binds_selection_to_a_readable_review() {
    let (_guard, admin, db, reads) = setup().await;
    seed_review_actors(&admin).await;
    let delivery = connector(&admin, &db, &reads, "configure", "0", true).await;
    let selection = select(&admin, &reads, &delivery).await;
    let binding = selection.candidate.binding.digest().unwrap();
    // Discovery and neutral inspection name the typed entry and its binding
    // argument exactly; an agent never has to guess the payload shape.
    let description = describe(&reads, A, "a").await.unwrap()["data"].clone();
    assert_eq!(
        description["evidence"]["command"],
        "delivery.evidence.submit"
    );
    assert!(
        description["evidence"]["candidate_binding"]
            .as_str()
            .unwrap()
            .contains("args.delivery_payload.delivery_candidate_digest")
    );
    let mut q = query("delivery.neutral.inspect");
    q.work_id = Some("a".into());
    let neutral = reads.query(TENANT, PROJECT, A, q).await.unwrap()["data"].clone();
    let note = neutral["submission"]["guidance"]["action"]["note"]
        .as_str()
        .unwrap();
    assert!(note.contains("delivery.evidence.submit"));
    assert!(note.contains("args.delivery_payload.delivery_candidate_digest"));
    // Typed evidence with preserved extra keys binds the selected candidate and
    // stores the object unchanged.
    let report_payload = json!({"delivery_candidate_digest":binding,"passed":true,
        "output_digest":sha(REPORT),"target":selection.candidate.binding.target,
        "note":"typed submission report"});
    let report = run(
        &reads,
        A,
        "typed-report",
        "delivery.evidence.submit",
        json!({"session_id":"session-a","expected_session_version":"1",
            "dirty_tree":false,"artifact_text":REPORT,"delivery_payload":report_payload.clone()}),
    )
    .await;
    assert_eq!(report["review_state_basis"], "at_commit");
    let stored: Value = admin
        .query_one(
            "SELECT payload_json FROM awr_team.evidence
             WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
            &[&TENANT, &PROJECT, &report["evidence_id"].as_str().unwrap()],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(stored, report_payload);
    delivery_evidence(&reads, "typed-code", CODE, &binding).await;
    let round = run(
        &reads,
        A,
        "typed-review",
        "delivery.submit_and_request_review",
        opening(&report),
    )
    .await;
    assert_eq!(round["state"], "open");
    let before = rework_business_snapshot(&admin).await;
    let review = inspect_round(&reads, &round).await;
    let submission = &review["submission"];
    assert_eq!(submission["inspectable"], true);
    assert_eq!(submission["candidate_current"], true);
    assert_eq!(submission["candidate_digest"], binding);
    assert_eq!(submission["artifacts"].as_array().unwrap().len(), 2);
    for (reference, expected) in submission["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .zip([CODE, REPORT])
    {
        let q: awr_team_pg::WorkstreamQuery =
            serde_json::from_value(reference["query"].clone()).unwrap();
        let content = reads
            .query(TENANT, PROJECT, REVIEWER_TOKEN, q.clone())
            .await
            .unwrap();
        assert_eq!(content["data"]["text"], expected);
        assert_eq!(content["data"]["path_bypass"], false);
        assert!(reads.query(TENANT, PROJECT, NONE, q.clone()).await.is_err());
        assert!(reads.query(TENANT, PROJECT, B, q).await.is_err());
    }
    assert_eq!(rework_business_snapshot(&admin).await, before);
}

#[tokio::test]
async fn correcting_a_conflicting_primary_binding_reuses_the_original_attachment() {
    let (_guard, admin, db, reads) = setup().await;
    seed_review_actors(&admin).await;
    let delivery = connector(&admin, &db, &reads, "configure", "0", true).await;
    let selection = select(&admin, &reads, &delivery).await;
    let binding = selection.candidate.binding.digest().unwrap();
    let attachment = delivery_evidence(&reads, "attachment", CODE, &binding).await;

    for (key, extra, reason) in [
        (
            "string-target",
            json!({"target":"synthetic-value"}),
            "evidence_target_mismatch",
        ),
        (
            "wrong-target",
            json!({"target":{"reference":"synthetic-value"}}),
            "evidence_target_mismatch",
        ),
        (
            "wrong-version",
            json!({"candidate_version":"2"}),
            "evidence_candidate_mismatch",
        ),
    ] {
        let mut payload = json!({"delivery_candidate_digest":binding,
            "passed":true,"output_digest":sha(REPORT)});
        payload
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let report = run(
            &reads,
            A,
            key,
            "delivery.evidence.submit",
            json!({"session_id":"session-a","expected_session_version":"1",
                "dirty_tree":false,"artifact_text":REPORT,"delivery_payload":payload}),
        )
        .await;
        let before = rework_business_snapshot(&admin).await;
        let before_delivery = delivery_snapshot(&admin).await;
        let err = run_err(
            &reads,
            A,
            &format!("{key}-open"),
            "delivery.submit_and_request_review",
            opening(&report),
        )
        .await;
        assert_eq!(err.review_submission_reason(), Some(reason), "{key}");
        let diagnostic = err.review_submission_incomplete_diagnostic().unwrap();
        assert!(!diagnostic.to_string().contains("synthetic-value"));
        assert!(!diagnostic.to_string().contains(&binding));
        assert!(
            diagnostic["action_guidance"]["next_action"]
                .as_str()
                .unwrap()
                .contains("new evidence_id")
        );
        assert_eq!(rework_business_snapshot(&admin).await, before);
        assert_eq!(delivery_snapshot(&admin).await, before_delivery);
    }

    // The corrected report omits optional claims. Existing valid evidence
    // for the other file stays pinned to its original stored bytes.
    let corrected = delivery_evidence(&reads, "corrected-report", REPORT, &binding).await;
    let round = run(
        &reads,
        A,
        "corrected-open",
        "delivery.submit_and_request_review",
        opening(&corrected),
    )
    .await;
    assert_eq!(round["state"], "open");
    assert_eq!(round["evidence_id"], corrected["evidence_id"]);
    let inspected = inspect_round(&reads, &round).await;
    let artifacts = &inspected["submission"]["artifacts"];
    assert_eq!(artifacts.as_array().unwrap().len(), 2);
    assert_eq!(
        artifacts[0]["query"]["artifact_id"],
        attachment["artifact_id"]
    );
    assert_eq!(
        artifacts[1]["query"]["artifact_id"],
        corrected["artifact_id"]
    );
}

#[tokio::test]
async fn unbound_selected_primary_report_is_diagnosed_without_mutation_or_substitution() {
    let (_guard, admin, db, reads) = setup().await;
    seed_review_actors(&admin).await;
    let delivery = connector(&admin, &db, &reads, "configure", "0", true).await;
    let selection = select(&admin, &reads, &delivery).await;
    let binding = selection.candidate.binding.digest().unwrap();
    // The candidate is current and every manifest artifact has readable,
    // correctly bound evidence; only the caller-selected primary report lacks
    // the candidate binding (the observed run13 root cause).
    evidence(&reads, "bound-code", CODE, Some(&binding)).await;
    let unbound = evidence(&reads, "unbound-report", REPORT, None).await;
    let malformed = run(
        &reads,
        A,
        "malformed-report",
        "evidence.submit",
        json!({"session_id":"session-a","expected_session_version":"1",
        "dirty_tree":false,"artifact_text":REPORT,
        "payload":{"passed":true,"output_digest":sha(REPORT),
            "delivery_candidate_digest":"private-malformed-sentinel"}}),
    )
    .await;
    for (key, report) in [("unbound", &unbound), ("malformed", &malformed)] {
        let before = rework_business_snapshot(&admin).await;
        let before_delivery = delivery_snapshot(&admin).await;
        let err = run_err(
            &reads,
            A,
            &format!("{key}-open"),
            "review.open",
            opening(report),
        )
        .await;
        assert!(err.is_review_submission_incomplete(), "{key}: {err:?}");
        // The diagnosis names the exact submitted evidence binding failure; it
        // must not silently substitute another, correctly bound evidence.
        assert_eq!(
            err.review_submission_reason(),
            Some("candidate_not_bound_in_evidence"),
            "{key}"
        );
        assert!(!err.to_string().contains("private-malformed-sentinel"));
        assert_eq!(rework_business_snapshot(&admin).await, before, "{key}");
        assert_eq!(delivery_snapshot(&admin).await, before_delivery, "{key}");
    }
    // An unbound payload is not sufficient to diagnose a missing binding when
    // the stored receipt has drifted or the selection is no longer current.
    let id = unbound["evidence_id"].as_str().unwrap();
    let payload: Value = admin.query_one(
        "SELECT payload_json FROM awr_team.evidence WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
        &[&TENANT, &PROJECT, &id],
    ).await.unwrap().get(0);
    let mut changed_payload = payload.clone();
    changed_payload["passed"] = json!(false);
    admin.execute(
        "UPDATE awr_team.evidence SET payload_json=$4 WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
        &[&TENANT, &PROJECT, &id, &changed_payload],
    ).await.unwrap();
    let before = rework_business_snapshot(&admin).await;
    let err = run_err(
        &reads,
        A,
        "corrupt-unbound-open",
        "review.open",
        opening(&unbound),
    )
    .await;
    assert_eq!(
        err.review_submission_reason(),
        Some("evidence_integrity_unavailable")
    );
    assert_eq!(rework_business_snapshot(&admin).await, before);
    admin.execute(
        "UPDATE awr_team.evidence SET payload_json=$4 WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
        &[&TENANT, &PROJECT, &id, &payload],
    ).await.unwrap();
    admin.execute(
        "UPDATE awr_team.delivery_selections SET fence=fence+1 WHERE tenant_id=$1 AND project_id=$2 AND work_id='a'",
        &[&TENANT, &PROJECT],
    ).await.unwrap();
    let before = rework_business_snapshot(&admin).await;
    let err = run_err(
        &reads,
        A,
        "stale-unbound-open",
        "review.open",
        opening(&unbound),
    )
    .await;
    assert_eq!(
        err.review_submission_reason(),
        Some("submission_incomplete")
    );
    assert_eq!(rework_business_snapshot(&admin).await, before);
    admin.execute(
        "UPDATE awr_team.delivery_selections SET fence=fence-1 WHERE tenant_id=$1 AND project_id=$2 AND work_id='a'",
        &[&TENANT, &PROJECT],
    ).await.unwrap();
    // Foreign and unknown selectors keep the existing denial: same error, no
    // reason label, no existence disclosure, no state change.
    let contract = current_contract(&admin).await.hash().unwrap();
    admin
        .execute(
            "INSERT INTO awr_team.evidence(tenant_id,project_id,id,work_id,contract_hash,
                evidence_kind,trust_basis,digest,payload_json,created_by)
             VALUES($1,$2,'foreign-evidence','b-private',$3,'report','caller_asserted',
                'foreign-digest','{\"passed\":true}','agent')",
            &[&TENANT, &PROJECT, &contract],
        )
        .await
        .unwrap();
    for (key, id) in [
        ("foreign", "foreign-evidence"),
        ("unknown", "missing-evidence-sentinel"),
    ] {
        let before = rework_business_snapshot(&admin).await;
        let err = run_err(
            &reads,
            A,
            &format!("{key}-open"),
            "review.open",
            json!({"session_id":"session-a","expected_session_version":"1","evidence_id":id}),
        )
        .await;
        assert!(matches!(err, PgError::EvidenceInvalid), "{key}: {err:?}");
        assert_eq!(err.review_submission_reason(), None, "{key}");
        assert!(!err.to_string().contains("b-private"));
        assert_eq!(rework_business_snapshot(&admin).await, before, "{key}");
    }
    // Correctly bound evidence on the same report bytes succeeds.
    let bound = delivery_evidence(&reads, "bound-report", REPORT, &binding).await;
    let round = run(&reads, A, "bound-open", "review.open", opening(&bound)).await;
    assert_eq!(round["state"], "open");
    let review = inspect_round(&reads, &round).await;
    assert_eq!(review["submission"]["inspectable"], true);
    assert_eq!(review["submission"]["candidate_current"], true);
    assert_eq!(review["submission"]["candidate_digest"], binding);
}

#[tokio::test]
async fn stale_drifted_or_unreadable_submissions_keep_their_precise_reason() {
    let (_guard, admin, db, reads) = setup().await;
    seed_review_actors(&admin).await;
    let delivery = connector(&admin, &db, &reads, "configure", "0", true).await;
    let mut selection = select(&admin, &reads, &delivery).await;
    let binding = selection.candidate.binding.digest().unwrap();
    let code = evidence(&reads, "code", CODE, Some(&binding)).await;
    let report = evidence(&reads, "report", REPORT, Some(&binding)).await;
    let round = run(&reads, A, "open", "review.open", opening(&report)).await;
    assert_eq!(round["state"], "open");
    // Unreadable manifest content blocks both reopen and approval.
    admin
        .execute(
            "UPDATE awr_team.artifacts SET content=$2 WHERE id=$1",
            &[
                &code["artifact_id"].as_str().unwrap(),
                &b"changed code".to_vec(),
            ],
        )
        .await
        .unwrap();
    let before = rework_business_snapshot(&admin).await;
    for (token, key, op, args) in [
        (A, "corrupt-open", "review.open", opening(&report)),
        (
            REVIEWER_TOKEN,
            "corrupt-approve",
            "review.decide",
            decision(&round, "approve"),
        ),
    ] {
        let err = run_err(&reads, token, key, op, args).await;
        assert!(err.is_review_submission_incomplete(), "{key}: {err:?}");
        assert_eq!(
            err.review_submission_reason(),
            Some("manifest_content_unavailable"),
            "{key}"
        );
    }
    assert_eq!(rework_business_snapshot(&admin).await, before);
    admin
        .execute(
            "UPDATE awr_team.artifacts SET content=$2 WHERE id=$1",
            &[
                &code["artifact_id"].as_str().unwrap(),
                &CODE.as_bytes().to_vec(),
            ],
        )
        .await
        .unwrap();
    // A drifted stored receipt digest is rejected as a version drift.
    let stored_digest: String = admin
        .query_one(
            "SELECT digest FROM awr_team.evidence
             WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
            &[&TENANT, &PROJECT, &report["evidence_id"].as_str().unwrap()],
        )
        .await
        .unwrap()
        .get(0);
    admin
        .execute(
            "UPDATE awr_team.evidence SET digest=$4
             WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
            &[
                &TENANT,
                &PROJECT,
                &report["evidence_id"].as_str().unwrap(),
                &"0".repeat(64),
            ],
        )
        .await
        .unwrap();
    let before = rework_business_snapshot(&admin).await;
    let err = run_err(
        &reads,
        REVIEWER_TOKEN,
        "drifted-approve",
        "review.decide",
        decision(&round, "approve"),
    )
    .await;
    assert!(err.is_review_submission_incomplete());
    assert_eq!(
        err.review_submission_reason(),
        Some("evidence_binding_changed")
    );
    assert_eq!(rework_business_snapshot(&admin).await, before);
    admin
        .execute(
            "UPDATE awr_team.evidence SET digest=$4
             WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
            &[
                &TENANT,
                &PROJECT,
                &report["evidence_id"].as_str().unwrap(),
                &stored_digest,
            ],
        )
        .await
        .unwrap();
    // A replaced selection makes the original submission historical.
    selection.request_id = "select-replacement".into();
    selection.expected_selected_digest = Some(binding.clone());
    selection.candidate.binding.candidate_version = "2".into();
    selection.read_set = read_set(&prepare(&reads, A, "a").await);
    delivery
        .select_candidate(TENANT, PROJECT, A, selection)
        .await
        .unwrap();
    let before = rework_business_snapshot(&admin).await;
    for (token, key, op, args) in [
        (A, "stale-open", "review.open", opening(&report)),
        (
            REVIEWER_TOKEN,
            "stale-approve",
            "review.decide",
            decision(&round, "approve"),
        ),
    ] {
        let err = run_err(&reads, token, key, op, args).await;
        assert!(err.is_review_submission_incomplete(), "{key}: {err:?}");
        assert_eq!(
            err.review_submission_reason(),
            Some("selection_changed"),
            "{key}"
        );
    }
    assert_eq!(rework_business_snapshot(&admin).await, before);
    // Review gating is unchanged: returning the stale round still works.
    let returned = run(
        &reads,
        REVIEWER_TOKEN,
        "return",
        "review.decide",
        decision(&round, "reject"),
    )
    .await;
    assert_eq!(returned["state"], "rejected");
}
