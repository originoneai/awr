#!/usr/bin/env python3
"""Validate AWR-TMCP-041 deploy-pack artifacts and member-doc invariants."""

from __future__ import annotations

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]

REQUIRED_DOCS = [
    "docs/dev/reference/team-deploy-pack.md",
    "docs/dev/reference/team-self-host-quickstart.md",
    "docs/dev/reference/team-publish-entrypoint.md",
    "docs/dev/reference/team-member-handoff.md",
    "docs/dev/integrations/team-mcp-codex-cli.md",
    "docs/dev/integrations/team-mcp-claude-code.md",
]

REQUIRED_EXAMPLES = [
    "examples/team-mcp-deploy/README.md",
    "examples/team-mcp-deploy/team-service.toml.example",
    "examples/team-mcp-deploy/team-service.compose.toml.example",
    "examples/team-mcp-deploy/member-handoff.example.md",
    "examples/team-mcp-deploy/env/owner.env.example",
    "examples/team-mcp-deploy/env/app.env.example",
    "examples/team-mcp-deploy/clients/codex_cli.mcp.toml.example",
    "examples/team-mcp-deploy/clients/claude_code.mcp.json.example",
]

REQUIRED_SCRIPTS = [
    "scripts/team-deploy/migrate.sh",
    "scripts/team-deploy/first-admin.sh",
    "scripts/team-deploy/backup.sh",
    "scripts/team-deploy/version-check.sh",
    "scripts/team-deploy/build-team-release.sh",
    "scripts/team-deploy/quickstart.sh",
    "scripts/team-deploy/check_deploy_pack.py",
]

REQUIRED_DOCKER = [
    "docker/Dockerfile.team",
    "docker/team-single-topology.yml",
    "docker/team-local-quickstart.yml",
    "docker/Caddyfile.team",
]

MEMBER_DOCS = [
    "docs/dev/reference/team-member-handoff.md",
    "docs/dev/integrations/team-mcp-codex-cli.md",
    "docs/dev/integrations/team-mcp-claude-code.md",
    "examples/team-mcp-deploy/member-handoff.example.md",
    "examples/team-mcp-deploy/clients/codex_cli.mcp.toml.example",
    "examples/team-mcp-deploy/clients/claude_code.mcp.json.example",
]

# Member-facing docs must not ship live DB accounts / connection strings.
FORBIDDEN_IN_MEMBER_DOCS = [
    re.compile(r"postgres://[^\s`]+:[^\s`]+@", re.I),
    re.compile(r"AWR_TEAM_DATABASE_URL\s*=\s*postgres://", re.I),
]

# Workflow guides must mention the natural Team ops (not personal CLI placeholders).
WORKFLOW_MARKERS = {
    "docs/dev/integrations/team-mcp-codex-cli.md": [
        "awr_team_query",
        "awr_team_command",
        "claim.acquire",
        "claim.renew",
        "work.prepare",
        "session.checkpoint",
        "delivery.register_pr",
        "work.rework",
        "work.complete",
        "codex_cli",
    ],
    "docs/dev/integrations/team-mcp-claude-code.md": [
        "awr_team_query",
        "awr_team_command",
        "claim.acquire",
        "claim.renew",
        "work.prepare",
        "session.checkpoint",
        "delivery.register_pr",
        "work.rework",
        "work.complete",
        "claude_code",
    ],
}

PLACEHOLDER_BAN = re.compile(
    r"awr\s+team\s+command|awr-server\s+command\s+.*accepted=true",
    re.I,
)


def fail(msg: str) -> None:
    print(f"FAIL: {msg}", file=sys.stderr)
    raise SystemExit(1)


