# Team MCP independent deployment access pack (AWR-TMCP-041)

This pack is the operator path for a **pinned source/artifact version** of the
Team workstream HTTP/MCP service on an independent host with its own PostgreSQL.
It complements, and does not replace:

- [Team workstream HTTP/MCP service](team-workstream-service.md)
- [Team PostgreSQL store](team-postgres.md)
- [Team operator access](team-operator-access.md)
- [Source publish entrypoint](team-publish-entrypoint.md)
- [Member handoff](team-member-handoff.md)

Examples and scripts: [`examples/team-mcp-deploy/`](../../../examples/team-mcp-deploy/),
[`scripts/team-deploy/`](../../../scripts/team-deploy/).

## What this pack is / is not

| In scope | Out of scope |
| --- | --- |
| Fixed binary + schema version deploy | Auto-scaling / multi-region HA |
| Same-host private-net PG **or** separate intranet PG | Public PostgreSQL on the internet |
| HTTPS termination at the deploy boundary | Built-in TLS on the AWR listener |
| Restricted **app** DB role for `serve` | Giving members DB accounts |
| Owner ops for migrate / first admin / backup | Wrapping personal `awr team` CLI placeholders as remote Team MCP |

Personal CLI `awr team command` / `awr-server command` validation stubs remain
`Unsupported` for live dispatch ([team-access.md](team-access.md)). Members use
the **Team Streamable HTTP MCP** tools (`awr_team_query` / `awr_team_command`),
not those placeholders.

## Fixed version pin

1. Choose a reviewed Git tag or commit of this repository (or a release artifact
   built from it). Record the full source SHA and Cargo
   `workspace.package.version` from the selected checkout. A Team bundle records
   its release version together with each component's actual version in its manifest.
2. Build a reproducible, verified Team release bundle containing `awr-server`
   (with PostgreSQL TLS support for `sslmode=require`), built Observer assets,
   `manifest.json`, and `SHA256SUMS.txt`:

```sh
./scripts/team-deploy/build-team-release.sh
# or build only the Rust binary:
cargo build --locked -p awr-server --release --features tls
```

3. Record the binary digest and the expected Team schema version
   (`awr_team_pg::EXPECTED_SCHEMA_VERSION` in the selected source, schema 70+ on
   current `main`). Verify the actual database with the matching server's
   `awr-server check` command (or `./scripts/team-deploy/version-check.sh`).
