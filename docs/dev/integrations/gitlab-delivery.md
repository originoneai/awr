# Optional GitLab delivery observations

This adapter translates bounded, explicitly mapped GitLab REST API v4 HTTPS reads into provider-neutral `awr-delivery` facts, content proofs, and release observations. The project, candidate binding, source contract, authenticated connector, and AWR review remain authoritative.

## Use it

Configure an operator-owned `GitLabConfig` with the pinned numeric project ID, `path_with_namespace`, API base URL ending in `/api/v4`, target branch, optional same-project merge request IID, and required check mappings. Supply the GitLab token separately through a zeroizing credential so configuration files and reports stay free of secrets:

```rust
use awr_server::delivery_adapter::{
    AdapterInspectRequest, AdapterRefreshTrigger, DeliveryAdapter, GitLabAdapter,
};
use zeroize::Zeroizing;

let token = std::env::var("GITLAB_DELIVERY_TOKEN").ok().map(Zeroizing::new);
let adapter = GitLabAdapter::open(config, token)?;
let batch = adapter
    .poll_on_demand_refresh(&AdapterInspectRequest {
        candidate,
        inspection_id: "resume-check".into(),
        trigger: Some(AdapterRefreshTrigger::Resume),
    })
    .await?;
```

To enable signed webhook query wakeups alongside polling, set `AWR_TEAM_GITLAB_WEBHOOK_CONFIG` to a private TOML file referencing a separate 32–4096-byte secret environment variable:

```toml
version = 1
max_body_bytes = 65536

[[hooks]]
worker_id = "gitlab-repository-worker"
project = "team"
workstream_id = "00000000000000000000000001"
work_id = "W-1"
connector_id = "gitlab-observer"
resource = "repo:example"
gitlab_project_id = 42
secret_env = "GITLAB_WEBHOOK_SECRET"
```

Point the GitLab project webhook to `https://<team-service>/v1/hooks/gitlab/<worker_id>` with JSON delivery and the matching `X-Gitlab-Token` secret.

## How it behaves

| Area | Behavior |
| --- | --- |
| Provider identity | Registers under `provider_id = "gitlab"` and emits `gitlab.manifest` plus mapped check observations. |
| Authentication | Sends `PRIVATE-TOKEN` by default or `Authorization: Bearer` when `auth_scheme = "bearer"` is set; requires HTTPS with redirects and proxies disabled. |
| Project and MR pinning | Verifies numeric `id` and `path_with_namespace` before and after reads; same-project MRs pin `iid`, `target_branch`, and exact head `sha`. |
| External MR approvals | Records `/merge_requests/:iid/approvals` inside the immutable report for visibility while keeping AWR review decisions separate. |
| CI checks | Queries `/repository/commits/:sha/statuses` (`commit_status`) and `/pipelines?sha=:sha` plus jobs (`pipeline`); rejects stale head SHAs and mid-read drift. |
| Content proofs | Proves `exact_revision`, `matching_complete_snapshots`, `retained_ancestor_artifacts`, and `equivalent_moved_target_diff` via complete recursive trees, canonical Git SHA-1 tree hashing, `/repository/merge_base`, and target-branch CI rechecks. |
| Release observations | Implements `observe_release` using `/deployments?environment=<env>` and published `/releases` (`evidences` SHA-256 or deterministic commit-tree digest) for `delivery.release.record` with `trust_level = "adapter_observation"`. |
| Pull-only recovery | Works with webhooks disabled; `poll_on_demand_refresh` issues fresh immutable inspections on resume, pre-merge, or manual refresh. |
| Webhook wakeups | Compares `X-Gitlab-Token` in constant time, deduplicates via `X-Gitlab-Event-UUID` (or SHA-256 fallback) in memory and PostgreSQL `delivery_webhook_receipts`, enforces 16 concurrent slots and a 10-second deadline, and returns `authoritative_fact: false`. |

## Limits

- Read-only observer (`integration_requests: false`): produces immutable reports and proofs without merging, approving, or finalizing work.
- Supports SHA-1 Git repositories and same-project merge requests; fork merge requests and SHA-256 repositories are outside scope.
- Rejects non-200 error bodies, provider redirects, symlinks, submodules in manifest entries, and oversized responses or blobs within configured byte and request caps.
- Webhook payloads trigger fresh authoritative pulls; missed, reordered, or disabled notifications recover through polling.

## Code and tests

- [GitLab adapter implementation](../../../crates/awr-server/src/delivery_adapter/gitlab.rs)
- [GitLab webhook runtime](../../../crates/awr-server/src/service/gitlab_webhook.rs)
- [GitLab delivery integration tests](../../../crates/awr-server/tests/gitlab_delivery.rs)
- [GitHub delivery reference](github-delivery.md)
