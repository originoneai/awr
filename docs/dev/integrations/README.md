# Host integration layers

AWR is a host-agnostic work runtime. It owns project facts, claims, checkpoints
and evidence. A coding agent owns its model, UI and native conversation. The
product boundary is the shared CLI/MCP contract, not any one editor or agent.

Use three layers. Do not treat a deeper layer as a new product identity.

| Layer | Promise | Form | When to add |
| --- | --- | --- | --- |
| **L0 — generic contract** | Any host that can run a CLI or speak MCP uses the same project state | [Session workflow](session-workflow.md), [MCP tools](../../../crates/awr-mcp/README.md), `awr client bind --client generic` | Default. This is the supported product. |
| **L1 — host note** | A named host was checked against L0 | Short page: merge paths, native IDs, dated verification, limits | After a real host check. Record diffs only. |
| **L2 — optional adapter** | Native lifecycle events can drive AWR checkpoints | `awr client install` and a documented hook dialect | Only when hooks are stable and someone maintains them. Codex and Claude Code; Claude coverage uses simulated events. |

L0 is complete enough to observe work, start/resume sessions and persist
checkpoints. L1 does not add runtime features. L2 does not make AWR that host's
runtime.

## What AWR owns

- Source-backed goals, work, acceptance and evidence
- Sessions, claims, checkpoints and operation receipts
- MCP tools and the CLI, including shared Streamable HTTP

## What the host owns

- Models, agent UI, native conversation IDs and compaction
- Whether MCP is stdio, HTTP or absent
- Whether native hooks exist. If they do not, operators checkpoint manually.

Provider and model strings stored by AWR are labels. They do not select, start
or configure a coding agent.

## Identity

`--client generic` is the L0 identity. Pair it with the host's conversation ID
(`--external-session`). `--session` attaches that conversation to an **active**
AWR session. `--from-session` **resumes** a predecessor and binds the new
conversation to the successor.

`--client` is **required** on binding, progress, show, hook, install and uninstall;
`client status` inspects all supported adapters when the filter is omitted. No dialect is a default,
so those commands require an explicit dialect. `codex`, `kimi` and `claude` are documented native dialects for hook field shapes.
They are not the centre of the product. Unknown `--client` values are rejected;
do not add a new enum for every editor.

Generated hook commands pin their dialect explicitly. Older Codex commands with
`--work` appear as outdated in `client status`; reinstall to replace them with
project-wide adapter commands. Existing bindings and provider metadata retain
their identities.

Host names travel inside the external session ID, not the client enum:
`--client generic --external-session cursor:8f3a…`. The `<host>:` prefix keeps
identities distinct per host without a schema change. Binding records are
append-only and reject unknown fields, so a new `host` column would make new
events unreadable by older binaries; the namespaced ID avoids that. Use
`--provider` and `--model` on session start/resume for display labels.

`awr client install` is L2. Unsupported hosts are expected to stay on L0.

## Current host notes

