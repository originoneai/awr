# AWR 1.0-rc capability and verification boundary matrix

This matrix maps every Personal, Team, coding-agent host, delivery adapter, self-hosted deployment, and revocable-lesson capability in the `1.0.0-rc.1` source tree, separating automated verification from live human native-client acceptance.

## Release channel vs. source tree

| Channel | Version | Scope |
| --- | --- | --- |
| Published npm / PyPI packages | `0.8.1` | Personal CLI/MCP, bundled [Local Project Hub](local-project-hub.md), shared HTTP MCP, Personal Workspace exchange; Team surfaces stay gated off by default ([team-switch.md](team-switch.md)). |
| Pre-release source tree (`main`) | `1.0.0-rc.1` (`1.0.0rc1` PyPI, npm `next` tag) | Full Personal + Team coordinator (`awr-server`), Observer BFF single-port proxy, eight-host installers, Personal ↔ Team lifecycle commands, self-hosted quickstart, delivery adapters, and PostgreSQL 17 revocable lesson engine. |

## Personal and Team lifecycle

| Capability | Command / Surface | Authority & Safety Model | Verification Tier |
| --- | --- | --- | --- |
| Source-first Personal workflow | `awr init`, `awr status`, `awr ready`, `awr work`, `awr session`, `awr evidence`, `awr verify` | Markdown/YAML files remain the authoritative source; SQLite `.awr/state.db` is a local projection. | Automated unit + CLI + smoke suites |
| Local Project Hub & Progress Overview | `awr overview` (bundled in `awr` / `awr-mcp`) | Loopback web service (`127.0.0.1:7381`), automatic recovery without duplicate daemons ([local-project-hub.md](local-project-hub.md)). | Automated CLI + release packaging checks |
| Personal → Team onboarding | `awr team push`, `awr team migrate` | Read-only `--dry-run` preview by default; SHA-256 provenance preservation; idempotent planning suggestions with `--apply`. | Automated unit + HTTP mock CLI suites |
| Workspace join & Team fencing | `awr team join`, `awr team status`, `awr team pickup`, `awr team sync-checkpoint`, `awr team submit-delivery`, `awr team review`, `awr team handoff` | Writes `.awr/team-binding.json` and `0600` credential under `.awr/team/`; fences local Personal mutations while bound; durable local outbox with `command.inspect` reconciliation. | Automated unit + CLI + PG17 integration suites |
| Safe Team unbinding | `awr team leave` (`--dry-run`, `--accept`, `--discard-unsynced`, `--keep-local-notes`, `--purge-cache`) | Preview by default; remote Team data stays untouched; blocks silent discard of unsynced outbox commands; migrates Team-scoped private notes into personal notes by default; deletes only managed files verified inside `.awr/team/`. | Automated unit + CLI integration (`team_lifecycle_cli`) |
| Audited Team → Personal export | `awr team export-personal --output <DIR>` (`--dry-run`, `--apply`, `--from-snapshot`, `--remote`, `--workstream`) | Anti-split-brain guard requires a new or empty `--output` directory distinct from any Team-bound workspace; writes `GOALS.md`, `work-ledger.yaml`, `DECISIONS.md`, and SHA-256 `provenance.json` directly openable by `awr init --accept` and `awr status`. | Automated unit + offline & live mock CLI round-trip (`team_lifecycle_cli`) |
| Private local notes & explicit promotion | `awr personal add/list/done`, `awr team promote` | Private drafts stay device-local in `.awr/local-companion.db` until explicitly promoted as a Team planning suggestion. | Automated companion + CLI suites |
| Team Observer web workspace | `tools/observer/server.js` (`--proxy-team-api`) | Single-port BFF + transparent proxy for `/v1/projects/*`, `/oauth/*`, `/.well-known/*`, and `/webhooks/*`; DB URL and session key stay isolated inside `awr-server`. | Automated server + deploy-pack + browser UI checks |

## Eight coding-agent hosts

All eight hosts are discoverable via `awr client detect`, batch-installable via `awr client install --detected` or `--all` (with SHA-256 `--expected-preview` review), and inspectable via `awr client status` and `awr client probe`. Unknown or absent host binaries always probe as `can_observe = false`, `can_block_pre_write = false`, and `can_replay_recovery = false`; `usage_visibility` and `model_visibility` stay `unsupported` until backed by host telemetry.

| Host (`--client`) | Hook Config Path | MCP Config (`awr client mcp-config`) | `can_observe` (when binary verified) | `can_block_pre_write` (when binary verified) | `can_replay_recovery` | Host Guide |
| --- | --- | --- | :---: | :---: | :---: | --- |
| Claude Code (`claude`) | `.claude/settings.local.json` (or `--shared`: `.claude/settings.json`) | `.mcp.json` (project JSON, `--accept` auto-merge) | `true` | `true` | `true` | [claude-code.md](../integrations/claude-code.md) |
| Codex CLI (`codex`) | `.codex/hooks.json` | `.codex/config.toml` (TOML preview snippet, manual merge) | `true` | `false` (advisory dialect; continues on Ask/Deny) | `true` | [codex.md](../integrations/codex.md) |
| Grok CLI (`grok`) | `.grok/hooks.json` | `.grok/config.toml` (TOML preview snippet, manual merge) | `true` | `true` | `true` | [grok.md](../integrations/grok.md) |
| ZCode CLI (`zcode`) | `.zcode/hooks.json` | `.zcode/mcp.json` (project JSON, `--accept` auto-merge) | `true` | `true` | `true` | [zcode.md](../integrations/zcode.md) |
| Kimi Code CLI (`kimi`) | `.kimi-code/hooks.json` | `.kimi-code/mcp.json` (project JSON, `--accept` auto-merge; Team appends `?catalog=compact`) | `true` | `false` (observational hooks; advisory only) | `true` | [kimi.md](../integrations/kimi.md) |
| Cursor (`cursor`) | `.cursor/hooks.json` (`version: 1`, camelCase events) | `.cursor/mcp.json` (project JSON, `--accept` auto-merge) | `true` | `true` | `true` | [cursor.md](../integrations/cursor.md) |
| Trae (`trae`) | `.trae/hooks.json` | `.trae/mcp.json` (project JSON, `--accept` auto-merge) | `true` | `true` | `true` | [trae.md](../integrations/trae.md) |
| WorkBuddy (`workbuddy`) | `.workbuddy/hooks.json` | `~/.workbuddy/mcp.json` (user JSON preview snippet, manual merge) | `true` | `true` | `true` | [workbuddy.md](../integrations/workbuddy.md) |
| Custom / Fallback (`generic`) | Built-in CLI receiver (`awr client hook --client generic`) | Manual `awr-mcp` / HTTP MCP config | `true` | `true` (via receiver contract) | `true` | [host-contract.md](host-contract.md) |

