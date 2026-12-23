//! Integration tests for `GiteaAdapter` (`provider_id = "gitea"`, covering Gitea &
//! Forgejo) and `GiteaWebhookRuntime` covering normal PR observation, rewritten
//! squash/rebase moved-target content proofs, commit status checks & stale SHA
//! rejection, release/tag observation, pull-only refresh recovery, and HMAC webhook
//! verification & deduplication.

use awr_server::{
    delivery_adapter::{
        AdapterContentRequest, AdapterInspectRequest, AdapterRefreshTrigger, AdapterReleaseRequest,
        DeliveryAdapter, DeliveryAdapterError, GiteaAdapter, GiteaCheckMapping, GiteaConfig,
        GiteaError, GiteaResponse, GiteaTransport, gitea::MANIFEST_CHECK, local_git::ArtifactState,
    },
    service::{
        ProjectBinding, ServiceConfig,
        gitea_webhook::{
            GiteaWakeScope, GiteaWebhookConfig, GiteaWebhookRuntime, GiteaWebhookSpec,
        },
    },
};
use awr_team::{delivery::*, *};
use base64::{Engine, engine::general_purpose::STANDARD};
use ring::hmac;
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
const SOURCE_TREE: &str = "cccccccccccccccccccccccccccccccccccccccc";
const BLOB: &str = "dddddddddddddddddddddddddddddddddddddddd";
const REWRITTEN: &str = "1111111111111111111111111111111111111111";
const BASE_TREE: &str = "2222222222222222222222222222222222222222";
const MOVED_PARENT: &str = "4444444444444444444444444444444444444444";
const MOVED_PARENT_TREE: &str = "5555555555555555555555555555555555555555";
const SQUASH_COMMIT: &str = "6666666666666666666666666666666666666666";
const SQUASH_TREE: &str = "7777777777777777777777777777777777777777";
const UNRELATED_BLOB: &str = "8888888888888888888888888888888888888888";
const MERGE_COMMIT: &str = "9999999999999999999999999999999999999999";
const BYTES: &[u8] = b"verified gitea output\n";

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn hmac_hex(body: &[u8], secret: &str) -> String {
    let tag = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes()), body);
    tag.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

#[derive(Default)]
struct MockState {
    calls: Vec<String>,
    replies: BTreeMap<String, VecDeque<(u16, Vec<u8>)>>,
    delay_ms: u64,
}

#[derive(Default)]
struct MockGiteaApi(Mutex<MockState>);

impl MockGiteaApi {
    fn set(&self, route: &str, value: Value) {
        self.raw(route, 200, serde_json::to_vec(&value).unwrap());
    }

    fn raw(&self, route: &str, status: u16, body: Vec<u8>) {
        self.0
            .lock()
            .unwrap()
            .replies
            .insert(route.into(), VecDeque::from([(status, body)]));
    }

    fn sequence(&self, route: &str, values: Vec<Value>) {
        self.0.lock().unwrap().replies.insert(
            route.into(),
            values
                .into_iter()
                .map(|v| (200, serde_json::to_vec(&v).unwrap()))
                .collect(),
        );
    }

    fn calls(&self) -> usize {
        self.0.lock().unwrap().calls.len()
    }
}