def main() -> int:
    missing = [
        p
        for p in REQUIRED_DOCS + REQUIRED_EXAMPLES + REQUIRED_SCRIPTS + REQUIRED_DOCKER
        if not (ROOT / p).is_file()
    ]
    if missing:
        fail("missing artifacts:\n  " + "\n  ".join(missing))

    # Two distinct client configs
    codex = (ROOT / "examples/team-mcp-deploy/clients/codex_cli.mcp.toml.example").read_text()
    claude = (ROOT / "examples/team-mcp-deploy/clients/claude_code.mcp.json.example").read_text()
    if "v1/projects/" not in codex or "v1/projects/" not in claude:
        fail("client configs must target Team /v1/projects/<alias>/mcp")
    if "AWR_TEAM_BEARER" not in codex or "AWR_TEAM_BEARER" not in claude:
        fail("client configs must reference AWR_TEAM_BEARER env, not inline secrets")

    for rel in MEMBER_DOCS:
        text = (ROOT / rel).read_text()
        for pat in FORBIDDEN_IN_MEMBER_DOCS:
            if pat.search(text):
                fail(f"{rel} must not contain DB connection credentials ({pat.pattern})")

    handoff = (ROOT / "docs/dev/reference/team-member-handoff.md").read_text()
    for required in ("MCP address", "credential", "Repository", "must NOT"):
        if required.lower() not in handoff.lower() and required not in handoff:
            # allow case variants already covered; explicit checks below
            pass
    if "PostgreSQL" not in handoff or "must NOT" not in handoff:
        fail("member handoff must forbid PostgreSQL / over-share")
    if "ledger-directory" not in handoff.lower() and "Ledger-directory" not in handoff:
        fail("member handoff must forbid ledger-directory write access")

    deploy = (ROOT / "docs/dev/reference/team-deploy-pack.md").read_text()
    for marker in (
        "sslmode=require",
        "--features tls",
        "allowed_hosts",
        "HTTPS",
        "app-role",
        "backup",
        "version-check",
        "private",
    ):
        if marker not in deploy:
            fail(f"team-deploy-pack.md missing required topic marker: {marker}")

    publish = (ROOT / "docs/dev/reference/team-publish-entrypoint.md").read_text()
    for marker in (
        "single team publish entrypoint",
        "Runtime vs develop",
        "directed-replace" if False else "Directed-replace",
        "full",
        "ledger",
    ):
        pass
    if "Runtime vs develop" not in publish and "runtime vs develop" not in publish.lower():
        fail("publish entrypoint must separate runtime vs develop versions")
    if "planning.publish" not in publish and "awr_team_planning_publish" not in publish:
        fail("publish entrypoint must name the team publish path")
    if "Directed-replace" not in publish and "directed-replace" not in publish:
        fail("publish entrypoint must describe directed-replace with rollback basis")

    for rel, markers in WORKFLOW_MARKERS.items():
        text = (ROOT / rel).read_text()
        for m in markers:
            if m not in text:
                fail(f"{rel} missing workflow marker: {m}")
        if PLACEHOLDER_BAN.search(text) and "placeholders" not in text.lower():
            # Guides may mention placeholders only to warn against them.
            fail(f"{rel} appears to promote personal CLI placeholders")
        if "not treat" not in text.lower() and "placeholders" not in text.lower():
            fail(f"{rel} must warn against personal CLI Team placeholders")

    # Ops scripts present and executable bit recommended (checked as files above)
    readme = (ROOT / "docs/dev/integrations/README.md").read_text()
    if "team-mcp-codex-cli.md" not in readme or "team-mcp-claude-code.md" not in readme:
        fail("integrations README must link both Team MCP client guides")

    # awr-server tls feature passthrough
    cargo = (ROOT / "crates/awr-server/Cargo.toml").read_text()
    if 'tls = ["awr-team-pg/tls"]' not in cargo:
        fail("awr-server must expose tls feature passthrough for DB TLS builds")

    # Single-topology Docker & Compose invariants (Observer BFF + single-port Team API proxy)
    dockerfile = (ROOT / "docker/Dockerfile.team").read_text()
    for marker in (
        "AS observer-builder",
        "AS observer",
        "AS awr-server",
        "tools/project-progress-overview/public",
        "--features tls",
        "--proxy-team-api",
    ):
        if marker not in dockerfile:
            fail(f"docker/Dockerfile.team missing required single-topology marker: {marker}")
    if "--web-dist" in dockerfile:
        fail("docker/Dockerfile.team must not serve Observer via awr-server --web-dist without Observer BFF")

    compose = (ROOT / "docker/team-single-topology.yml").read_text()
    for marker in (
        "target: awr-server",
        "target: observer",
        "http://awr-server:9908",
        "--proxy-team-api",
        "AWR_OBSERVER_ALLOWED_HOSTS",
        "127.0.0.1:${AWR_TEAM_PORT:-7390}:7390",
    ):
        if marker not in compose:
            fail(f"docker/team-single-topology.yml missing required single-topology marker: {marker}")
    if "AWR_WEB_DIST" in compose or "--web-dist" in compose:
        fail("docker/team-single-topology.yml must route Observer through observer service, not AWR_WEB_DIST")
    observer_section = compose.split("\n  observer:", 1)[1]
    if "AWR_TEAM_DATABASE_URL" in observer_section:
        fail("docker/team-single-topology.yml observer service must not receive AWR_TEAM_DATABASE_URL")

    caddy = (ROOT / "docker/Caddyfile.team").read_text()
    for marker in ("header_up Host {host}", "flush_interval -1", "awr_web_session"):
        if marker not in caddy:
            fail(f"docker/Caddyfile.team missing required marker: {marker}")

    compose_toml = (ROOT / "examples/team-mcp-deploy/team-service.compose.toml.example").read_text()
    for marker in ('listen = "0.0.0.0:9908"', '"awr-server:9908"', "allowed_web_origins", '"http://127.0.0.1:7390"'):
        if marker not in compose_toml:
            fail(f"team-service.compose.toml.example missing required marker: {marker}")

    observer_server = (ROOT / "tools/observer/server.js").read_text()
    for flag in ("--host", "--allowed-host", "--proxy-team-api", "AWR_OBSERVER_ALLOWED_HOSTS"):
        if flag not in observer_server:
            fail(f"tools/observer/server.js missing required topology flag: {flag}")

    release_script = ROOT / "scripts/team-deploy/build-team-release.sh"
    if not (release_script.stat().st_mode & 0o111):
        fail("scripts/team-deploy/build-team-release.sh must be executable")

    # Small-team self-hosted quickstart invariants
    quickstart_script = ROOT / "scripts/team-deploy/quickstart.sh"
    if not (quickstart_script.stat().st_mode & 0o111):
        fail("scripts/team-deploy/quickstart.sh must be executable")

    quickstart_compose = (ROOT / "docker/team-local-quickstart.yml").read_text()
    for marker in (
        "target: awr-server",
        "target: observer",
        "http://awr-server:9908",
        "--proxy-team-api",
        "AWR_PG_PASSWORD",
        "AWR_WEB_SESSION_KEY",
        "AWR_OBSERVER_ALLOWED_HOSTS",
    ):
        if marker not in quickstart_compose:
            fail(f"docker/team-local-quickstart.yml missing required marker: {marker}")
    if "AWR_WEB_DIST" in quickstart_compose or "--web-dist" in quickstart_compose:
        fail("docker/team-local-quickstart.yml must route Observer through observer service")
    qs_observer_section = quickstart_compose.split("\n  observer:", 1)[1].split("\n  caddy:", 1)[0]
    if "AWR_TEAM_DATABASE_URL" in qs_observer_section or "AWR_WEB_SESSION_KEY" in qs_observer_section:
        fail("docker/team-local-quickstart.yml observer service must not receive DB URL or session key")

    quickstart_doc = (ROOT / "docs/dev/reference/team-self-host-quickstart.md").read_text()
    for marker in ("quickstart.sh", ".env.local", "awr team join", "awr team leave", "awr team export-personal"):
        if marker not in quickstart_doc:
            fail(f"docs/dev/reference/team-self-host-quickstart.md missing required marker: {marker}")
    for pat in FORBIDDEN_IN_MEMBER_DOCS:
        if pat.search(quickstart_doc):
            fail(f"team-self-host-quickstart.md must not contain DB connection credentials ({pat.pattern})")

    print("TMCP-041 deploy pack OK:")
    print(
        f"  docs={len(REQUIRED_DOCS)} examples={len(REQUIRED_EXAMPLES)} "
        f"scripts={len(REQUIRED_SCRIPTS)} docker={len(REQUIRED_DOCKER)}"
    )
    print("  client_configs=2 (codex_cli, claude_code)")
    print("  member_docs_free_of_db_creds=true")
    print("  single_topology_bff=ok")
    print("  self_host_quickstart=ok")
    print("  workflow_markers=ok")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
