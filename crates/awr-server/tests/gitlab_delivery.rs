//! Integration tests for `GitLabAdapter` (`provider_id = "gitlab"`) and
//! `GitLabWebhookRuntime` covering normal MR observation, rewritten squash/rebase
//! moved-target content proofs, CI status/pipeline checks & stale SHA rejection,
//! release/deployment observation, pull-only refresh recovery, and webhook
//! authentication/deduplication.

use awr_server::{
    delivery_adapter::{
        AdapterContentRequest, AdapterInspectRequest, AdapterRefreshTrigger, AdapterReleaseRequest,
        DeliveryAdapter, DeliveryAdapterError, GitLabAdapter, GitLabAuthScheme, GitLabCheckKind,
        GitLabCheckMapping, GitLabConfig, GitLabError, GitLabResponse, GitLabTransport,
        gitlab::MANIFEST_CHECK, local_git::ArtifactState,
    },
    service::{
        ProjectBinding, ServiceConfig,
        gitlab_webhook::{
            GitLabWakeScope, GitLabWebhookConfig, GitLabWebhookRuntime, GitLabWebhookSpec,
        },
    },
};
use awr_team::{delivery::*, *};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, VecDeque},
    fs,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use url::Url;

const SOURCE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const BASE: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const BLOB: &str = "dddddddddddddddddddddddddddddddddddddddd";
const REWRITTEN: &str = "1111111111111111111111111111111111111111";
const MOVED_PARENT: &str = "4444444444444444444444444444444444444444";
const SQUASH_COMMIT: &str = "6666666666666666666666666666666666666666";
const MERGE_COMMIT: &str = "7777777777777777777777777777777777777777";
const UNRELATED_BLOB: &str = "8888888888888888888888888888888888888888";
const EXTRA_BLOB: &str = "9999999999999999999999999999999999999999";
const BYTES: &[u8] = b"verified gitlab output\n";

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[derive(Default)]
struct MockState {
    calls: Vec<String>,
    replies: BTreeMap<String, VecDeque<(u16, Vec<u8>, Option<u32>)>>,
    delay_ms: u64,
}

#[derive(Default)]
struct MockGitLabApi(Mutex<MockState>);

impl MockGitLabApi {
    fn set(&self, route: &str, value: Value) {
        self.set_with_next(route, value, None);
    }

    fn set_with_next(&self, route: &str, value: Value, next_page: Option<u32>) {
        self.raw(route, 200, serde_json::to_vec(&value).unwrap(), next_page);
    }

    fn raw(&self, route: &str, status: u16, body: Vec<u8>, next_page: Option<u32>) {
        self.0
            .lock()
            .unwrap()
            .replies
            .insert(route.into(), VecDeque::from([(status, body, next_page)]));
    }

    fn sequence(&self, route: &str, values: Vec<Value>) {
        self.0.lock().unwrap().replies.insert(
            route.into(),
            values
                .into_iter()
                .map(|v| (200, serde_json::to_vec(&v).unwrap(), None))
                .collect(),
        );
    }

    fn calls(&self) -> usize {
        self.0.lock().unwrap().calls.len()
    }
}

impl GitLabTransport for MockGitLabApi {
    fn get(&self, url: &Url, _: Duration, _: usize) -> Result<GitLabResponse, GitLabError> {
        assert_eq!(url.scheme(), "https");
        assert_eq!(url.host_str(), Some("gitlab.example"));
        let prefix = "/api/v4/projects/42";
        assert!(
            url.path().starts_with(prefix),
            "unexpected path {}",
            url.path()
        );
        let route = url.path()[prefix.len()..].to_owned();
        let route = match url.query() {
            Some(q) => format!("{route}?{q}"),
            None => route,
        };
        let (status, body, next_page, delay) = {
            let mut state = self.0.lock().unwrap();
            state.calls.push(route.clone());
            let delay = state.delay_ms;
            if let Some(replies) = state.replies.get_mut(&route) {
                let (s, b, n) = if replies.len() > 1 {
                    replies.pop_front().unwrap()
                } else {
                    replies.front().unwrap().clone()
                };
                (s, b, n, delay)
            } else {
                let default_value: Option<Value> = match route.as_str() {
                    "" => Some(json!({
                        "id": 42,
                        "path_with_namespace": "acme/platform/demo"
                    })),
                    "/merge_requests/17" => Some(json!({
                        "iid": 17,
                        "project_id": 42,
                        "source_project_id": 42,
                        "target_project_id": 42,
                        "target_branch": "main",
                        "sha": SOURCE,
                        "diff_refs": {"base_sha": BASE, "head_sha": SOURCE},
                        "state": "opened",
                        "merge_commit_sha": null,
                        "squash_commit_sha": null
                    })),
                    "/merge_requests/17/approvals" => Some(json!({
                        "iid": 17,
                        "project_id": 42,
                        "approved": true,
                        "approvals_required": 1,
                        "approvals_left": 0,
                        "approved_by": [{"user": {"id": 101, "username": "alice"}}]
                    })),
                    "/repository/branches/main" => Some(json!({
                        "name": "main",
                        "commit": {"id": BASE, "parent_ids": []}
                    })),
                    "/repository/commits/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" => Some(json!({
                        "id": SOURCE,
                        "parent_ids": [BASE]
                    })),
                    "/repository/commits/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb" => Some(json!({
                        "id": BASE,
                        "parent_ids": []
                    })),
                    "/repository/commits/1111111111111111111111111111111111111111" => Some(json!({
                        "id": REWRITTEN,
                        "parent_ids": [BASE]
                    })),
                    r if r
                        == format!(
                            "/repository/tree?ref={SOURCE}&recursive=true&per_page=100&page=1"
                        )
                        || r == format!(
                            "/repository/tree?ref={REWRITTEN}&recursive=true&per_page=100&page=1"
                        ) =>
                    {
                        Some(json!([
                            {"id": BLOB, "name": "result.txt", "type": "blob", "path": "result.txt", "mode": "100644"}
                        ]))
                    }
                    r if r
                        == format!(
                            "/repository/tree?ref={BASE}&recursive=true&per_page=100&page=1"
                        ) =>
                    {
                        Some(json!([]))
                    }
                    r if r == format!("/repository/blobs/{BLOB}") => Some(json!({
                        "sha": BLOB,
                        "size": BYTES.len(),
                        "encoding": "base64",
                        "content": STANDARD.encode(BYTES)
                    })),
                    r if r
                        == format!("/repository/commits/{SOURCE}/statuses?per_page=100&page=1") =>
                    {
                        Some(json!([
                            {"id": 101, "sha": SOURCE, "name": "ci/unit", "status": "success", "allow_failure": false}
                        ]))
                    }
                    r if r
                        == format!(
                            "/pipelines?sha={SOURCE}&order_by=id&sort=desc&per_page=100&page=1"
                        ) =>
                    {
                        Some(json!([
                            {"id": 500, "project_id": 42, "sha": SOURCE, "status": "success", "source": "merge_request_event"}
                        ]))
                    }
                    "/pipelines/500" => Some(json!({
                        "id": 500, "project_id": 42, "sha": SOURCE, "status": "success", "source": "merge_request_event"
                    })),
                    r if r
                        == format!(
                            "/repository/merge_base?refs%5B%5D={SOURCE}&refs%5B%5D={BASE}"
                        )
                        || r == format!(
                            "/repository/merge_base?refs%5B%5D={BASE}&refs%5B%5D={SOURCE}"
                        )
                        || r == format!(
                            "/repository/merge_base?refs%5B%5D={SOURCE}&refs%5B%5D={REWRITTEN}"
                        )
                        || r == format!(
                            "/repository/merge_base?refs%5B%5D={BASE}&refs%5B%5D={REWRITTEN}"
                        ) =>
                    {
                        Some(json!({"id": BASE, "parent_ids": []}))
                    }
                    _ => None,
                };
                match default_value {
                    Some(v) => (200, serde_json::to_vec(&v).unwrap(), None, delay),
                    None => (404, Vec::new(), None, delay),
                }
            }
        };
        if delay > 0 {
            std::thread::sleep(Duration::from_millis(delay));
        }
        Ok(GitLabResponse {
            status,
            body,
            next_page,
        })
    }
}