4. Deploy **that** reviewed bundle. Candidate updates are verified first, then
   [directed-replaced](team-publish-entrypoint.md#runtime-vs-develop-versions) with a
   matching rollback basis.

## Topology

### Single-port Team + Observer topology (recommended)

Observer's browser application sends all workspace requests to `/api/team/*`,
which is served by `tools/observer/server.js` and `tools/observer/server/team-bridge.js`.
`awr-server` serves `/v1/*`, `/oauth/*`, `/.well-known/*`, and `/webhooks/*`.
Run Observer with `--proxy-team-api` in front of `awr-server` so browser users
and Coding Agent MCP clients share one entry port while database credentials
stay isolated inside `awr-server`:

```text
[Browser & Coding Agents] --HTTPS--> [Caddy / Nginx] --HTTP loopback--> [observer (:7390, --proxy-team-api)]
                                                                            | /api/team/* -> /v1/web/*
                                                                            | /v1/projects/*, /oauth/*,
                                                                            | /.well-known/*, /webhooks/*
                                                                            v
                                                                      [awr-server (:9908, internal)]
                                                                            | app-role PG URL
                                                                            v
                                                                      [PostgreSQL private net]
```

Containerized single-port stack:

- Prebuilt multi-arch images (`linux/amd64` + `linux/arm64`) on Docker Hub:
  `originoneai/awr-server` and `originoneai/awr-observer` (default tag pinned in
  [`docker/team-single-topology.yml`](../../../docker/team-single-topology.yml)
  via `AWR_TEAM_IMAGE_TAG`).
- Multi-target build: [`docker/Dockerfile.team`](../../../docker/Dockerfile.team)
  (`target: awr-server` for the Rust binary with `--features tls`; `target: observer`
  for the Node 24 Observer BFF + Team API proxy).
- Compose topology: [`docker/team-single-topology.yml`](../../../docker/team-single-topology.yml)
  starts `postgres`, internal-only `awr-server`, and loopback-bound `observer`
  (`127.0.0.1:${AWR_TEAM_PORT:-7390}:7390`).
- Compose service config template:
  [`examples/team-mcp-deploy/team-service.compose.toml.example`](../../../examples/team-mcp-deploy/team-service.compose.toml.example).
- Optional HTTPS reverse proxy template: [`docker/Caddyfile.team`](../../../docker/Caddyfile.team).

```sh
export AWR_PG_PASSWORD="replace-with-strong-password"
export AWR_TEAM_SERVICE_CONFIG="./team-service.compose.toml"
# Pull prebuilt multi-arch images from Docker Hub:
docker compose -f docker/team-single-topology.yml up -d
# Or build locally from the reviewed source tree:
docker compose -f docker/team-single-topology.yml up -d --build
```

### Direct MCP-only topology

```text
[Coding Agent clients] --HTTPS--> [reverse proxy] --HTTP loopback--> [awr-server serve]
                                                                        |
                                                                  app-role PG URL
                                                                        v
                                                         [PostgreSQL private net]
```

- Default listener is loopback (`127.0.0.1`). Non-loopback listeners **require**
  explicit `allowed_hosts` and operator TLS termination
  ([team-workstream-service.md](team-workstream-service.md)).
- PostgreSQL may share the host on a **private** address / Unix socket, or sit
  on a separate intranet instance. Keep PostgreSQL off public interfaces. The
  compose file under `docker/team-postgres.yml` binds `127.0.0.1` only for local
  verification.
- Members receive only the HTTPS MCP URL, personal credential claim path, and
  repository details. See [member handoff](team-member-handoff.md).

## Observer deployment

Observer requires Node.js 24 or later. Build its production assets from the same
reviewed source as the Team service and retain its package lockfile and dependency
licenses (automated by [`scripts/team-deploy/build-team-release.sh`](../../../scripts/team-deploy/build-team-release.sh)).

By default, `tools/observer/server.js` binds `127.0.0.1:7390` and accepts only
loopback `Host` and `Origin` authorities. For containerized or reverse-proxied
single-port deployments, opt in explicitly:

- `--host <addr>` (`AWR_OBSERVER_HOST`): container bind address (for example
  `0.0.0.0` behind Compose loopback port publishing).
- `--allowed-host <host[:port]>` (`AWR_OBSERVER_ALLOWED_HOSTS`, repeatable or
  comma-separated): exact public or loopback `Host` authorities allowed in
  addition to local loopback.
- `--team-url <url>` and `--team-public-url <url>`
  (`AWR_OBSERVER_TEAM_PUBLIC_URL`): upstream `awr-server` address and public
  HTTPS base URL shown in member MCP setup.
- `--proxy-team-api` (`AWR_OBSERVER_PROXY_TEAM_API=1`): forwards `/v1/*`
  (excluding internal `/v1/web/*`), `/oauth/*`, `/.well-known/*`, and
  `/webhooks/*` directly to `--team-url` while keeping `/api/team/*` on
  `team-bridge.js` and SPA routes on `dist/`.

Security boundaries remain strict across both paths:

- `/api/team/*` enforces the `Host` allowlist, `Origin` allowlist,
  `Sec-Fetch-Site` check, and `x-awr-observer: 1` guard header on mutations.
- Proxied `/v1/projects/*`, `/.well-known/*`, and `/webhooks/*` enforce the
  `Host` allowlist, preserve `Authorization`, `Host`, and streaming MCP SSE or
  chunked responses, strip browser cookies, and emit zero added CORS headers.
- Configure `awr-server`'s `allowed_web_origins` with Observer's internal
  loopback origin (`http://127.0.0.1:7390`), and include both the internal
  upstream authority (`awr-server:9908` in Compose) and every client-sent entry
  host in `awr-server`'s `allowed_hosts`.

Terminate TLS at a reverse proxy (see [`docker/Caddyfile.team`](../../../docker/Caddyfile.team))
that preserves the exact public `Host` header, flushes streamed MCP responses,
and marks `awr_web_session` cookies `Secure` at the HTTPS boundary. Verify the
production HTML, JavaScript, CSS, `/api/team/*` authenticated reads, and
`/v1/projects/<alias>/mcp` calls through the public URL. See the
[Observer guide](../../../tools/observer/README.md).

## Connection identities

| Identity | Env / use | Privileges |
| --- | --- | --- |
| **Owner / ops** | `AWR_TEAM_DATABASE_URL` for `migrate`, `check`, `access`, backup/restore | Schema owner; never for long-running `serve` |
| **App / runtime** | Separate URL for `awr-server serve` | Restricted application role (no `BYPASSRLS`, not table owner) |

```sh
# Owner (ops shell only — not the service unit)
export AWR_TEAM_DATABASE_URL='postgres://awr_owner:...@127.0.0.1:5432/awr_team?sslmode=require'

# App (service unit / container)
export AWR_TEAM_DATABASE_URL='postgres://awr_app:...@127.0.0.1:5432/awr_team?sslmode=require'
```

### Database TLS build + connection params

- **Build:** `--features tls` on `awr-server` (passthrough to `awr-team-pg/tls`).
  Without the feature, `sslmode=require` fails explicitly instead of downgrading.
- **URL `sslmode`:** driver accepts `disable`, `prefer`, `require`. Prefer
  `require` for any non-loopback or multi-tenant host. Libpq spellings
  `verify-ca` / `verify-full` are **rejected** by the driver; use `require` with
  webpki roots (and private CA only via the documented test harness, not as a
  production silent downgrade).
- **Local-only smoke:** `sslmode=disable` on loopback is acceptable for operator
  labs; never ship that as the member-facing default.

## Minimal init (owner)

Scripts wrap the same entrypoints (see [`scripts/team-deploy/`](../../../scripts/team-deploy/)):

```sh
# 1) Migrate as owner and grant the app role
./scripts/team-deploy/migrate.sh --app-role awr_app

# 2) Verify schema matches the binary
./scripts/team-deploy/version-check.sh

# 3) First project admin (owner `access` apply plan)
./scripts/team-deploy/first-admin.sh --plan /secure/first-admin.plan.json --preview-only
# review state_digest + plan_digest from preview, then:
./scripts/team-deploy/first-admin.sh --plan /secure/first-admin.plan.json \
  --request-id first-admin-1 --expected-state <state_digest> --expected-plan <plan_digest>

# 4) Serve with the **app** URL and a reviewed config
AWR_TEAM_DATABASE_URL="$APP_URL" awr-server serve --config /etc/awr/team-service.toml
```

Config skeleton: [`examples/team-mcp-deploy/team-service.toml.example`](../../../examples/team-mcp-deploy/team-service.toml.example).

Activate an approved `workstreams.json` source bundle before members claim work
([workstreams.md](workstreams.md), [team-publish-entrypoint.md](team-publish-entrypoint.md)).

## HTTPS and host bind

1. Bind `awr-server` to loopback (recommended) or a private interface with
   non-empty `allowed_hosts`.
2. Terminate TLS at nginx / Caddy / cloud LB. Forward to the loopback port.
3. Advertise to members only the **HTTPS MCP URL**:
   `https://team.example/v1/projects/<alias>/mcp`.
4. Reject browser `Origin` by default; this is not a cookie/CORS login surface.

## Backup / restore / disaster recovery

Ops-only (`awr-server access` as owner). Application MCP cannot reach these:

| Step | Command family |
| --- | --- |
| Logical backup manifest | `awr-server access backup-create` |
| Inspect | `backup-inspect` |
| Guarded restore preview / apply | `backup-restore-preview` / `backup-restore-apply` |
| Rebuild preview / apply | `backup-rebuild-preview` / `backup-rebuild-apply` |

[`scripts/team-deploy/backup.sh`](../../../scripts/team-deploy/backup.sh) wraps
manifest creation and inspection only.

For projects with workstreams enabled, `backup-restore-apply` changes the
coordinator epoch and fails pending and sending outbox entries without replay.
**Restored credentials may still grant access.** In `verified_fencing` mode,
`receipt.report.credentials_revoked` is `false`. Before reopening access, use
`awr-server access inspect` for each affected actor and client. Compare grants
and credentials with current policy, including revocations since the backup.
[Revoke or rotate credentials as needed](team-operator-access.md#change-rotate-or-revoke-access).

Legacy `ImportStore::restore` rejects projects with workstreams enabled and
revokes credentials across the tenant on commit. Before resuming work on
either path, [confirm each resource has installed its barrier](team-postgres.md#import-freeze-and-restore-integrity-schema-9)
and reconcile uncertain effects.

Keep matching **program + schema + config + source** snapshots for rollback
([team-publish-entrypoint.md](team-publish-entrypoint.md)).

## Version verification

```sh
./scripts/team-deploy/version-check.sh
# equivalent:
AWR_TEAM_DATABASE_URL=... awr-server check
```

`serve` refuses an incompatible schema without migrating. Candidate upgrades:
migrate explicitly as owner with `--app-role`, run `check`, smoke MCP
`capabilities`, then cut over the binary.

## Related client guides

- [Team MCP · Codex (`codex_cli`)](../integrations/team-mcp-codex-cli.md)
- [Team MCP · Claude Code (`claude_code`)](../integrations/team-mcp-claude-code.md)