## Delivery adapters and five-fact accountability

AWR tracks **implementation, verification, merge, release, and review approval** as separate facts ([pr-delivery-review.md](../integrations/pr-delivery-review.md), [delivery-integration.md](../integrations/delivery-integration.md)).

| Forge / Adapter | Supported Mechanics | Notes & Reference |
| --- | --- | --- |
| Local Git | Branch/commit observation, local verification bindings, `awr client git-hooks` | Offline-capable baseline ([local-git-delivery.md](../integrations/local-git-delivery.md)). |
| GitHub | PR registration (`delivery.register_pr`), webhook HMAC verification, check/review/merge sync, content proof | Production-tested webhook + polling synchronization ([github-delivery.md](../integrations/github-delivery.md)). |
| GitLab | Merge Request registration, pipeline/review/merge webhook + API normalization | Multi-forge delivery adapter parity on `1.0.0-rc.1` (`delivery-integration.md`). |
| Gitea / Forgejo | Pull Request registration, commit-status/review/merge webhook + API normalization | Self-hosted forge parity alongside GitLab (`delivery-integration.md`). |

## Self-hosted deployment and operations

| Deployment Mode | Entrypoints | Secret & Network Posture | Reference |
| --- | --- | --- | --- |
| Small-team one-click quickstart | [`scripts/team-deploy/quickstart.sh`](../../../scripts/team-deploy/quickstart.sh), [`docker/team-local-quickstart.yml`](../../../docker/team-local-quickstart.yml) | Auto-generates three 256-bit random secrets into `0600` `.env.local`, binds `127.0.0.1:7390` by default, isolates DB URL and `AWR_WEB_SESSION_KEY` to internal `awr-server`, supports `--check` / `--dry-run` without Docker and optional `--profile tls` Caddy. | [team-self-host-quickstart.md](team-self-host-quickstart.md) |
| Production operator pack | [`docker/team-single-topology.yml`](../../../docker/team-single-topology.yml), [`docker/Caddyfile.team`](../../../docker/Caddyfile.team), [`scripts/team-deploy/`](../../../scripts/team-deploy/) | Separates schema-owner DB ops (`migrate.sh`, `first-admin.sh`, `backup.sh`, `version-check.sh`) from restricted `app` DB role, enforces `sslmode=require` with `--features tls`, and ships reproducible bundles via `build-team-release.sh`. | [team-deploy-pack.md](team-deploy-pack.md) |

## Revocable lesson reuse benchmark

Reproducible PostgreSQL 17 suite (`crates/awr-team-pg/tests/pg_lessons_ab_20pairs.rs`, archived summary in [`lessons-ab.md`](../benchmarks/lessons-ab.md)):

| Metric | Recorded Value |
| --- | ---: |
| Counterbalanced paired tasks (PG17 with app-role RLS) | 20 (10 control-first, 10 treatment-first) |
| Positive reused & independently completed | 5 (3 `adopted`, 2 `adjusted`) |
| Boundary tasks separated / auto-suppressed | 5 (2 `not_applicable`, 3 auto-suppressed) |
| Stale or revoked lesson leaks | 0 |
| Unauthorized cross-workstream leaks | 0 |
| Mandatory hard-rule regressions | 0 |
| `use_for_personnel_evaluation` | `false` |

## Verification boundary: automated vs. human acceptance

| Layer | Evidence Produced in This Repository | Separate Operational Milestone |
| --- | --- | --- |
| Automated unit, CLI, HTTP mock, and PG17 RLS suites | Verifies protocol invariants, revision fencing, outbox reconciliation, SHA-256 provenance, eight-host installers/probes, deploy-pack scripts, and 20-pair lesson safety. | — |
| Simulated multi-agent & browser UI verification | Exercises end-to-end Team coordinator workflows, Observer UI rendering, and single-port reverse-proxy routing against live local/staging stacks. | — |
| Native human-client business acceptance | Defined in [team-mcp-biz-acceptance.md](team-mcp-biz-acceptance.md) and host integration notes. | Live human developers running real desktop/CLI clients across daily sprints and blind A/B rework/token ROI pilots remain separate operational sign-offs. |

## Limits

This matrix reflects the `1.0.0-rc.1` source tree rather than the published `0.8.1` npm/PyPI packages. Hook installation proves configuration generation and local receiver readiness; actual hook invocation depends on each host's trust model and runtime version. Automated protocol and PostgreSQL 17 benchmarks validate correctness and authorization boundaries, while human native-client acceptance and net business ROI belong to live team pilots.
