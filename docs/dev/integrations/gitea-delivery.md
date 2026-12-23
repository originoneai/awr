# Optional Gitea and Forgejo delivery observations

This adapter translates bounded, explicitly mapped Gitea and Forgejo REST API v1 HTTPS reads into provider-neutral `awr-delivery` facts, content proofs, and release observations. The project, candidate binding, source contract, authenticated connector, and AWR review remain authoritative.

## Use it

Configure an operator-owned `GiteaConfig` with the pinned numeric repository ID, `owner`, `repository`, HTTPS API base URL ending in `/api/v1`, target branch, optional same-repository pull request index, and required commit status mappings. Supply the personal access token separately through a zeroizing credential so configuration files and reports stay free of secrets:

```rust
use awr_server::delivery_adapter::{
    AdapterInspectRequest, AdapterRefreshTrigger, DeliveryAdapter, GiteaAdapter,
};
use zeroize::Zeroizing;

let token = std::env::var("GITEA_DELIVERY_TOKEN").ok().map(Zeroizing::new);
let adapter = GiteaAdapter::open(config, token)?;
let batch = adapter
    .poll_on_demand_refresh(&AdapterInspectRequest {
        candidate,
        inspection_id: "resume-check".into(),
        trigger: Some(AdapterRefreshTrigger::Resume),
    })
    .await?;
```

To enable signed webhook query wakeups alongside polling, set `AWR_TEAM_GITEA_WEBHOOK_CONFIG` to a private TOML file referencing a separate 32–4096-byte HMAC secret environment variable:

```toml
version = 1
max_body_bytes = 65536

[[hooks]]
worker_id = "gitea-repository-worker"
project = "team"
workstream_id = "00000000000000000000000001"
work_id = "W-1"
connector_id = "gitea-observer"
resource = "repo:example"
repository_id = 7
secret_env = "GITEA_WEBHOOK_SECRET"
```

Point the Gitea or Forgejo repository webhook to `https://<team-service>/v1/hooks/gitea/<worker_id>` with JSON payloads and the matching HMAC-SHA256 secret.

## How it behaves

| Area | Behavior |
| --- | --- |
| Provider identity | Registers under `provider_id = "gitea"` (covering Gitea and Forgejo) and emits `gitea.manifest` plus mapped commit status checks. |
| Authentication | Sends `Authorization: token <secret>` over verified HTTPS with redirects and environment proxies disabled; supports root `/api/v1` and subpath mounts such as `/git/api/v1`. |
| Repository and PR pinning | Verifies numeric `id` and `owner/repository` before and after reads; same-repository PRs pin `number`, `base.ref`, and exact `head.sha`. |
| External PR reviews | Summarizes non-stale, non-dismissed `/pulls/:index/reviews` on the exact source commit inside the immutable report while keeping AWR review decisions separate. |
| Commit status checks | Queries `/commits/:sha/status` twice to guard against mid-inspection drift, validates exact `sha` and optional `creator_id`, and maps `success`, `failure`/`error`, and `pending`. |
| Content proofs | Proves `exact_revision`, `matching_complete_snapshots`, `retained_ancestor_artifacts`, and `equivalent_moved_target_diff` via non-recursive `/git/trees/:sha` walks, `/compare/:base...:head`, and target-branch status rechecks. |
| Release observations | Implements `observe_release` using published `/releases` (excluding drafts, plus prereleases on production targets), `/tags/:tag`, and release commit status checks for `delivery.release.record` with `trust_level = "adapter_observation"`. |
| Pull-only recovery | Works with webhooks disabled; `poll_on_demand_refresh` creates fresh immutable inspections on resume, pre-merge, or manual refresh. |
| Webhook wakeups | Verifies `X-Gitea-Signature`, `X-Forgejo-Signature`, and `X-Hub-Signature-256` against raw request bytes, deduplicates via `X-Gitea-Delivery` or `X-Forgejo-Delivery` in memory and PostgreSQL `delivery_webhook_receipts`, enforces 16 concurrent slots and a 10-second deadline, and returns `authoritative_fact: false`. |

## Limits

- Read-only observer (`integration_requests: false`): produces immutable reports and proofs without merging, approving, or finalizing work.
- Supports SHA-1 Git repositories and same-repository pull requests; fork pull requests and SHA-256 repositories are outside scope.
- Rejects non-200 error bodies, provider redirects, truncated trees, symlinks, submodules in manifest entries, and oversized responses or blobs within configured limits.
- Webhook payloads trigger fresh authoritative pulls; missed, reordered, or disabled notifications recover through polling.

## Code and tests

- [Gitea adapter implementation](../../../crates/awr-server/src/delivery_adapter/gitea.rs)
- [Gitea webhook runtime](../../../crates/awr-server/src/service/gitea_webhook.rs)
- [Gitea delivery integration tests](../../../crates/awr-server/tests/gitea_delivery.rs)
- [GitHub delivery reference](github-delivery.md)