struct Fixture {
    root: PathBuf,
    config: GitLabConfig,
    api: Arc<MockGitLabApi>,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("awr-gitlab-fixture-{}", awr_core::Id::new()));
        fs::create_dir(&root).unwrap();
        let config = GitLabConfig {
            version: 1,
            adapter_id: "gitlab-test".into(),
            connector_id: "gitlab-observer".into(),
            tenant_id: "t".into(),
            project_id: "p".into(),
            workstream_id: awr_core::Id::from(1).to_string(),
            work_id: "W-1".into(),
            resource: "repo:gitlab-demo".into(),
            api_base_url: "https://gitlab.example/api/v4".into(),
            gitlab_project_id: 42,
            path_with_namespace: "acme/platform/demo".into(),
            target_branch: "main".into(),
            merge_request_iid: Some(17),
            auth_scheme: GitLabAuthScheme::PrivateToken,
            checks: vec![
                GitLabCheckMapping {
                    check: "ci.unit".into(),
                    name: "ci/unit".into(),
                    kind: GitLabCheckKind::CommitStatus,
                    source: None,
                },
                GitLabCheckMapping {
                    check: "ci.pipeline".into(),
                    name: "*".into(),
                    kind: GitLabCheckKind::Pipeline,
                    source: None,
                },
            ],
            report_directory: root.clone(),
            request_timeout_ms: 1000,
            inspection_timeout_ms: 10000,
            max_response_bytes: 1024 * 1024,
            max_total_response_bytes: 8 * 1024 * 1024,
            max_blob_bytes: 4096,
            max_total_blob_bytes: 32768,
            max_checks: 300,
            max_requests: 128,
        };
        Self {
            root,
            config,
            api: Arc::new(MockGitLabApi::default()),
        }
    }

    fn adapter(&self) -> GitLabAdapter {
        GitLabAdapter::from_transport(self.config.clone(), self.api.clone()).unwrap()
    }

    fn candidate(&self) -> DeliveryCandidate {
        let manifest = ArtifactManifest {
            entries: vec![ArtifactEntry {
                artifact_id: "result".into(),
                sha256: sha256_hex(BYTES),
                byte_length: BYTES.len().to_string(),
                locator: "git-blob:result.txt".into(),
            }],
        };
        DeliveryCandidate {
            binding: CandidateBinding {
                tenant_id: TenantId::new(&self.config.tenant_id).unwrap(),
                project_id: ProjectId::new(&self.config.project_id).unwrap(),
                scope_id: ScopeId::new("main").unwrap(),
                workstream_id: self.config.workstream_id.clone(),
                work_id: WorkId::new(&self.config.work_id).unwrap(),
                candidate_id: RequestId::new("cand-gl-1").unwrap(),
                candidate_version: "1".into(),
                contract_hash: "e".repeat(64),
                manifest_digest: manifest.digest().unwrap(),
                source_revision: Some(RevisionRef {
                    resource: self.config.resource.clone(),
                    format: RevisionFormat::GitSha1,
                    value: SOURCE.into(),
                }),
                source_fetch_ref: None,
                required_checks: vec!["ci.unit".into(), "ci.pipeline".into()],
                target: DeliveryTarget {
                    resource: self.config.resource.clone(),
                    reference: Some(format!("refs/heads/{}", self.config.target_branch)),
                    precondition: TargetPrecondition::Exact(RevisionRef {
                        resource: self.config.resource.clone(),
                        format: RevisionFormat::GitSha1,
                        value: BASE.into(),
                    }),
                },
            },
            manifest,
        }
    }

    fn files(&self) -> usize {
        fs::read_dir(&self.root).unwrap().count()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn extract_observation_and_proof(
    records: &[DeliveryEnvelope],
) -> (&IntegrationObservation, &IntegrationContentProof) {
    let obs = records
        .iter()
        .find_map(|e| match &e.record {
            DeliveryRecord::IntegrationObservation(o) => Some(o),
            _ => None,
        })
        .expect("missing IntegrationObservation");
    let proof = records
        .iter()
        .find_map(|e| match &e.record {
            DeliveryRecord::IntegrationContentProof(p) => Some(p),
            _ => None,
        })
        .expect("missing IntegrationContentProof");
    (obs, proof)
}

#[tokio::test]
async fn gitlab_normal_mr_observation_records_verified_approved_merged_and_release_without_granting_authority()
 {
    let f = Fixture::new();
    let adapter = f.adapter();
    assert_eq!(adapter.provider_id(), "gitlab");
    assert!(!adapter.capabilities().integration_requests);
    assert!(adapter.capabilities().change_requests);
    assert!(adapter.capabilities().polling);

    // 1. Open MR with passing CI & external GitLab approval -> Pending, NEVER emits ReviewDecision.
    let pre = adapter.inspect(&f.candidate(), "gl-open").await.unwrap();
    assert_eq!(pre.report.manifest_outcome, VerificationOutcome::Passed);
    assert_eq!(pre.report.source_artifacts[0].state, ArtifactState::Passed);
    assert_eq!(pre.report.checks.len(), 2);
    assert!(
        pre.report
            .checks
            .iter()
            .all(|c| c.outcome == VerificationOutcome::Passed)
    );
    let mr = pre.report.merge_request.as_ref().unwrap();
    assert_eq!(mr.iid, 17);
    assert!(!mr.merged);
    assert_eq!(mr.approvals.as_ref().unwrap().approved, true);
    assert_eq!(mr.approvals.as_ref().unwrap().approvals_count, 1);
    assert_eq!(pre.report.integration_outcome, IntegrationOutcome::Pending);
    for env in &pre.records {
        env.validate().unwrap();
        assert!(!matches!(
            env.record,
            DeliveryRecord::ReviewDecision(_) | DeliveryRecord::IntegrationRequest(_)
        ));
    }

    // 2. Fast-forward merge to SOURCE + MR marked merged -> ExactRevision + Applied.
    f.api.set(
        "/merge_requests/17",
        json!({
            "iid": 17, "project_id": 42, "source_project_id": 42, "target_project_id": 42,
            "target_branch": "main", "sha": SOURCE,
            "diff_refs": {"base_sha": BASE, "head_sha": SOURCE},
            "state": "merged", "merge_commit_sha": SOURCE, "squash_commit_sha": null
        }),
    );
    f.api.set(
        "/repository/branches/main",
        json!({"name": "main", "commit": {"id": SOURCE, "parent_ids": [BASE]}}),
    );
    let merged = adapter.inspect(&f.candidate(), "gl-merged").await.unwrap();
    assert_eq!(
        merged.report.integration_outcome,
        IntegrationOutcome::Applied
    );
    assert_eq!(
        merged.report.target_artifacts[0].state,
        ArtifactState::Passed
    );
    assert!(merged.report.merge_request.as_ref().unwrap().merged);
    // Re-inspecting the same inspection_id after restart serves the immutable cached report with zero API calls.
    let calls_after_merged = f.api.calls();
    let cached = f
        .adapter()
        .inspect(&f.candidate(), "gl-merged")
        .await
        .unwrap();
    assert_eq!(cached.report_artifact, merged.report_artifact);
    assert_eq!(f.api.calls(), calls_after_merged);
    let (obs, proof) = extract_observation_and_proof(&merged.records);
    assert_eq!(proof.witness, IntegrationContentWitness::ExactRevision);
    assert!(proof.proves_observation(obs).unwrap());

    // 3. Standard 2-parent merge commit with concurrent unrelated file -> RetainedAncestorArtifacts.
    f.api.set(
        "/repository/branches/main",
        json!({"name": "main", "commit": {"id": MERGE_COMMIT, "parent_ids": [MOVED_PARENT, SOURCE]}}),
    );
    f.api.set(
        &format!("/repository/commits/{MERGE_COMMIT}"),
        json!({"id": MERGE_COMMIT, "parent_ids": [MOVED_PARENT, SOURCE]}),
    );
    f.api.set(
        &format!("/repository/merge_base?refs%5B%5D={SOURCE}&refs%5B%5D={MERGE_COMMIT}"),
        json!({"id": SOURCE, "parent_ids": [BASE]}),
    );
    f.api.set(
        &format!("/repository/merge_base?refs%5B%5D={BASE}&refs%5B%5D={MERGE_COMMIT}"),
        json!({"id": BASE, "parent_ids": []}),
    );
    f.api.set(
        &format!("/repository/tree?ref={MERGE_COMMIT}&recursive=true&per_page=100&page=1"),
        json!([
            {"id": BLOB, "name": "result.txt", "type": "blob", "path": "result.txt", "mode": "100644"},
            {"id": UNRELATED_BLOB, "name": "other.txt", "type": "blob", "path": "other.txt", "mode": "100644"}
        ]),
    );
    let ancestor = adapter
        .inspect(&f.candidate(), "gl-ancestor")
        .await
        .unwrap();
    assert_eq!(
        ancestor.report.integration_outcome,
        IntegrationOutcome::Applied
    );
    let (anc_obs, anc_proof) = extract_observation_and_proof(&ancestor.records);
    assert_eq!(
        anc_proof.witness,
        IntegrationContentWitness::RetainedAncestorArtifacts
    );
    assert!(anc_proof.proves_observation(anc_obs).unwrap());

    // 4. Release & deployment observation via DeliveryAdapter::observe_release.
    let evidence_digest = sha256_hex(b"gitlab-release-evidence-v1.4.0");
    f.api.set(
        "/deployments?environment=production&order_by=id&sort=desc&per_page=20",
        json!([{
            "id": 901,
            "ref": "v1.4.0",
            "sha": MERGE_COMMIT,
            "status": "success",
            "environment": {"id": 3, "name": "production", "external_url": "https://prod.example"}
        }]),
    );
    f.api.set(
        "/releases?per_page=20",
        json!([{
            "tag_name": "v1.4.0",
            "commit": {"id": MERGE_COMMIT},
            "upcoming_release": false,
            "evidences": [{"sha": evidence_digest}]
        }]),
    );
    let release_obs = adapter
        .observe_release(&AdapterReleaseRequest {
            work_id: "W-1".into(),
            target_environment: "production".into(),
            expected_artifact_digest: Some(evidence_digest.clone()),
            trigger: Some(AdapterRefreshTrigger::ManualRefresh),
        })
        .await
        .unwrap()
        .expect("expected release observation");
    assert_eq!(release_obs.provider_id, "gitlab");
    assert_eq!(release_obs.release_version, "v1.4.0");
    assert_eq!(release_obs.artifact_digest, evidence_digest);
    assert_eq!(release_obs.post_release_check_status, "passed");
    assert!(release_obs.automatically_verified);
    assert_eq!(
        release_obs.delivery_receipt_ref,
        "gitlab-deployment:42:production:901"
    );
    let args = release_obs
        .to_record_release_command_args("sess-1", "1")
        .unwrap();
    assert_eq!(args["trust_level"], "adapter_observation");

    // Mismatched expected_artifact_digest fails closed.
    let mismatch = adapter
        .observe_release(&AdapterReleaseRequest {
            work_id: "W-1".into(),
            target_environment: "production".into(),
            expected_artifact_digest: Some("0".repeat(64)),
            trigger: None,
        })
        .await
        .unwrap_err();
    assert_eq!(mismatch, DeliveryAdapterError::PreconditionsChanged);
}

#[tokio::test]
async fn gitlab_rewritten_squash_and_moved_target_content_equivalence_verifies_and_rejects_tamper()
{
    // Case A: Squash onto unchanged base -> MatchingCompleteSnapshots.
    {
        let f = Fixture::new();
        f.api.set(
            "/repository/branches/main",
            json!({"name": "main", "commit": {"id": REWRITTEN, "parent_ids": [BASE]}}),
        );
        let snap = f
            .adapter()
            .inspect(&f.candidate(), "gl-same-tree")
            .await
            .unwrap();
        assert_eq!(snap.report.graph_contains_source, Some(false));
        assert_eq!(snap.report.integration_outcome, IntegrationOutcome::Applied);
        let (obs, proof) = extract_observation_and_proof(&snap.records);
        assert!(matches!(
            proof.witness,
            IntegrationContentWitness::MatchingCompleteSnapshots { .. }
        ));
        assert!(proof.proves_observation(obs).unwrap());
    }

    // Helper for squash onto a moved target branch (`BASE -> MOVED_PARENT -> SQUASH_COMMIT`).
    let setup_moved_squash = |f: &Fixture| {
        f.api.set(
            "/repository/branches/main",
            json!({"name": "main", "commit": {"id": SQUASH_COMMIT, "parent_ids": [MOVED_PARENT]}}),
        );
        f.api.set(
            &format!("/repository/commits/{MOVED_PARENT}"),
            json!({"id": MOVED_PARENT, "parent_ids": [BASE]}),
        );
        f.api.set(
            &format!("/repository/commits/{SQUASH_COMMIT}"),
            json!({"id": SQUASH_COMMIT, "parent_ids": [MOVED_PARENT]}),
        );
        f.api.set(
            &format!("/repository/tree?ref={MOVED_PARENT}&recursive=true&per_page=100&page=1"),
            json!([
                {"id": UNRELATED_BLOB, "name": "unrelated.txt", "type": "blob", "path": "unrelated.txt", "mode": "100644"}
            ]),
        );
        f.api.set(
            &format!("/repository/tree?ref={SQUASH_COMMIT}&recursive=true&per_page=100&page=1"),
            json!([
                {"id": BLOB, "name": "result.txt", "type": "blob", "path": "result.txt", "mode": "100644"},
                {"id": UNRELATED_BLOB, "name": "unrelated.txt", "type": "blob", "path": "unrelated.txt", "mode": "100644"}
            ]),
        );
        f.api.set(
            &format!("/repository/merge_base?refs%5B%5D={SOURCE}&refs%5B%5D={SQUASH_COMMIT}"),
            json!({"id": BASE, "parent_ids": []}),
        );
        f.api.set(
            &format!("/repository/merge_base?refs%5B%5D={BASE}&refs%5B%5D={SQUASH_COMMIT}"),
            json!({"id": BASE, "parent_ids": []}),
        );
        f.api.set(
            &format!("/repository/merge_base?refs%5B%5D={BASE}&refs%5B%5D={MOVED_PARENT}"),
            json!({"id": BASE, "parent_ids": []}),
        );
    };

    // Case B: Moved target squash with MISSING target-branch CI blocks Applied.
    {
        let f = Fixture::new();
        setup_moved_squash(&f);
        let snap = f
            .adapter()
            .inspect(&f.candidate(), "gl-no-target-ci")
            .await
            .unwrap();
        assert_ne!(snap.report.integration_outcome, IntegrationOutcome::Applied);
        let (obs, proof) = extract_observation_and_proof(&snap.records);
        assert!(matches!(
            proof.witness,
            IntegrationContentWitness::EquivalentMovedTargetDiff {
                target_checks_verified: false,
                ..
            }
        ));
        assert!(!proof.proves_observation(obs).unwrap());
    }

    // Case C: Moved target squash with PASSING target-branch CI verifies cleanly.
    {
        let f = Fixture::new();
        setup_moved_squash(&f);
        f.api.set(
            &format!("/repository/commits/{SQUASH_COMMIT}/statuses?per_page=100&page=1"),
            json!([{"id": 201, "sha": SQUASH_COMMIT, "name": "ci/unit", "status": "success", "allow_failure": false}]),
        );
        f.api.set(
            &format!("/pipelines?sha={SQUASH_COMMIT}&order_by=id&sort=desc&per_page=100&page=1"),
            json!([{"id": 600, "project_id": 42, "sha": SQUASH_COMMIT, "status": "success", "source": "push"}]),
        );
        f.api.set(
            "/pipelines/600",
            json!({"id": 600, "project_id": 42, "sha": SQUASH_COMMIT, "status": "success", "source": "push"}),
        );
        let adapter = f.adapter();
        let candidate = f.candidate();
        let snap = adapter.inspect(&candidate, "gl-moved-ok").await.unwrap();
        assert_eq!(snap.report.integration_outcome, IntegrationOutcome::Applied);
        let (obs, proof) = extract_observation_and_proof(&snap.records);
        assert!(matches!(
            &proof.witness,
            IntegrationContentWitness::EquivalentMovedTargetDiff {
                target_parent_revision,
                target_checks_verified: true,
                ..
            } if target_parent_revision == MOVED_PARENT
        ));
        assert!(proof.proves_observation(obs).unwrap());

        let expected_rev = RevisionRef {
            resource: f.config.resource.clone(),
            format: RevisionFormat::GitSha1,
            value: SQUASH_COMMIT.into(),
        };
        let verified = adapter
            .verify_integration_content(&AdapterContentRequest {
                candidate: candidate.clone(),
                inspection_id: "gl-moved-ok".into(),
                expected_result_revision: Some(expected_rev),
            })
            .await
            .unwrap();
        assert_eq!(verified.witness.kind(), "equivalent_moved_target_diff");

        // Mismatched expected result revision fails closed.
        let wrong = RevisionRef {
            resource: f.config.resource.clone(),
            format: RevisionFormat::GitSha1,
            value: MOVED_PARENT.into(),
        };
        assert_eq!(
            adapter
                .verify_integration_content(&AdapterContentRequest {
                    candidate,
                    inspection_id: "gl-moved-ok".into(),
                    expected_result_revision: Some(wrong),
                })
                .await
                .unwrap_err(),
            DeliveryAdapterError::PreconditionsChanged
        );
    }

    // Case D: Tampered extra file or chmod mode change fails closed EVEN WHEN target CI passes.
    for tamper in ["extra_file", "mode_change"] {
        let f = Fixture::new();
        setup_moved_squash(&f);
        f.api.set(
            &format!("/repository/commits/{SQUASH_COMMIT}/statuses?per_page=100&page=1"),
            json!([{"id": 202, "sha": SQUASH_COMMIT, "name": "ci/unit", "status": "success", "allow_failure": false}]),
        );
        f.api.set(
            &format!("/pipelines?sha={SQUASH_COMMIT}&order_by=id&sort=desc&per_page=100&page=1"),
            json!([{"id": 601, "project_id": 42, "sha": SQUASH_COMMIT, "status": "success", "source": "push"}]),
        );
        f.api.set(
            "/pipelines/601",
            json!({"id": 601, "project_id": 42, "sha": SQUASH_COMMIT, "status": "success", "source": "push"}),
        );
        let tampered_tree = if tamper == "extra_file" {
            json!([
                {"id": BLOB, "name": "result.txt", "type": "blob", "path": "result.txt", "mode": "100644"},
                {"id": UNRELATED_BLOB, "name": "unrelated.txt", "type": "blob", "path": "unrelated.txt", "mode": "100644"},
                {"id": EXTRA_BLOB, "name": "backdoor.txt", "type": "blob", "path": "backdoor.txt", "mode": "100644"}
            ])
        } else {
            json!([
                {"id": BLOB, "name": "result.txt", "type": "blob", "path": "result.txt", "mode": "100755"},
                {"id": UNRELATED_BLOB, "name": "unrelated.txt", "type": "blob", "path": "unrelated.txt", "mode": "100644"}
            ])
        };
        f.api.set(
            &format!("/repository/tree?ref={SQUASH_COMMIT}&recursive=true&per_page=100&page=1"),
            tampered_tree,
        );
        let snap = f
            .adapter()
            .inspect(&f.candidate(), &format!("gl-tamper-{tamper}"))
            .await
            .unwrap();
        assert_ne!(snap.report.integration_outcome, IntegrationOutcome::Applied);
        let (_, proof) = extract_observation_and_proof(&snap.records);
        assert_eq!(
            proof.witness,
            IntegrationContentWitness::Unavailable {
                reason: ContentProofUnavailableReason::ContentChanged,
            }
        );
    }
}

#[tokio::test]
async fn gitlab_ci_failures_pending_stale_head_sha_and_merged_flag_without_target_are_handled_honestly()
 {
    // 1. Failed status & running pipeline.
    let f = Fixture::new();
    f.api.set(
        &format!("/repository/commits/{SOURCE}/statuses?per_page=100&page=1"),
        json!([{"id": 101, "sha": SOURCE, "name": "ci/unit", "status": "failed", "allow_failure": false}]),
    );
    f.api.set(
        &format!("/pipelines?sha={SOURCE}&order_by=id&sort=desc&per_page=100&page=1"),
        json!([{"id": 500, "project_id": 42, "sha": SOURCE, "status": "running"}]),
    );
    f.api.set(
        "/pipelines/500",
        json!({"id": 500, "project_id": 42, "sha": SOURCE, "status": "running"}),
    );
    let snap = f
        .adapter()
        .inspect(&f.candidate(), "gl-ci-states")
        .await
        .unwrap();
    assert_eq!(snap.report.checks[0].outcome, VerificationOutcome::Failed);
    assert_eq!(snap.report.checks[1].outcome, VerificationOutcome::Running);

    // 2. Stale head SHA in commit status -> InvalidResponse (zero files written).
    let f_stale_status = Fixture::new();
    f_stale_status.api.set(
        &format!("/repository/commits/{SOURCE}/statuses?per_page=100&page=1"),
        json!([{"id": 101, "sha": BASE, "name": "ci/unit", "status": "success"}]),
    );
    assert_eq!(
        f_stale_status
            .adapter()
            .inspect(&f_stale_status.candidate(), "gl-stale-status")
            .await
            .unwrap_err(),
        GitLabError::InvalidResponse
    );
    assert_eq!(f_stale_status.files(), 0);

    // 3. Stale head SHA on pipeline -> InvalidResponse.
    let f_stale_pipe = Fixture::new();
    f_stale_pipe.api.set(
        &format!("/pipelines?sha={SOURCE}&order_by=id&sort=desc&per_page=100&page=1"),
        json!([{"id": 500, "project_id": 42, "sha": BASE, "status": "success"}]),
    );
    assert_eq!(
        f_stale_pipe
            .adapter()
            .inspect(&f_stale_pipe.candidate(), "gl-stale-pipe")
            .await
            .unwrap_err(),
        GitLabError::InvalidResponse
    );

    // 4. Stale MR head SHA -> BindingMismatch.
    let f_stale_mr = Fixture::new();
    f_stale_mr.api.set(
        "/merge_requests/17",
        json!({
            "iid": 17, "project_id": 42, "source_project_id": 42, "target_project_id": 42,
            "target_branch": "main", "sha": BASE, "state": "opened"
        }),
    );
    assert_eq!(
        f_stale_mr
            .adapter()
            .inspect(&f_stale_mr.candidate(), "gl-stale-mr")
            .await
            .unwrap_err(),
        GitLabError::BindingMismatch
    );

    // 5. MR state == "merged" alone without target containing candidate remains Pending.
    let f_flag_only = Fixture::new();
    f_flag_only.api.set(
        "/merge_requests/17",
        json!({
            "iid": 17, "project_id": 42, "source_project_id": 42, "target_project_id": 42,
            "target_branch": "main", "sha": SOURCE, "state": "merged", "merge_commit_sha": SOURCE
        }),
    );
    let flag_snap = f_flag_only
        .adapter()
        .inspect(&f_flag_only.candidate(), "gl-flag-only")
        .await
        .unwrap();
    assert_eq!(
        flag_snap.report.integration_outcome,
        IntegrationOutcome::Pending
    );

    // 6. Mid-inspection target drift fails closed with Unknown & TargetUnstable.
    let f_drift = Fixture::new();
    f_drift.api.sequence(
        "/repository/branches/main",
        vec![
            json!({"name": "main", "commit": {"id": SOURCE, "parent_ids": [BASE]}}),
            json!({"name": "main", "commit": {"id": BASE, "parent_ids": []}}),
        ],
    );
    let drift_snap = f_drift
        .adapter()
        .inspect(&f_drift.candidate(), "gl-drift")
        .await
        .unwrap();
    assert_eq!(
        drift_snap.report.integration_outcome,
        IntegrationOutcome::Unknown
    );
    assert_eq!(
        drift_snap.report.content_witness,
        Some(IntegrationContentWitness::Unavailable {
            reason: ContentProofUnavailableReason::TargetUnstable,
        })
    );
}

#[tokio::test]
async fn gitlab_webhook_disabled_pull_only_refresh_recovers_missed_merge_and_preserves_prior_report()
 {
    let f = Fixture::new();
    let candidate = f.candidate();
    let adapter = f.adapter();
    let dyn_adapter: &dyn DeliveryAdapter = &adapter;

    let req = AdapterInspectRequest {
        candidate: candidate.clone(),
        inspection_id: "gl-pull-only".into(),
        trigger: Some(AdapterRefreshTrigger::Resume),
    };
    let before = dyn_adapter.poll_on_demand_refresh(&req).await.unwrap();
    assert_eq!(before.provider_id, "gitlab");
    assert_eq!(before.integration_outcome, IntegrationOutcome::Pending);

    // External merge happens with webhooks disabled.
    f.api.set(
        "/repository/branches/main",
        json!({"name": "main", "commit": {"id": SOURCE, "parent_ids": [BASE]}}),
    );
    let after = dyn_adapter.poll_on_demand_refresh(&req).await.unwrap();
    assert_eq!(after.integration_outcome, IntegrationOutcome::Applied);
    assert_ne!(before.inspection_id, after.inspection_id);
    // Prior immutable report remains intact by SHA-256.
    assert_eq!(
        sha256_hex(
            &adapter
                .report_bytes(&before.report_artifact.sha256)
                .unwrap()
        ),
        before.report_artifact.sha256
    );
}

#[tokio::test]
async fn gitlab_provider_errors_limits_and_config_validation_redact_secrets_and_fail_closed() {
    for (status, expected) in [
        (401, GitLabError::ProviderAuthorizationUnavailable),
        (403, GitLabError::ProviderAuthorizationUnavailable),
        (429, GitLabError::RateLimited),
        (500, GitLabError::ProviderUnavailable),
    ] {
        let f = Fixture::new();
        f.api
            .raw("", status, b"raw-gitlab-secret-error-body".to_vec(), None);
        let err = f
            .adapter()
            .inspect(&f.candidate(), "gl-err")
            .await
            .unwrap_err();
        assert_eq!(err, expected);
        assert!(!format!("{err:?}").contains("raw-gitlab-secret"));
        assert_eq!(f.files(), 0);
    }

    // Config validation: accepts subpath `/gitlab/api/v4`, rejects HTTP and non-`/api/v4`.
    let f = Fixture::new();
    let mut subpath_cfg = f.config.clone();
    subpath_cfg.api_base_url = "https://gitlab.example/gitlab/api/v4".into();
    assert!(GitLabAdapter::from_transport(subpath_cfg, f.api.clone()).is_ok());

    for bad_url in [
        "http://gitlab.example/api/v4",
        "https://user:pass@gitlab.example/api/v4",
        "https://gitlab.example/api/v3",
        "https://gitlab.example/api/v4?private_token=leak",
    ] {
        let mut cfg = f.config.clone();
        cfg.api_base_url = bad_url.into();
        assert!(matches!(
            GitLabAdapter::from_transport(cfg, f.api.clone()),
            Err(GitLabError::InvalidConfiguration)
        ));
    }

    // Absent release & deployment returns Ok(None); upcoming releases are ignored.
    f.api.set(
        "/deployments?environment=staging&order_by=id&sort=desc&per_page=20",
        json!([]),
    );
    f.api.set(
        "/releases?per_page=20",
        json!([{"tag_name": "v2.0.0-upcoming", "commit": {"id": SOURCE}, "upcoming_release": true}]),
    );
    assert_eq!(
        f.adapter()
            .observe_release(&AdapterReleaseRequest {
                work_id: "W-1".into(),
                target_environment: "staging".into(),
                expected_artifact_digest: None,
                trigger: None,
            })
            .await
            .unwrap(),
        None
    );
}

fn test_service() -> ServiceConfig {
    ServiceConfig {
        version: 1,
        listen: "127.0.0.1:0".parse().unwrap(),
        allowed_hosts: vec![],
        allowed_web_origins: vec![],
        oauth: None,
        web_sso: None,
        projects: vec![ProjectBinding {
            key: "team".into(),
            tenant_id: "t".into(),
            project_id: "p".into(),
        }],
    }
}

fn gitlab_webhook_config() -> (GitLabWebhookConfig, GitLabWakeScope) {
    let scope = GitLabWakeScope {
        worker_id: "gitlab-worker-1".into(),
        project: "team".into(),
        tenant_id: "t".into(),
        project_id: "p".into(),
        workstream_id: awr_core::Id::from(1).to_string(),
        work_id: "W-1".into(),
        connector_id: "gitlab-observer".into(),
        resource: "repo:gitlab-demo".into(),
        gitlab_project_id: 42,
    };
    let cfg = GitLabWebhookConfig {
        version: 1,
        max_body_bytes: 65536,
        hooks: vec![GitLabWebhookSpec {
            worker_id: scope.worker_id.clone(),
            project: scope.project.clone(),
            workstream_id: scope.workstream_id.clone(),
            work_id: scope.work_id.clone(),
            connector_id: scope.connector_id.clone(),
            resource: scope.resource.clone(),
            gitlab_project_id: scope.gitlab_project_id,
            secret_env: "SYNTHETIC_GITLAB_HOOK_SECRET".into(),
        }],
    };
    (cfg, scope)
}

#[tokio::test]
async fn gitlab_webhook_authenticates_deduplicates_and_corrects_out_of_order_via_authoritative_pull()
 {
    let secret = "gitlab-synthetic-webhook-secret-token-32bytes";
    let (cfg, scope) = gitlab_webhook_config();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let runtime =
        GitLabWebhookRuntime::prepare(&test_service(), addr, Some(cfg), |_| Some(secret.into()))
            .unwrap();
    let wake_count = Arc::new(AtomicUsize::new(0));
    let counter = wake_count.clone();
    assert!(runtime.connect_scoped_wakeup(
        &scope,
        Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            true
        }),
    ));
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel();
    let router = runtime.router();
    let server = tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(async move {
                let _ = stop_rx.await;
            })
            .await
            .unwrap();
    });

    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let url = format!("http://{addr}/v1/hooks/gitlab/{}", scope.worker_id);
    let body = br#"{"project":{"id":42},"project_id":42,"object_kind":"pipeline"}"#;

    // 1. Invalid secret rejected (403) and secret never echoed.
    let bad = client
        .post(&url)
        .header("content-type", "application/json")
        .header("x-gitlab-token", "wrong-secret-token-000000000000000000")
        .header("x-gitlab-event", "Pipeline Hook")
        .header("x-gitlab-event-uuid", "evt-gl-bad")
        .body(body.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status().as_u16(), 403);
    let bad_text = bad.text().await.unwrap();
    assert!(!bad_text.contains(secret));
    assert_eq!(
        serde_json::from_str::<Value>(&bad_text).unwrap()["authoritative_fact"],
        false
    );

    // 2. Wrong project ID rejected (403).
    let wrong_proj = client
        .post(&url)
        .header("content-type", "application/json")
        .header("x-gitlab-token", secret)
        .header("x-gitlab-event", "Push Hook")
        .header("x-gitlab-event-uuid", "evt-gl-wrong-proj")
        .body(br#"{"project":{"id":999}}"#.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_proj.status().as_u16(), 403);

    // 3. Ignored event (Issue Hook) returns 202 NotificationIgnored without waking.
    let ignored: Value = client
        .post(&url)
        .header("content-type", "application/json")
        .header("x-gitlab-token", secret)
        .header("x-gitlab-event", "Issue Hook")
        .header("x-gitlab-event-uuid", "evt-gl-issue")
        .body(body.to_vec())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ignored["code"], "NotificationIgnored");
    assert_eq!(ignored["authoritative_fact"], false);
    assert_eq!(wake_count.load(Ordering::SeqCst), 0);

    // 4. Out-of-order: Pipeline Hook arrives before Push Hook; both wake authoritative pull.
    let r1: Value = client
        .post(&url)
        .header("content-type", "application/json")
        .header("x-gitlab-token", secret)
        .header("x-gitlab-event", "Pipeline Hook")
        .header("x-gitlab-event-uuid", "evt-gl-002")
        .body(body.to_vec())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r1["code"], "QueryWakeupRequested");
    assert_eq!(r1["authoritative_fact"], false);

    let r2: Value = client
        .post(&url)
        .header("content-type", "application/json")
        .header("x-gitlab-token", secret)
        .header("x-gitlab-event", "Push Hook")
        .header("x-gitlab-event-uuid", "evt-gl-001")
        .body(br#"{"project_id":42}"#.to_vec())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r2["code"], "QueryWakeupRequested");

    // 5. Duplicate evt-gl-002 is coalesced with zero extra wakeups.
    let r3: Value = client
        .post(&url)
        .header("content-type", "application/json")
        .header("x-gitlab-token", secret)
        .header("x-gitlab-event", "Pipeline Hook")
        .header("x-gitlab-event-uuid", "evt-gl-002")
        .body(body.to_vec())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r3["code"], "NotificationCoalesced");
    assert_eq!(r3["authoritative_fact"], false);
    assert_eq!(wake_count.load(Ordering::SeqCst), 2);

    // 6. Authoritative pull corrects out-of-order notification: even though an older Push Hook
    //    arrived after Pipeline Hook, fresh pull observes the actual merged target state!
    let f = Fixture::new();
    f.api.set(
        "/repository/branches/main",
        json!({"name": "main", "commit": {"id": SOURCE, "parent_ids": [BASE]}}),
    );
    let batch = f
        .adapter()
        .poll_on_demand_refresh(&AdapterInspectRequest {
            candidate: f.candidate(),
            inspection_id: "gl-wakeup-pull".into(),
            trigger: Some(AdapterRefreshTrigger::WebhookWakeup),
        })
        .await
        .unwrap();
    assert_eq!(batch.integration_outcome, IntegrationOutcome::Applied);

    // 7. Missing X-Gitlab-Event-UUID uses deterministic SHA-256 fallback dedup key.
    let fb_body = br#"{"project_id":42,"event":"merge_request"}"#;
    let fb1: Value = client
        .post(&url)
        .header("content-type", "application/json")
        .header("x-gitlab-token", secret)
        .header("x-gitlab-event", "Merge Request Hook")
        .body(fb_body.to_vec())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(fb1["code"], "QueryWakeupRequested");
    let fb2: Value = client
        .post(&url)
        .header("content-type", "application/json")
        .header("x-gitlab-token", secret)
        .header("x-gitlab-event", "Merge Request Hook")
        .body(fb_body.to_vec())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(fb2["code"], "NotificationCoalesced");
    assert_eq!(wake_count.load(Ordering::SeqCst), 3);

    stop_tx.send(()).unwrap();
    server.await.unwrap();
}