impl GiteaTransport for MockGiteaApi {
    fn get(&self, url: &Url, _: Duration, _: usize) -> Result<GiteaResponse, GiteaError> {
        assert_eq!(url.scheme(), "https");
        assert_eq!(url.host_str(), Some("gitea.example"));
        let prefix = "/api/v1/repos/acme/demo";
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
        let (status, body, delay) = {
            let mut state = self.0.lock().unwrap();
            state.calls.push(route.clone());
            let delay = state.delay_ms;
            if let Some(replies) = state.replies.get_mut(&route) {
                let (s, b) = if replies.len() > 1 {
                    replies.pop_front().unwrap()
                } else {
                    replies.front().unwrap().clone()
                };
                (s, b, delay)
            } else {
                let default_value: Option<Value> = match route.as_str() {
                    "" => Some(json!({
                        "id": 7,
                        "full_name": "acme/demo",
                        "archived": false
                    })),
                    "/branches/main" => Some(json!({
                        "name": "main",
                        "commit": {"id": BASE}
                    })),
                    "/pulls/11" => Some(json!({
                        "number": 11,
                        "state": "open",
                        "merged": false,
                        "merge_commit_sha": null,
                        "head": {"sha": SOURCE, "repo": {"id": 7}},
                        "base": {"sha": BASE, "ref": "main", "repo": {"id": 7}}
                    })),
                    "/pulls/11/reviews?limit=50&page=1" => Some(json!([
                        {
                            "id": 501,
                            "user": {"id": 12, "login": "alice"},
                            "state": "APPROVED",
                            "commit_id": SOURCE,
                            "stale": false,
                            "dismissed": false
                        }
                    ])),
                    "/git/commits/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" => Some(json!({
                        "sha": SOURCE,
                        "commit": {"tree": {"sha": SOURCE_TREE}},
                        "parents": [{"sha": BASE}]
                    })),
                    "/git/commits/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb" => Some(json!({
                        "sha": BASE,
                        "commit": {"tree": {"sha": BASE_TREE}},
                        "parents": []
                    })),
                    "/git/commits/1111111111111111111111111111111111111111" => Some(json!({
                        "sha": REWRITTEN,
                        "commit": {"tree": {"sha": SOURCE_TREE}},
                        "parents": [{"sha": BASE}]
                    })),
                    "/git/trees/2222222222222222222222222222222222222222" => Some(json!({
                        "sha": BASE_TREE,
                        "truncated": false,
                        "tree": []
                    })),
                    "/git/trees/cccccccccccccccccccccccccccccccccccccccc" => Some(json!({
                        "sha": SOURCE_TREE,
                        "truncated": false,
                        "tree": [
                            {"path": "result.txt", "type": "blob", "mode": "100644", "sha": BLOB, "size": BYTES.len()}
                        ]
                    })),
                    "/git/blobs/dddddddddddddddddddddddddddddddddddddddd" => Some(json!({
                        "sha": BLOB,
                        "size": BYTES.len(),
                        "encoding": "base64",
                        "content": STANDARD.encode(BYTES)
                    })),
                    r if r == format!("/commits/{SOURCE}/status") => Some(json!({
                        "state": "success",
                        "sha": SOURCE,
                        "total_count": 1,
                        "statuses": [
                            {"id": 77, "status": "success", "context": "ci/build", "creator": {"id": 5}}
                        ]
                    })),
                    r if r == format!("/compare/{SOURCE}...{BASE}") => Some(json!({
                        "total_commits": 0,
                        "commits": [],
                        "merge_base": BASE
                    })),
                    r if r == format!("/compare/{BASE}...{SOURCE}") => Some(json!({
                        "total_commits": 1,
                        "commits": [{"sha": SOURCE}],
                        "merge_base": BASE
                    })),
                    r if r == format!("/compare/{SOURCE}...{REWRITTEN}") => Some(json!({
                        "total_commits": 1,
                        "commits": [{"sha": REWRITTEN}],
                        "merge_base": BASE
                    })),
                    r if r == format!("/compare/{BASE}...{REWRITTEN}") => Some(json!({
                        "total_commits": 1,
                        "commits": [{"sha": REWRITTEN}],
                        "merge_base": BASE
                    })),
                    _ => None,
                };
                match default_value {
                    Some(v) => (200, serde_json::to_vec(&v).unwrap(), delay),
                    None => (404, Vec::new(), delay),
                }
            }
        };
        if delay > 0 {
            std::thread::sleep(Duration::from_millis(delay));
        }
        Ok(GiteaResponse { status, body })
    }
}

