# Self-hosted AWR Team quickstart

Start a small-team AWR Team coordinator and Observer workspace with one command. The quickstart script generates random secrets into a private `.env.local` file (`0600`), launches PostgreSQL, runs migrations, starts `awr-server` behind Observer's single-port proxy, and prints a ready-to-run `awr team join` command.

## Prerequisites

- Docker Engine with Docker Compose v2 (`docker compose version`)
- `openssl` or `python3` for local 256-bit random secret generation
- Optional: the `awr` CLI for joining workspaces (`awr team join`)

## One-command start

Preview the exact plan and validate prerequisites without starting Docker:

```sh
./scripts/team-deploy/quickstart.sh --check
./scripts/team-deploy/quickstart.sh --dry-run
```

Start the local stack (binds `127.0.0.1:7390` by default):

```sh
./scripts/team-deploy/quickstart.sh
```

To build images from your local checkout instead of pulling prebuilt release images, pass `--build`:

```sh
./scripts/team-deploy/quickstart.sh --build --project-key demo
```

## Generated local files

All runtime artifacts stay in gitignored local paths:

| Path | Mode | Purpose |
| --- | --- | --- |
| `.env.local` | `0600` | Random `AWR_PG_PASSWORD`, `AWR_WEB_SESSION_KEY`, and `AWR_BOOTSTRAP_SECRET` |
| `.local/team-quickstart/service.compose.toml` | `0644` | Internal Compose config for `awr-server` (`0.0.0.0:9908`) |
| `.local/team-quickstart/admin.token` | `0600` | Initial admin Bearer credential for `awr team join --token-file` |
| `.local/team-quickstart/first-admin.plan.json` | `0644` | Auditable `awr-server access` registration plan (hashes only) |

Re-running `./scripts/team-deploy/quickstart.sh` preserves existing secrets in `.env.local`. Pass `--rotate-env` when you intentionally want fresh credentials.

## Workspace lifecycle

Join a repository to the running Team coordinator using the token file printed by the script:

```sh
awr team join "http://127.0.0.1:7390/v1/projects/demo/mcp?actor_id=admin" \
  --token-file .local/team-quickstart/admin.token
```

Leave a Team project cleanly without modifying remote Team history:

```sh
awr team leave --dry-run
awr team leave --accept
```

- `awr team leave` blocks `--accept` if local unsynced outbox commands remain; reconcile with `awr team sync-outbox` or pass `--discard-unsynced`.
- Private local notes (`awr personal`) stay preserved by default (`--keep-local-notes`). Pass `--purge-cache` to clear the selected profile’s cached receipts and metadata. Other profiles and unowned files in `.awr/team/` are preserved.

Export an audited point-in-time Personal AWR directory (anti-split-brain, requires a new empty `--output` directory):

```sh
awr team export-personal --output ../demo-personal-snapshot --dry-run
awr team export-personal --output ../demo-personal-snapshot --apply
awr --project ../demo-personal-snapshot init --accept
awr --project ../demo-personal-snapshot status
```

## Production HTTPS upgrade

For shared internet or company-network deployments, enable TLS termination in front of Observer using [`docker/Caddyfile.team`](../../../docker/Caddyfile.team) (or `--profile tls` with [`docker/team-local-quickstart.yml`](../../../docker/team-local-quickstart.yml)) and follow the full production operator guide in [`team-deploy-pack.md`](team-deploy-pack.md) and [`team-member-handoff.md`](team-member-handoff.md).

## Limits

This quickstart targets single-host small-team setups using one PostgreSQL container and loopback binding by default. Multi-host high availability, separated database owner/app roles, and external TLS certificates are covered in [`team-deploy-pack.md`](team-deploy-pack.md).