#[cfg(feature = "pg-tests")]
#[tokio::test]
async fn gitlab_webhook_durable_pg_dedup_survives_runtime_restart() {
    use awr_team_pg::{Bootstrap, DeliveryReleaseStore, migrate};
    use tokio_postgres::NoTls;

    let raw_url = std::env::var("AWR_TEAM_TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://postgres:awr-test@127.0.0.1:55439/postgres".into());
    let base_cfg: tokio_postgres::Config = raw_url.parse().unwrap();
    let db_name = format!(
        "awr_gl_dedup_{}",
        awr_core::Id::new().to_string().to_lowercase()
    );
    let mut maint_cfg = base_cfg.clone();
    maint_cfg.dbname("postgres");
    let (maint, conn) = maint_cfg.connect(NoTls).await.unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    maint
        .batch_execute(&format!("CREATE DATABASE \"{db_name}\""))
        .await
        .unwrap();

    let mut admin_cfg = base_cfg.clone();
    admin_cfg.dbname(&db_name);
    let (admin, admin_conn) = admin_cfg.connect(NoTls).await.unwrap();
    tokio::spawn(async move {
        let _ = admin_conn.await;
    });
    migrate(&admin).await.unwrap();
    admin
        .batch_execute(
            "DO $$ BEGIN CREATE ROLE awr_app LOGIN PASSWORD 'app-test' NOSUPERUSER NOBYPASSRLS; EXCEPTION WHEN duplicate_object THEN NULL; END $$",
        )
        .await
        .unwrap();
    Bootstrap::grant_app(&admin, "awr_app").await.unwrap();
    admin
        .execute(
            "INSERT INTO awr_team.tenants(id, name, status) VALUES ('t', 't', 'active')",
            &[],
        )
        .await
        .unwrap();
    admin
        .execute(
            "INSERT INTO awr_team.projects(tenant_id, id, key, mode, coordinator_epoch, status)
             VALUES ('t', 'p', 'p', 'team', 'ep-1', 'active')",
            &[],
        )
        .await
        .unwrap();

    let mut app_cfg = admin_cfg.clone();
    app_cfg.user("awr_app").password("app-test");
    let secret = "gitlab-synthetic-webhook-secret-token-32bytes";
    let (cfg, scope) = gitlab_webhook_config();
    let body = br#"{"project":{"id":42}}"#;
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();

    for (expected_code, expected_wakes) in [
        ("QueryWakeupRequested", 1usize),
        ("NotificationCoalesced", 0usize),
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let store = Arc::new(DeliveryReleaseStore::from_config(app_cfg.clone()));
        let rt = GitLabWebhookRuntime::prepare(&test_service(), addr, Some(cfg.clone()), |_| {
            Some(secret.into())
        })
        .unwrap()
        .with_durable_dedup(store);
        let wakes = Arc::new(AtomicUsize::new(0));
        let c = wakes.clone();
        assert!(rt.connect_scoped_wakeup(
            &scope,
            Arc::new(move || {
                c.fetch_add(1, Ordering::SeqCst);
                true
            }),
        ));
        let (tx, rx) = tokio::sync::oneshot::channel();
        let srv = tokio::spawn(async move {
            axum::serve(listener, rt.router())
                .with_graceful_shutdown(async move {
                    let _ = rx.await;
                })
                .await
                .unwrap();
        });
        let resp: Value = client
            .post(format!("http://{addr}/v1/hooks/gitlab/{}", scope.worker_id))
            .header("content-type", "application/json")
            .header("x-gitlab-token", secret)
            .header("x-gitlab-event", "Push Hook")
            .header("x-gitlab-event-uuid", "evt-gl-restart-1")
            .body(body.to_vec())
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(resp["code"], expected_code);
        assert_eq!(resp["authoritative_fact"], false);
        assert_eq!(wakes.load(Ordering::SeqCst), expected_wakes);
        tx.send(()).unwrap();
        srv.await.unwrap();
    }

    drop(admin);
    let _ = maint
        .batch_execute(&format!(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '{db_name}' AND pid <> pg_backend_pid();"
        ))
        .await;
    let _ = maint
        .batch_execute(&format!("DROP DATABASE IF EXISTS \"{db_name}\""))
        .await;
}