struct Fixture {
    root: PathBuf,
    config: GiteaConfig,
    api: Arc<MockGiteaApi>,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("awr-gitea-fixture-{}", awr_core::Id::new()));
        fs::create_dir(&root).unwrap();
        let config = GiteaConfig {
            version: 1,
            adapter_id: "gitea-test".into(),
            connector_id: "gitea-observer".into(),
            tenant_id: "t".into(),
            project_id: "p".into(),
            workstream_id: awr_core::Id::from(1).to_string(),
            work_id: "W-1".into(),
            resource: "repo:gitea-demo".into(),
            api_base_url: "https://gitea.example/api/v1".into(),
            repository_id: 7,
            owner: "acme".into(),
            repository: "demo".into(),
            target_branch: "main".into(),
            pull_number: Some(11),
            checks: vec![GiteaCheckMapping {
                check: "ci.build".into(),
                context: "ci/build".into(),
                creator_id: Some(5),
            }],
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
            api: Arc::new(MockGiteaApi::default()),
        }
    }

    fn adapter(&self) -> GiteaAdapter {
        GiteaAdapter::from_transport(self.config.clone(), self.api.clone()).unwrap()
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
                candidate_id: RequestId::new("cand-gt-1").unwrap(),
                candidate_version: "1".into(),
                contract_hash: "e".repeat(64),
                manifest_digest: manifest.digest().unwrap(),
                source_revision: Some(RevisionRef {
                    resource: self.config.resource.clone(),
                    format: RevisionFormat::GitSha1,
                    value: SOURCE.into(),
                }),
                source_fetch_ref: None,
                required_checks: vec!["ci.build".into()],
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
async fn gitea_normal_pr_observation_records_verified_approved_merged_and_release_without_granting_authority()
 {
    let f = Fixture::new();
    let adapter = f.adapter();
    assert_eq!(adapter.provider_id(), "gitea");
    assert!(!adapter.capabilities().integration_requests);
    assert!(adapter.capabilities().change_requests);
    assert!(adapter.capabilities().polling);

    // 1. Open PR with passing commit status and external review approval -> Pending, NEVER ReviewDecision.
    let pre = adapter.inspect(&f.candidate(), "gt-open").await.unwrap();
    assert_eq!(pre.report.manifest_outcome, VerificationOutcome::Passed);
    assert_eq!(pre.report.source_artifacts[0].state, ArtifactState::Passed);
    assert_eq!(pre.report.checks[0].outcome, VerificationOutcome::Passed);
    let pr = pre.report.pull.as_ref().unwrap();
    assert_eq!(pr.number, 11);
    assert!(!pr.merged);
    assert!(pr.reviews.as_ref().unwrap().approved);
    assert_eq!(pr.reviews.as_ref().unwrap().approvals_count, 1);
    assert_eq!(pre.report.integration_outcome, IntegrationOutcome::Pending);
    for env in &pre.records {
        env.validate().unwrap();
        assert!(!matches!(
            env.record,
            DeliveryRecord::ReviewDecision(_) | DeliveryRecord::IntegrationRequest(_)
        ));
    }

    // 2. Merged exact revision -> Applied + ExactRevision.
    f.api.set(
        "/branches/main",
        json!({"name": "main", "commit": {"id": SOURCE}}),
    );
    f.api.set(
        "/pulls/11",
        json!({
            "number": 11, "state": "closed", "merged": true, "merge_commit_sha": SOURCE,
            "head": {"sha": SOURCE, "repo": {"id": 7}},
            "base": {"sha": BASE, "ref": "main", "repo": {"id": 7}}
        }),
    );
    let merged = adapter.inspect(&f.candidate(), "gt-merged").await.unwrap();
    assert_eq!(
        merged.report.integration_outcome,
        IntegrationOutcome::Applied
    );
    assert_eq!(
        merged.report.target_artifacts[0].state,
        ArtifactState::Passed
    );
    assert!(merged.report.pull.as_ref().unwrap().merged);
    // Restarting adapter reuses the digest-bound cached report with zero extra API calls.
    let calls_after_merged = f.api.calls();
    let cached = f
        .adapter()
        .inspect(&f.candidate(), "gt-merged")
        .await
        .unwrap();
    assert_eq!(cached.report_artifact, merged.report_artifact);
    assert_eq!(f.api.calls(), calls_after_merged);
    let (obs, proof) = extract_observation_and_proof(&merged.records);
    assert_eq!(proof.witness, IntegrationContentWitness::ExactRevision);
    assert!(proof.proves_observation(obs).unwrap());

    // 3. Standard 2-parent merge commit with reverse-compare (no merge_base field!) -> RetainedAncestorArtifacts.
    f.api.set(
        "/branches/main",
        json!({"name": "main", "commit": {"id": MERGE_COMMIT}}),
    );
    f.api.set(
        &format!("/git/commits/{MERGE_COMMIT}"),
        json!({
            "sha": MERGE_COMMIT,
            "commit": {"tree": {"sha": SQUASH_TREE}},
            "parents": [{"sha": MOVED_PARENT}, {"sha": SOURCE}]
        }),
    );
    f.api.set(
        &format!("/git/trees/{SQUASH_TREE}"),
        json!({
            "sha": SQUASH_TREE,
            "truncated": false,
            "tree": [
                {"path": "result.txt", "type": "blob", "mode": "100644", "sha": BLOB, "size": BYTES.len()},
                {"path": "unrelated.txt", "type": "blob", "mode": "100644", "sha": UNRELATED_BLOB, "size": 5}
            ]
        }),
    );
    // Gitea 1.21 style compare responses without `merge_base` field:
    f.api.set(
        &format!("/compare/{SOURCE}...{MERGE_COMMIT}"),
        json!({"total_commits": 1, "commits": [{"sha": MERGE_COMMIT}]}),
    );
    f.api.set(
        &format!("/compare/{MERGE_COMMIT}...{SOURCE}"),
        json!({"total_commits": 0, "commits": []}),
    );
    f.api.set(
        &format!("/compare/{BASE}...{MERGE_COMMIT}"),
        json!({"total_commits": 2, "commits": [{"sha": MOVED_PARENT}, {"sha": MERGE_COMMIT}]}),
    );
    f.api.set(
        &format!("/compare/{MERGE_COMMIT}...{BASE}"),
        json!({"total_commits": 0, "commits": []}),
    );
    let anc = adapter
        .inspect(&f.candidate(), "gt-merge-commit")
        .await
        .unwrap();
    assert_eq!(anc.report.integration_outcome, IntegrationOutcome::Applied);
    let (anc_obs, anc_proof) = extract_observation_and_proof(&anc.records);
    assert_eq!(
        anc_proof.witness,
        IntegrationContentWitness::RetainedAncestorArtifacts
    );
    assert!(anc_proof.proves_observation(anc_obs).unwrap());

    // 4. Release & tag observation via observe_release (draft skipped, prerelease skipped on prod).
    let asset_digest = sha256_hex(b"gitea-release-tarball-v1.2.0");
    f.api.set(
        "/releases?limit=20&page=1",
        json!([
            {"id": 302, "tag_name": "v1.3.0-rc1", "draft": false, "prerelease": true, "assets": [{"sha256": sha256_hex(b"rc")}]},
            {"id": 303, "tag_name": "v1.4.0-draft", "draft": true, "prerelease": false, "assets": []},
            {"id": 301, "tag_name": "v1.2.0", "draft": false, "prerelease": false, "assets": [{"id": 1, "name": "app.tgz", "sha256": asset_digest}]}
        ]),
    );
    f.api.set(
        "/tags/v1.2.0",
        json!({"name": "v1.2.0", "commit": {"sha": MERGE_COMMIT}}),
    );
    f.api.set(
        &format!("/commits/{MERGE_COMMIT}/status"),
        json!({"state": "success", "sha": MERGE_COMMIT, "total_count": 1, "statuses": []}),
    );
    let prod_release = adapter
        .observe_release(&AdapterReleaseRequest {
            work_id: "W-1".into(),
            target_environment: "production".into(),
            expected_artifact_digest: Some(asset_digest.clone()),
            trigger: None,
        })
        .await
        .unwrap()
        .expect("expected production release");
    assert_eq!(prod_release.provider_id, "gitea");
    assert_eq!(prod_release.release_version, "v1.2.0");
    assert_eq!(prod_release.artifact_digest, asset_digest);
    assert_eq!(prod_release.post_release_check_status, "passed");
    assert!(prod_release.automatically_verified);
    assert_eq!(
        prod_release.delivery_receipt_ref,
        "gitea-release:7:production:301"
    );

    // Staging environment CAN observe the newer prerelease v1.3.0-rc1.
    f.api.set(
        "/tags/v1.3.0-rc1",
        json!({"name": "v1.3.0-rc1", "commit": {"sha": SOURCE}}),
    );
    let staging_release = adapter
        .observe_release(&AdapterReleaseRequest {
            work_id: "W-1".into(),
            target_environment: "staging".into(),
            expected_artifact_digest: None,
            trigger: None,
        })
        .await
        .unwrap()
        .expect("expected staging prerelease");
    assert_eq!(staging_release.release_version, "v1.3.0-rc1");

    // Mismatched expected_artifact_digest fails closed.
    assert_eq!(
        adapter
            .observe_release(&AdapterReleaseRequest {
                work_id: "W-1".into(),
                target_environment: "production".into(),
                expected_artifact_digest: Some("0".repeat(64)),
                trigger: None,
            })
            .await
            .unwrap_err(),
        DeliveryAdapterError::PreconditionsChanged
    );
}

#[tokio::test]
async fn gitea_rewritten_squash_and_moved_target_content_equivalence_verifies_and_rejects_tamper() {
    // Case A: Squash onto unchanged base -> MatchingCompleteSnapshots.
    {
        let f = Fixture::new();
        f.api.set(
            "/branches/main",
            json!({"name": "main", "commit": {"id": REWRITTEN}}),
        );
        let snap = f
            .adapter()
            .inspect(&f.candidate(), "gt-same-tree")
            .await
            .unwrap();
        assert_eq!(snap.report.integration_outcome, IntegrationOutcome::Applied);
        let (obs, proof) = extract_observation_and_proof(&snap.records);
        assert!(matches!(
            proof.witness,
            IntegrationContentWitness::MatchingCompleteSnapshots { .. }
        ));
        assert!(proof.proves_observation(obs).unwrap());
    }

    let setup_moved_squash = |f: &Fixture| {
        f.api.set(
            "/branches/main",
            json!({"name": "main", "commit": {"id": SQUASH_COMMIT}}),
        );
        f.api.set(
            &format!("/git/commits/{MOVED_PARENT}"),
            json!({
                "sha": MOVED_PARENT,
                "commit": {"tree": {"sha": MOVED_PARENT_TREE}},
                "parents": [{"sha": BASE}]
            }),
        );
        f.api.set(
            &format!("/git/trees/{MOVED_PARENT_TREE}"),
            json!({
                "sha": MOVED_PARENT_TREE,
                "truncated": false,
                "tree": [
                    {"path": "unrelated.txt", "type": "blob", "mode": "100644", "sha": UNRELATED_BLOB, "size": 5}
                ]
            }),
        );
        f.api.set(
            &format!("/git/commits/{SQUASH_COMMIT}"),
            json!({
                "sha": SQUASH_COMMIT,
                "commit": {"tree": {"sha": SQUASH_TREE}},
                "parents": [{"sha": MOVED_PARENT}]
            }),
        );
        f.api.set(
            &format!("/git/trees/{SQUASH_TREE}"),
            json!({
                "sha": SQUASH_TREE,
                "truncated": false,
                "tree": [
                    {"path": "result.txt", "type": "blob", "mode": "100644", "sha": BLOB, "size": BYTES.len()},
                    {"path": "unrelated.txt", "type": "blob", "mode": "100644", "sha": UNRELATED_BLOB, "size": 5}
                ]
            }),
        );
        f.api.set(
            &format!("/compare/{SOURCE}...{SQUASH_COMMIT}"),
            json!({"merge_base": BASE, "status": "diverged"}),
        );
        f.api.set(
            &format!("/compare/{BASE}...{SQUASH_COMMIT}"),
            json!({"merge_base": BASE, "status": "ahead"}),
        );
        f.api.set(
            &format!("/compare/{BASE}...{MOVED_PARENT}"),
            json!({"merge_base": BASE, "status": "ahead"}),
        );
    };

    // Case B: Missing target-branch CI blocks Applied.
    {
        let f = Fixture::new();
        setup_moved_squash(&f);
        let snap = f
            .adapter()
            .inspect(&f.candidate(), "gt-no-target-ci")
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

    // Case C: Passing target-branch CI verifies cleanly through DeliveryAdapter trait.
    {
        let f = Fixture::new();
        setup_moved_squash(&f);
        f.api.set(
            &format!("/commits/{SQUASH_COMMIT}/status"),
            json!({
                "state": "success",
                "sha": SQUASH_COMMIT,
                "total_count": 1,
                "statuses": [
                    {"id": 99, "status": "success", "context": "ci/build", "creator": {"id": 5}}
                ]
            }),
        );
        let adapter = f.adapter();
        let candidate = f.candidate();
        let snap = adapter.inspect(&candidate, "gt-moved-ok").await.unwrap();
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

        let expected = RevisionRef {
            resource: f.config.resource.clone(),
            format: RevisionFormat::GitSha1,
            value: SQUASH_COMMIT.into(),
        };
        let trait_proof = adapter
            .verify_integration_content(&AdapterContentRequest {
                candidate,
                inspection_id: "gt-moved-ok".into(),
                expected_result_revision: Some(expected),
            })
            .await
            .unwrap();
        assert_eq!(trait_proof.witness.kind(), "equivalent_moved_target_diff");
    }

    // Case D: Tampered extra file fails closed EVEN WHEN target CI passes.
    {
        let f = Fixture::new();
        setup_moved_squash(&f);
        f.api.set(
            &format!("/commits/{SQUASH_COMMIT}/status"),
            json!({
                "state": "success",
                "sha": SQUASH_COMMIT,
                "total_count": 1,
                "statuses": [
                    {"id": 100, "status": "success", "context": "ci/build", "creator": {"id": 5}}
                ]
            }),
        );
        f.api.set(
            &format!("/git/trees/{SQUASH_TREE}"),
            json!({
                "sha": SQUASH_TREE,
                "truncated": false,
                "tree": [
                    {"path": "result.txt", "type": "blob", "mode": "100644", "sha": BLOB, "size": BYTES.len()},
                    {"path": "unrelated.txt", "type": "blob", "mode": "100644", "sha": UNRELATED_BLOB, "size": 5},
                    {"path": "sneaky.txt", "type": "blob", "mode": "100644", "sha": UNRELATED_BLOB, "size": 5}
                ]
            }),
        );
        let snap = f
            .adapter()
            .inspect(&f.candidate(), "gt-tampered")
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
async fn gitea_status_failures_pending_wrong_creator_and_stale_sha_are_rejected() {
    // 1. Failure & pending status outcomes.
    for (status, expected) in [
        ("failure", VerificationOutcome::Failed),
        ("error", VerificationOutcome::Failed),
        ("pending", VerificationOutcome::Running),
        ("warning", VerificationOutcome::Unknown),
    ] {
        let f = Fixture::new();
        f.api.set(
            &format!("/commits/{SOURCE}/status"),
            json!({
                "state": status,
                "sha": SOURCE,
                "total_count": 1,
                "statuses": [{"id": 77, "status": status, "context": "ci/build", "creator": {"id": 5}}]
            }),
        );
        let snap = f
            .adapter()
            .inspect(&f.candidate(), &format!("gt-status-{status}"))
            .await
            .unwrap();
        assert_eq!(snap.report.checks[0].outcome, expected);
    }

    // 2. Wrong creator_id fails closed as Unknown.
    let f_creator = Fixture::new();
    f_creator.api.set(
        &format!("/commits/{SOURCE}/status"),
        json!({
            "state": "success",
            "sha": SOURCE,
            "total_count": 1,
            "statuses": [{"id": 77, "status": "success", "context": "ci/build", "creator": {"id": 999}}]
        }),
    );
    assert_eq!(
        f_creator
            .adapter()
            .inspect(&f_creator.candidate(), "gt-wrong-creator")
            .await
            .unwrap()
            .report
            .checks[0]
            .outcome,
        VerificationOutcome::Unknown
    );

    // 3. Stale head SHA in commit status -> InvalidResponse.
    let f_stale = Fixture::new();
    f_stale.api.set(
        &format!("/commits/{SOURCE}/status"),
        json!({
            "state": "success",
            "sha": BASE,
            "total_count": 1,
            "statuses": [{"id": 77, "status": "success", "context": "ci/build", "creator": {"id": 5}}]
        }),
    );
    assert_eq!(
        f_stale
            .adapter()
            .inspect(&f_stale.candidate(), "gt-stale-sha")
            .await
            .unwrap_err(),
        GiteaError::InvalidResponse
    );
    assert_eq!(f_stale.files(), 0);

    // 4. Mid-inspection status mutation fails closed as Unknown.
    let f_drift = Fixture::new();
    f_drift.api.sequence(
        &format!("/commits/{SOURCE}/status"),
        vec![
            json!({"state": "success", "sha": SOURCE, "total_count": 1, "statuses": [{"id": 77, "status": "success", "context": "ci/build", "creator": {"id": 5}}]}),
            json!({"state": "failure", "sha": SOURCE, "total_count": 1, "statuses": [{"id": 77, "status": "failure", "context": "ci/build", "creator": {"id": 5}}]}),
        ],
    );
    assert_eq!(
        f_drift
            .adapter()
            .inspect(&f_drift.candidate(), "gt-status-drift")
            .await
            .unwrap()
            .report
            .checks[0]
            .outcome,
        VerificationOutcome::Unknown
    );
}

#[tokio::test]
async fn gitea_webhook_disabled_pull_only_refresh_recovers_missed_merge() {
    let f = Fixture::new();
    let candidate = f.candidate();
    let adapter = f.adapter();
    let dyn_adapter: &dyn DeliveryAdapter = &adapter;

    let req = AdapterInspectRequest {
        candidate: candidate.clone(),
        inspection_id: "gt-pull-only".into(),
        trigger: Some(AdapterRefreshTrigger::PreMerge),
    };
    let before = dyn_adapter.poll_on_demand_refresh(&req).await.unwrap();
    assert_eq!(before.provider_id, "gitea");
    assert_eq!(before.integration_outcome, IntegrationOutcome::Pending);

    f.api.set(
        "/branches/main",
        json!({"name": "main", "commit": {"id": SOURCE}}),
    );
    let after = dyn_adapter.poll_on_demand_refresh(&req).await.unwrap();
    assert_eq!(after.integration_outcome, IntegrationOutcome::Applied);
    assert_ne!(before.inspection_id, after.inspection_id);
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
async fn gitea_provider_errors_and_config_validation_fail_closed() {
    for (status, expected) in [
        (401, GiteaError::ProviderAuthorizationUnavailable),
        (403, GiteaError::ProviderAuthorizationUnavailable),
        (429, GiteaError::RateLimited),
        (500, GiteaError::ProviderUnavailable),
    ] {
        let f = Fixture::new();
        f.api
            .raw("", status, b"raw-gitea-secret-error-body".to_vec());
        let err = f
            .adapter()
            .inspect(&f.candidate(), "gt-err")
            .await
            .unwrap_err();
        assert_eq!(err, expected);
        assert!(!format!("{err:?}").contains("raw-gitea-secret"));
        assert_eq!(f.files(), 0);
    }

    let f = Fixture::new();
    let mut subpath_cfg = f.config.clone();
    subpath_cfg.api_base_url = "https://gitea.example/git/api/v1".into();
    assert!(GiteaAdapter::from_transport(subpath_cfg, f.api.clone()).is_ok());

    for bad_url in [
        "http://gitea.example/api/v1",
        "https://user:pass@gitea.example/api/v1",
        "https://gitea.example/api/v2",
        "https://gitea.example/api/v1?token=leak",
    ] {
        let mut cfg = f.config.clone();
        cfg.api_base_url = bad_url.into();
        assert!(matches!(
            GiteaAdapter::from_transport(cfg, f.api.clone()),
            Err(GiteaError::InvalidConfiguration)
        ));
    }
    assert_eq!(f.api.calls(), 0);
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

fn gitea_webhook_config() -> (GiteaWebhookConfig, GiteaWakeScope) {
    let scope = GiteaWakeScope {
        worker_id: "gitea-worker-1".into(),
        project: "team".into(),
        tenant_id: "t".into(),
        project_id: "p".into(),
        workstream_id: awr_core::Id::from(1).to_string(),
        work_id: "W-1".into(),
        connector_id: "gitea-observer".into(),
        resource: "repo:gitea-demo".into(),
        repository_id: 7,
    };
    let cfg = GiteaWebhookConfig {
        version: 1,
        max_body_bytes: 65536,
        hooks: vec![GiteaWebhookSpec {
            worker_id: scope.worker_id.clone(),
            project: scope.project.clone(),
            workstream_id: scope.workstream_id.clone(),
            work_id: scope.work_id.clone(),
            connector_id: scope.connector_id.clone(),
            resource: scope.resource.clone(),
            repository_id: scope.repository_id,
            secret_env: "SYNTHETIC_GITEA_HOOK_SECRET".into(),
        }],
    };
    (cfg, scope)
}

#[tokio::test]
async fn gitea_webhook_verifies_hmac_deduplicates_and_handles_forgejo_and_out_of_order_deliveries()
{
    let secret = "gitea-synthetic-hmac-secret-key-32bytes-long";
    let (cfg, scope) = gitea_webhook_config();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let runtime =
        GiteaWebhookRuntime::prepare(&test_service(), addr, Some(cfg), |_| Some(secret.into()))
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
    let url = format!("http://{addr}/v1/hooks/gitea/{}", scope.worker_id);
    let body = br#"{"repository":{"id":7},"action":"synchronized"}"#;
    let sig = hmac_hex(body, secret);

    // 1. Forged signature rejected (403) and secret never leaked.
    let bad = client
        .post(&url)
        .header("content-type", "application/json")
        .header(
            "x-gitea-signature",
            hmac_hex(body, "different-secret-key-for-testing-only"),
        )
        .header("x-gitea-delivery", "gt-bad")
        .header("x-gitea-event", "push")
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

    // 2. Mixed valid X-Gitea-Signature + forged X-Hub-Signature-256 rejected (403).
    let mixed = client
        .post(&url)
        .header("content-type", "application/json")
        .header("x-gitea-signature", &sig)
        .header("x-hub-signature-256", format!("sha256={}", "0".repeat(64)))
        .header("x-gitea-delivery", "gt-mixed")
        .header("x-gitea-event", "push")
        .body(body.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(mixed.status().as_u16(), 403);

    // 3. Wrong repository ID rejected (403).
    let wrong_repo_body = br#"{"repository":{"id":999}}"#;
    let wrong_repo = client
        .post(&url)
        .header("content-type", "application/json")
        .header("x-gitea-signature", hmac_hex(wrong_repo_body, secret))
        .header("x-gitea-delivery", "gt-wrong-repo")
        .header("x-gitea-event", "push")
        .body(wrong_repo_body.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_repo.status().as_u16(), 403);

    // 4. Out-of-order deliveries: status arrives before push (one via X-Gitea-Signature, one via Forgejo + X-Hub-Signature-256).
    let r1: Value = client
        .post(&url)
        .header("content-type", "application/json")
        .header("x-gitea-signature", &sig)
        .header("x-hub-signature-256", format!("sha256={sig}"))
        .header("x-gitea-delivery", "gt-evt-002")
        .header("x-gitea-event", "status")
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
        .header("x-forgejo-signature", &sig)
        .header("x-forgejo-delivery", "gt-evt-001")
        .header("x-forgejo-event", "push")
        .body(body.to_vec())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r2["code"], "QueryWakeupRequested");

    // 5. Duplicate delivery gt-evt-002 coalesced with zero extra wakeups.
    let r3: Value = client
        .post(&url)
        .header("content-type", "application/json")
        .header("x-gitea-signature", &sig)
        .header("x-gitea-delivery", "gt-evt-002")
        .header("x-gitea-event", "status")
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

    // 6. Ignored event (issues) returns 202 NotificationIgnored without waking.
    let ignored: Value = client
        .post(&url)
        .header("content-type", "application/json")
        .header("x-gitea-signature", &sig)
        .header("x-gitea-delivery", "gt-evt-ignored")
        .header("x-gitea-event", "issues")
        .body(body.to_vec())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ignored["code"], "NotificationIgnored");
    assert_eq!(wake_count.load(Ordering::SeqCst), 2);

    // 7. Authoritative pull reconciles true provider state regardless of webhook ordering.
    let f = Fixture::new();
    f.api.set(
        "/branches/main",
        json!({"name": "main", "commit": {"id": SOURCE}}),
    );
    let batch = f
        .adapter()
        .poll_on_demand_refresh(&AdapterInspectRequest {
            candidate: f.candidate(),
            inspection_id: "gt-wakeup-pull".into(),
            trigger: Some(AdapterRefreshTrigger::WebhookWakeup),
        })
        .await
        .unwrap();
    assert_eq!(batch.integration_outcome, IntegrationOutcome::Applied);

    stop_tx.send(()).unwrap();
    server.await.unwrap();
}

#[cfg(feature = "pg-tests")]
#[tokio::test]
async fn gitea_webhook_durable_pg_dedup_survives_runtime_restart() {
    use awr_team_pg::{Bootstrap, DeliveryReleaseStore, migrate};
    use tokio_postgres::NoTls;

    let raw_url = std::env::var("AWR_TEAM_TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://postgres:awr-test@127.0.0.1:55439/postgres".into());
    let base_cfg: tokio_postgres::Config = raw_url.parse().unwrap();
    let db_name = format!(
        "awr_gt_dedup_{}",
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
    let secret = "gitea-synthetic-hmac-secret-key-32bytes-long";
    let (cfg, scope) = gitea_webhook_config();
    let body = br#"{"repository":{"id":7}}"#;
    let sig = hmac_hex(body, secret);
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
        let rt = GiteaWebhookRuntime::prepare(&test_service(), addr, Some(cfg.clone()), |_| {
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
            .post(format!("http://{addr}/v1/hooks/gitea/{}", scope.worker_id))
            .header("content-type", "application/json")
            .header("x-gitea-signature", &sig)
            .header("x-gitea-delivery", "evt-gt-restart-1")
            .header("x-gitea-event", "push")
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
async fn gitea_multi_commit_rebase_and_review_change_request_override_are_handled_accurately() {
    const REBASE_1: &str = "5151515151515151515151515151515151515151";
    const REBASE_1_TREE: &str = "5252525252525252525252525252525252525252";
    const REBASE_2: &str = "5353535353535353535353535353535353535353";
    const REBASE_2_TREE: &str = "5454545454545454545454545454545454545454";
    const HELPER_BLOB: &str = "5555555555555555555555555555555555555555";

    let f = Fixture::new();
    // Stale approval + newer REQUEST_CHANGES from same reviewer -> approved = false.
    f.api.set(
        "/pulls/11/reviews?limit=50&page=1",
        json!([
            {"id": 10, "user": {"id": 12}, "state": "APPROVED", "commit_id": SOURCE, "stale": false, "dismissed": false},
            {"id": 11, "user": {"id": 12}, "state": "REQUEST_CHANGES", "commit_id": SOURCE, "stale": false, "dismissed": false},
            {"id": 12, "user": {"id": 99}, "state": "APPROVED", "commit_id": SOURCE, "stale": true, "dismissed": false}
        ]),
    );
    f.api.set(
        "/branches/main",
        json!({"name": "main", "commit": {"id": REBASE_2}}),
    );
    f.api.set(
        &format!("/git/trees/{SOURCE_TREE}"),
        json!({
            "sha": SOURCE_TREE,
            "truncated": false,
            "tree": [
                {"path": "result.txt", "type": "blob", "mode": "100644", "sha": BLOB, "size": BYTES.len()},
                {"path": "helper.txt", "type": "blob", "mode": "100644", "sha": HELPER_BLOB, "size": 4}
            ]
        }),
    );
    f.api.set(
        &format!("/git/commits/{MOVED_PARENT}"),
        json!({"sha": MOVED_PARENT, "commit": {"tree": {"sha": MOVED_PARENT_TREE}}, "parents": [{"sha": BASE}]}),
    );
    f.api.set(
        &format!("/git/trees/{MOVED_PARENT_TREE}"),
        json!({"sha": MOVED_PARENT_TREE, "truncated": false, "tree": [{"path": "unrelated.txt", "type": "blob", "mode": "100644", "sha": UNRELATED_BLOB, "size": 5}]}),
    );
    f.api.set(
        &format!("/git/commits/{REBASE_1}"),
        json!({"sha": REBASE_1, "commit": {"tree": {"sha": REBASE_1_TREE}}, "parents": [{"sha": MOVED_PARENT}]}),
    );
    f.api.set(
        &format!("/git/trees/{REBASE_1_TREE}"),
        json!({
            "sha": REBASE_1_TREE,
            "truncated": false,
            "tree": [
                {"path": "result.txt", "type": "blob", "mode": "100644", "sha": BLOB, "size": BYTES.len()},
                {"path": "unrelated.txt", "type": "blob", "mode": "100644", "sha": UNRELATED_BLOB, "size": 5}
            ]
        }),
    );
    f.api.set(
        &format!("/git/commits/{REBASE_2}"),
        json!({"sha": REBASE_2, "commit": {"tree": {"sha": REBASE_2_TREE}}, "parents": [{"sha": REBASE_1}]}),
    );
    f.api.set(
        &format!("/git/trees/{REBASE_2_TREE}"),
        json!({
            "sha": REBASE_2_TREE,
            "truncated": false,
            "tree": [
                {"path": "result.txt", "type": "blob", "mode": "100644", "sha": BLOB, "size": BYTES.len()},
                {"path": "helper.txt", "type": "blob", "mode": "100644", "sha": HELPER_BLOB, "size": 4},
                {"path": "unrelated.txt", "type": "blob", "mode": "100644", "sha": UNRELATED_BLOB, "size": 5}
            ]
        }),
    );
    for (a, b, status) in [
        (SOURCE, REBASE_2, "diverged"),
        (BASE, REBASE_2, "ahead"),
        (BASE, REBASE_1, "ahead"),
        (BASE, MOVED_PARENT, "ahead"),
    ] {
        f.api.set(
            &format!("/compare/{a}...{b}"),
            json!({"merge_base": BASE, "status": status}),
        );
    }
    f.api.set(
        &format!("/commits/{REBASE_2}/status"),
        json!({
            "state": "success",
            "sha": REBASE_2,
            "total_count": 1,
            "statuses": [{"id": 88, "status": "success", "context": "ci/build", "creator": {"id": 5}}]
        }),
    );

    let snap = f
        .adapter()
        .inspect(&f.candidate(), "gt-multi-rebase")
        .await
        .unwrap();
    let reviews = snap.report.pull.as_ref().unwrap().reviews.as_ref().unwrap();
    assert!(!reviews.approved);
    assert_eq!(reviews.approvals_count, 0);
    assert_eq!(reviews.changes_requested_count, 1);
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
}

#[test]
fn gitea_manifest_check_constant_is_provider_scoped() {
    assert_eq!(MANIFEST_CHECK, "gitea.manifest");
}
