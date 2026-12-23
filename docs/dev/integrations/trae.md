# Using AWR from Trae

Connect Trae IDE or Trae CLI to an initialized AWR project through project-local lifecycle hooks and `.trae/mcp.json`. AWR manages goals, claims, checkpoints, and versioned evidence while Trae owns its model, editor UI, and conversation history.

## Quick setup

Preview and install project-local lifecycle hooks into `.trae/hooks.json`:

```sh
awr client install --client trae
awr client install --client trae --accept --expected-preview <PREVIEW_SHA256>
awr client status --client trae
```

Preview and merge project-scoped MCP server settings into `.trae/mcp.json`:

```sh
awr client mcp-config --client trae
awr client mcp-config --client trae --accept --expected-preview <PREVIEW_SHA256>
```

For Team-bound projects (`.awr/team-binding.json`), add `--team` to generate the HTTP MCP block with `AWR_TEAM_BEARER`.

## Host activation steps

1. Open **Settings → MCP** in Trae and turn on **Enable Project MCP**.
2. Start a fresh trusted Trae session inside the project folder so `.trae/hooks.json` registers.
3. Verify live connection via `awr_query` (`{"child_tool": "awr_project_status", "arguments": {}}`) and inspect `awr client status --client trae` for `activation: observed`.

## Lifecycle hooks and capabilities

`awr client install --client trae` installs `SessionStart`, `PreCompact`, `PostCompact`, `Stop`, `SessionEnd`, and (when write gates are active) `PreToolUse` into `.trae/hooks.json`.

- **Capability probe**: `awr client probe --client trae` checks for `trae` or `trae-cli` on `PATH` and reports `verified_installed` only after a successful `--version` probe.
- **Native dialect**: `awr client hook --client trae` parses tool and lifecycle envelopes and emits both `hookSpecificOutput` and structured decision fields.
- **Uninstalling**: `awr client uninstall --client trae --accept` removes AWR-managed hooks while preserving existing user hooks and settings.

## Limits

Configuration files and simulated hook tests verify local hook parsing and installation; live activation remains `activation_verified: false` until a real Trae session emits a lifecycle event and records a receiver observation.