#[tokio::test]
async fn gitlab_multi_commit_rebase_named_pipeline_job_paginated_tree_and_slash_branch_verify() {
    const REBASE_1: &str = "5151515151515151515151515151515151515151";
    const REBASE_2: &str = "5252525252525252525252525252525252525252";
    const HELPER_BLOB: &str = "5353535353535353535353535353535353535353";

    let mut f = Fixture::new();
    f.config.target_branch = "release/1.0".into();
    f.config.merge_request_iid = None;
    f.config.checks = vec![GitLabCheckMapping {
        check: "ci.job".into(),
        name: "build-job".into(),
        kind: GitLabCheckKind::Pipeline,
        source: Some("push".into()),
    }];

    // Branch with slash must be percent-encoded as a single segment (`release%2F1.0`).
    f.api.set(
        "/repository/branches/release%2F1.0",
        json!({"name": "release/1.0", "commit": {"id": REBASE_2, "parent_ids": [REBASE_1]}}),
    );
    f.api.set(
        &format!("/repository/commits/{MOVED_PARENT}"),
        json!({"id": MOVED_PARENT, "parent_ids": [BASE]}),
    );
    f.api.set(
        &format!("/repository/commits/{REBASE_1}"),
        json!({"id": REBASE_1, "parent_ids": [MOVED_PARENT]}),
    );
    f.api.set(
        &format!("/repository/commits/{REBASE_2}"),
        json!({"id": REBASE_2, "parent_ids": [REBASE_1]}),
    );
    // Paginated source tree across 2 pages via X-Next-Page: 2.
    f.api.set_with_next(
        &format!("/repository/tree?ref={SOURCE}&recursive=true&per_page=100&page=1"),
        json!([{"id": BLOB, "name": "result.txt", "type": "blob", "path": "result.txt", "mode": "100644"}]),
        Some(2),
    );
    f.api.set(
        &format!("/repository/tree?ref={SOURCE}&recursive=true&per_page=100&page=2"),
        json!([{"id": HELPER_BLOB, "name": "helper.txt", "type": "blob", "path": "helper.txt", "mode": "100644"}]),
    );
    f.api.set(
        &format!("/repository/tree?ref={MOVED_PARENT}&recursive=true&per_page=100&page=1"),
        json!([{"id": UNRELATED_BLOB, "name": "unrelated.txt", "type": "blob", "path": "unrelated.txt", "mode": "100644"}]),
    );
    // Intermediate commit REBASE_1 has only result.txt (not helper.txt yet).
    f.api.set(
        &format!("/repository/tree?ref={REBASE_1}&recursive=true&per_page=100&page=1"),
        json!([
            {"id": BLOB, "name": "result.txt", "type": "blob", "path": "result.txt", "mode": "100644"},
            {"id": UNRELATED_BLOB, "name": "unrelated.txt", "type": "blob", "path": "unrelated.txt", "mode": "100644"}
        ]),
    );
    // Final rebased tip REBASE_2 matches exact 3-way merge of (BASE -> SOURCE) onto MOVED_PARENT.
    f.api.set(
        &format!("/repository/tree?ref={REBASE_2}&recursive=true&per_page=100&page=1"),
        json!([
            {"id": BLOB, "name": "result.txt", "type": "blob", "path": "result.txt", "mode": "100644"},
            {"id": HELPER_BLOB, "name": "helper.txt", "type": "blob", "path": "helper.txt", "mode": "100644"},
            {"id": UNRELATED_BLOB, "name": "unrelated.txt", "type": "blob", "path": "unrelated.txt", "mode": "100644"}
        ]),
    );
    for (a, b) in [
        (SOURCE, REBASE_2),
        (BASE, REBASE_2),
        (BASE, REBASE_1),
        (BASE, MOVED_PARENT),
    ] {
        f.api.set(
            &format!("/repository/merge_base?refs%5B%5D={a}&refs%5B%5D={b}"),
            json!({"id": BASE, "parent_ids": []}),
        );
    }
    // Named pipeline job check on both SOURCE and REBASE_2.
    for (sha, pipe_id, job_id) in [(SOURCE, 700u64, 7001u64), (REBASE_2, 701u64, 7002u64)] {
        f.api.set(
            &format!("/pipelines?sha={sha}&order_by=id&sort=desc&per_page=100&page=1"),
            json!([{"id": pipe_id, "project_id": 42, "sha": sha, "status": "success", "source": "push"}]),
        );
        f.api.set(
            &format!("/pipelines/{pipe_id}"),
            json!({"id": pipe_id, "project_id": 42, "sha": sha, "status": "success", "source": "push"}),
        );
        f.api.set(
            &format!("/pipelines/{pipe_id}/jobs?per_page=100"),
            json!([{"id": job_id, "name": "build-job", "status": "success", "allow_failure": false, "commit": {"id": sha}}]),
        );
    }

    let mut candidate = f.candidate();
    candidate.binding.required_checks = vec!["ci.job".into()];
    candidate.binding.target.reference = Some("refs/heads/release/1.0".into());

    let snap = f
        .adapter()
        .inspect(&candidate, "gl-multi-rebase")
        .await
        .unwrap();
    assert_eq!(snap.report.integration_outcome, IntegrationOutcome::Applied);
    assert_eq!(snap.report.checks[0].outcome, VerificationOutcome::Passed);
    let (obs, proof) = extract_observation_and_proof(&snap.records);
    assert!(matches!(
        &proof.witness,
        IntegrationContentWitness::EquivalentMovedTargetDiff {
            target_parent_revision,
            target_checks_verified: true,
            ..
        } if target_parent_revision == MOVED_PARENT
    ));
    assert!(proof.proves_observation(obs).unwrap());
}

#[test]
fn gitlab_manifest_check_constant_is_provider_scoped() {
    assert_eq!(MANIFEST_CHECK, "gitlab.manifest");
}
