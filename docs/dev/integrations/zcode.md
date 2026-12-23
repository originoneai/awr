# Using AWR from ZCode CLI

Connect ZCode CLI to an initialized AWR project through project-local lifecycle hooks in `.zcode/hooks.json` and MCP server configuration in `.zcode/mcp.json`. AWR manages project goals, claims, checkpoints, and evidence while ZCode owns its model, TUI, and conversation history.

## Quick setup

Preview and install project-local lifecycle hooks into `.zcode/hooks.json`:

```sh
awr client install --client zcode
awr client install --client zcode --accept --expected-preview <PREVIEW_SHA256>
awr client status --client zcode
```

Preview and merge project-scoped MCP configuration into `.zcode/mcp.json`:

```sh
awr client mcp-config --client zcode
awr client mcp-config --client zcode --accept --expected-preview <PREVIEW_SHA256>
```

For Team-bound projects (`.awr/team-binding.json`), pass `--team` to emit the HTTP MCP endpoint referencing `AWR_TEAM_BEARER`.

## Lifecycle hooks and capabilities

`awr client install --client zcode` registers `SessionStart`, `PreCompact`, `PostCompact`, `Stop`, `SessionEnd`, `Interrupt`, and (when write gates are active) `PreToolUse`.

- **Capability probe**: `awr client probe --client zcode` verifies `zcode --version` on `PATH` and reports `can_observe`, `can_block_pre_write`, and `can_replay_recovery` only when the executable is verified.
- **Session continuation**: pair ZCode's native `--continue` or `--resume <sessionId>` with AWR's `awr team pickup --client zcode --external-session <id>` (or `awr session resume` in personal mode) so work continuity survives across client switches.
- **Uninstalling**: `awr client uninstall --client zcode --accept` removes AWR-managed entries while preserving unrelated ZCode hooks.

## Limits

Installing `.zcode/hooks.json` and passing simulated CLI hook tests confirms adapter installation; live activation remains `activation_verified: false` until a fresh trusted ZCode session fires a hook event and records an observation receipt.