| Host | Layer | Page | What it adds beyond L0 |
| --- | --- | --- | --- |
| Any CLI or MCP client | L0 | [Session workflow](session-workflow.md) | Shared commands and bind rules |
| Grok Build | L1 + L2 | [Grok note](grok.md) | `.grok/hooks.json` installer, `client mcp-config` TOML snippet, native `--continue` / `--resume` |
| ZCode CLI | L1 + L2 | [ZCode note](zcode.md) | `.zcode/hooks.json` installer, `.zcode/mcp.json` merge, structured hook dialect |
| Kimi Code | L1 + L2 | [Kimi note](kimi.md) | `.kimi-code/hooks.json` installer, `.kimi-code/mcp.json` merge with Team `?catalog=compact` |
| Codex | L1 + L2 | [Codex note and adapter](codex.md) | `.codex/hooks.json` installer, `.codex` grouped MCP merge, AGENTS snippet |
| Claude Code | L2 | [Claude Code lifecycle hooks](claude-code.md) | `.claude/settings.local.json` / shared settings installer, `.mcp.json` merge; simulated events verified |
| Cursor | L1 + L2 | [Cursor note](cursor.md) | `.cursor/hooks.json` camelCase dialect installer, `.cursor/mcp.json` merge, Cloud Agent HTTPS |
| Trae | L1 + L2 | [Trae note](trae.md) | `.trae/hooks.json` installer, `.trae/mcp.json` merge, IDE-compatible hook dialect |
| WorkBuddy | L1 + L2 | [WorkBuddy note](workbuddy.md) | `.workbuddy/hooks.json` installer, `~/.workbuddy/mcp.json` preview, connector trust step |
| Named adapters (WS-024) | controlled | [Named agent host](named-agent-host.md) | Capability negotiation, L0 report, 8 mainstream host adapters, subtask parallelism |
| Claude Code (WS-024) | named | [Claude Code adapter](claude-code-agent.md) | Status/forensics; not auto-startable |
| Team MCP · Codex (TMCP-041) | remote Team | [team-mcp-codex-cli.md](team-mcp-codex-cli.md) | HTTPS Team MCP natural workflow for `codex_cli` |
| Team MCP · Claude Code (TMCP-041) | remote Team | [team-mcp-claude-code.md](team-mcp-claude-code.md) | HTTPS Team MCP natural workflow for `claude_code` |
| Team Web entry (WS-044) | browser / Observer | [team-web-entry.md](team-web-entry.md) | Cookie Web entry distinct from MCP bearer; Team collaboration loop |
| DeepSeek Harness | L1 | [DeepSeek Harness note](deepseek-harness.md) | `dsh-mcp-client` entry in `cordis.patch.yml`, scrubbed environment, `tools/list` fields, fork identity, dated check |
| Windsurf, … | L0 | [Session workflow](session-workflow.md) | `--client generic` with a `host:`-prefixed conversation ID; `awr client detect` and `awr client install --detected` discover installed hosts |

Application hosts that invoke `awr` over argv follow the
[host application contract](../reference/host-contract.md) and
[host workflow](host-workflow.md). That is a program integration, not a
coding-agent L1 note.

## Verification

Configuration, a generated hooks file and a local CLI fixture are not native
activation, MCP tool invocation or business acceptance. An L1 note must say
what was actually called and on which host version. An L2 adapter must keep
`activation_verified: false` until a live trigger and checkpoint receipt exist.

## Adding another host

1. Run the [L0 session workflow](session-workflow.md) against a disposable
   project.
2. Connect MCP if the host has it; call `awr_project_status` and confirm the
   project identity before any mutation.
3. If that is enough for operators, stop. No new page is required.
4. If merge paths or native flags are easy to get wrong, add an **L1** page
   that links here and records only the diff plus a dated check.
5. Do not copy the session tutorial into the host page.
6. Do not add L2 unless native hooks have a stable envelope and a maintainer.

Cursor, Windsurf and similar hosts can enter at L0 or L1.
They do not need a Codex-shaped installer to “count” as supported.
Cursor MCP merge paths are an [L1 note](cursor.md).

- [Delegation ∩ execution authority (TMCP-030)](delegation-execution-auth.md)

## Team MCP authority notes

| Topic | Page |
| --- | --- |
| Delegation ∩ execution auth (TMCP-030) | [delegation-execution-auth.md](delegation-execution-auth.md) |
| PR delivery ∩ review/complete (TMCP-031) | [pr-delivery-review.md](pr-delivery-review.md) |
| GitHub delivery adapter | [github-delivery.md](github-delivery.md) |
| GitLab delivery adapter | [gitlab-delivery.md](gitlab-delivery.md) |
| Gitea / Forgejo delivery adapter | [gitea-delivery.md](gitea-delivery.md) |
| Independent deploy + member handoff (TMCP-041) | [team-deploy-pack.md](../reference/team-deploy-pack.md) |
| Team MCP · Codex `codex_cli` (TMCP-041) | [team-mcp-codex-cli.md](team-mcp-codex-cli.md) |
| Team MCP · Claude Code `claude_code` (TMCP-041) | [team-mcp-claude-code.md](team-mcp-claude-code.md) |
| Team MCP BIZ acceptance (TMCP-051) | [../reference/team-mcp-biz-acceptance.md](../reference/team-mcp-biz-acceptance.md) |
