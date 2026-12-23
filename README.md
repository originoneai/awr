<div align="center">

<img src="docs/assets/awr-logo.png" alt="AWR logo" width="88" />

# AWR

**Let your AI team keep complex projects moving—from goal to verified delivery.**

The open-source project delivery platform for people and AI.

[English](README.md) · [简体中文](README.zh-CN.md)

[![License: Apache 2.0](https://img.shields.io/badge/license-Apache%202.0-2563eb)](LICENSE) [![GitHub release](https://img.shields.io/github/v/release/originoneai/awr?color=2563eb)](https://github.com/originoneai/awr/releases) [![npm](https://img.shields.io/npm/v/%40originoneai%2Fawr?label=npm&color=2563eb)](https://www.npmjs.com/package/@originoneai/awr) [![PyPI](https://img.shields.io/pypi/v/originoneai-awr?color=2563eb)](https://pypi.org/project/originoneai-awr/)

[![Official website](https://img.shields.io/badge/Visit_the_website_%E2%86%92-145dff?style=for-the-badge)](https://awr.originoneai.com/) [![Quickstart](https://img.shields.io/badge/Get_started_%E2%86%92-e8f0ff?style=for-the-badge&logoColor=145dff)](#quickstart)

[Documentation](docs/) · [Releases](https://github.com/originoneai/awr/releases) · [Report an issue](https://github.com/originoneai/awr/issues) · [Contribute](CONTRIBUTING.md)

</div>

---

AWR connects **goals, workstreams, dependencies, context and acceptance** into
one project delivery workflow. It is built for **one person coordinating several
agents, and teams delivering a shared project**—starting with complex software
projects.

Changing sessions, models or collaborators should preserve the project's goals,
constraints and verified progress. Parallel work should have clear ownership
and handoffs. At every stage, you should be able to tell **what is ready, what is
waiting, what has been verified, and where the effort went**.

People set direction and review outcomes; agents do the work. AWR connects their
work to the same project through **CLI/MCP**, with Team collaboration developing
on that foundation. The availability labels below distinguish the published
release from development on `main`.

## Why AWR

| Core value | What changes for your project | Availability |
| --- | --- | --- |
| **See all your local projects in one place** | Search AWR-managed project cards, then inspect project nodes, mainline dependencies and collaboration swimlanes in the bundled Project Progress Overview. | **0.7.0** · [Project Hub](docs/dev/reference/local-project-hub.md) |
| **Keep the goal through every handoff** | Goals, shared rules, decisions and unfinished work stay connected. A successor receives the current task's required context and checkpoint, so the project can continue across sessions and agents. | **0.6.0** · [Continuity](docs/dev/integrations/context-continuity.md) |
| **Run independent workstreams in one project** | Frontend, backend and testing keep their own tasks, context and ownership while sharing project constraints. Work ownership, session attribution and scoped context are supported; authenticated transport isolation and resource scheduling are still in development. | **0.6.0 foundation** · [Workstreams](docs/dev/reference/workstreams.md) |
| **Depend on a verified delivery** | Bind downstream work to an accepted artifact and contract version. When that dependency changes, recheck affected consumers according to their adoption policy. | **In development** · [Delivery dependencies](docs/dev/reference/workstreams.md#cross-workstream-dependencies) |
| **Know what “done” actually means** | Connect completion claims to version-bound evidence. Track implementation, verification, merge and release as separate facts; Team review adds explicit reviewer and approval records. | **0.6.0 evidence foundation**; [Team delivery review](https://github.com/originoneai/awr/blob/main/docs/dev/integrations/pr-delivery-review.md) **in development** |
| **See what each outcome costs** | Attribute recorded usage and time to work and its owning workstream. Keep actual costs, API-equivalent estimates, unknowns and observation coverage distinct; count shared effort once. | **In development** · [Usage and time](https://github.com/originoneai/awr/blob/main/docs/dev/reference/usage-time-observation.md) |

These capabilities belong to the same project model. A person coordinating
several agents can need the same dependency, review and accounting discipline as
a larger team. Workstream isolation concerns project state and supported
operations; physical process isolation depends on the execution host.

## See a project move from goal to delivery

**Illustrative workflow · advanced workstreams are in development.**
This example explains the collaboration model; it is not an executed benchmark.

<p align="center">
  <img src="docs/assets/awr-delivery-workflow.png" alt="A shared customer-portal goal connects frontend, backend and testing workstreams. Frontend builds the UI in parallel, then adopts verified backend API v1 for integration. Testing verifies the combined result before review. Dependency changes trigger checks for affected consumers; session handoffs retain the same project. Implementation, verification, merge, release, evidence, cost and time remain distinct facts." width="960" />
</p>

1. **Agree on the outcome.** Define a customer portal's requirements, shared
   constraints and acceptance criteria before splitting the work.
2. **Make progress in parallel.** One agent builds the UI, another implements
   the API, and a third prepares acceptance checks. Each workstream carries its
   relevant context and ownership.
3. **Join through a verified version.** UI work can proceed immediately;
   integration waits for an accepted API delivery, then adopts that exact
   version and its evidence.
4. **Continue through change.** A successor uses the current checkpoint and
   dependency records. A changed contract triggers checks for affected consumers;
   a fixed, accepted version remains bound unless revoked.
5. **Review the delivered result.** Inspect the combined result against its
   acceptance criteria, with separate implementation, verification, merge and
   release records.
6. **Account for the effort.** Associate observed usage and time with the work
   and outcome; show gaps explicitly when a host does not expose complete data.

## What you can use today

The **0.8.1** CLI/MCP packages provide source-backed goals and tasks,
dependency navigation, focused context, session claims and checkpoints,
version-bound evidence, a [shared HTTP MCP service](docs/dev/reference/mcp-service.md)
for multiple clients/projects, and Personal Workspace file exchange.

This release adds **a bundled local Project Hub and Project Progress Overview**,
with searchable project cards, daily action queues, three progress graphs, table filters and sorting,
offline exports, and one recoverable background service. Optional work definitions
and governance help keep decomposition, admission and rework tied to the goal.
Team surfaces are compiled in but **off by default**; see the
[Team runtime switch](docs/dev/reference/team-switch.md). It does not provide an
authenticated Team service in the packages.
See [what changed in 0.8.1](docs/dev/release/0.8.1.md).

Both npm and PyPI packages embed [Project Hub](docs/dev/reference/local-project-hub.md)
and its assets in the native payload. `awr overview` opens the local workspace;
you can also visit its address directly after the first CLI/MCP use.
[Observer](tools/observer/README.md) provides the source Team observation workspace.

**Development on `main` (`1.0.0-rc.1` source tree):** published npm/PyPI packages stay at
**0.8.1** ([release notes](https://github.com/originoneai/awr/releases/tag/v0.8.1)). Source
builds on `1.0.0-rc.1` add four major capabilities verified by automated and PostgreSQL 17
integration suites, with live human native-client acceptance tracked separately in the
[1.0-rc capability and verification matrix](docs/dev/reference/v1-capability-matrix.md):

- **Eight coding-agent hosts out of the box:** Claude Code, Codex, Grok, ZCode, Kimi, Cursor,
  Trae, and WorkBuddy via `awr client detect`, `awr client install --detected` / `--all`, and
  `awr client mcp-config`.
- **Full Personal ↔ Team lifecycle:** `awr team push`, `awr team migrate`, `awr team join`,
  `awr team leave` (dry-run preview, unsynced outbox safety gate, local note preservation),
  `awr team export-personal` (audited anti-split-brain Personal export with SHA-256 provenance),
  plus private local notes (`awr personal`) and explicit promotion (`awr team promote`).
- **One-command self-hosted Team service:** [`scripts/team-deploy/quickstart.sh`](scripts/team-deploy/quickstart.sh)
  and [`docker/team-local-quickstart.yml`](docker/team-local-quickstart.yml) generate private
  `0600` `.env.local` secrets, start PostgreSQL, run migrations, launch `awr-server` behind
  Observer's single-port proxy, and print a copy-ready `awr team join` command
  ([self-hosted quickstart](docs/dev/reference/team-self-host-quickstart.md)).
- **Multi-agent parallel coordination, five-fact delivery, and revocable lessons:** Local Git,
  GitHub, GitLab, and Gitea (Forgejo) delivery adapters alongside the reproducible 20-pair
  PostgreSQL 17 lesson reuse benchmark ([`lessons-ab.md`](docs/dev/benchmarks/lessons-ab.md)).

## Quickstart

### 1. Install AWR

Choose one package manager. Both install the native `awr` and `awr-mcp` commands.

```sh
npm install -g @originoneai/awr@0.8.1
```

Or, inside a Python virtual environment:

```sh
python -m pip install originoneai-awr==0.8.1
```

```sh
awr --version
```

**Previously installed AWR?** The package names are now `@originoneai/awr`
and `originoneai-awr`. Uninstall the old package before installing the new one;
the `awr` / `awr-mcp` commands and existing project state stay the same. Follow
the [package migration steps](docs/dev/release/DISTRIBUTIONS.md#migrate-from-the-previous-package-names).

Prebuilt packages support **macOS 15+ (Apple Silicon and Intel)**,
**Linux x64/arm64 (glibc 2.39+)** and **Windows x64**. Launchers require
Node 22.14+ or Python 3.9+. See the
[0.8.1 installation and upgrade guide](https://github.com/originoneai/awr/blob/v0.8.1/docs/dev/release/DISTRIBUTIONS.md).

**First use starts the local workspace.** After installation, the first ordinary
AWR command (including `awr --version`) or an Agent connection through the local
`awr-mcp` starts the background web service automatically. Then open
**<http://127.0.0.1:7381>** directly; `awr overview` is a convenient browser shortcut,
not a prerequisite. Installation alone does not start a process. If port 7381 is
occupied, AWR selects a free local port; run `awr overview status --json` to find
the actual URL. After the service is killed, the next CLI/MCP use restarts it
without creating duplicate instances.

**Upgrading from 0.6.0:** the project database stays at schema 14. Back up project
state and the per-user Hub directory before upgrading. Reindex sources once to
refresh changed projections; keep the matching backup for rollback. See the
[upgrade checklist](docs/dev/release/DISTRIBUTIONS.md#upgrading-from-060).

**Upgrading from 0.5.x:** stop existing writers and back up `.awr/state.db`
(with SQLite's backup API), your sources and the old binaries first. The explicit
source refresh migrates SQLite schema 7 to 14; the new tables are additive. Older
binaries cannot open schema 14; rollback needs the matching pre-upgrade snapshot.
See the [upgrade guide](https://github.com/originoneai/awr/blob/v0.8.1/docs/dev/release/DISTRIBUTIONS.md#upgrading-from-05x-schema-7--14).

### 2. Connect your project

Run these commands from your project directory. Replace the example goal with
the outcome you want to deliver.

```sh
awr init --goal "Deliver a customer portal with verified sign-in"
```

Review the proposed sources and mappings, then accept the same goal:

```sh
awr init --goal "Deliver a customer portal with verified sign-in" --accept
awr status
awr intake inspect
```

Initialization preserves existing project sources and proposes missing structure.
If intake reports `NeedsOrganization`, let your agent complete the goals, tasks
and acceptance criteria before starting implementation. See the
[project intake guide](docs/dev/TAKEOVER.md) for custom fields and existing ledgers.

### 3. Install your agent's lifecycle hooks

Use a [current source build](CONTRIBUTING.md) (`1.0.0-rc.1`) for these installers. Detect
locally installed coding agents, preview hook adapters, or generate MCP configuration:

```sh
awr client detect
awr client install --detected
awr client mcp-config --client claude
```

To target one host explicitly (for example Codex), preview its configuration first:

```sh
awr client install --client codex
```

Review `configuration`, `path` and `preview_fingerprint`. Replace `PREVIEW_SHA256`
with that fingerprint, then accept the reviewed preview:

```sh
awr client install --client codex --accept --expected-preview PREVIEW_SHA256
awr client status --client codex
```

Supported `--client` dialects are `claude`, `codex`, `grok`, `zcode`, `kimi`, `cursor`, `trae`,
and `workbuddy` (or batch via `--detected` / `--all`). Start a fresh trusted host session,
then inspect receiver observations with `awr client status` and probe host binaries with
`awr client probe`. For the 0.8.1 packages or another host, use the
[manual working agreement](docs/series/agents.md#hosts-without-lifecycle-hooks).

You can inspect progress at any time with `awr status`. For the explicit
claim → context → checkpoint workflow, see the
[session guide](docs/dev/integrations/session-workflow.md).

<details>
<summary><strong>Connect through MCP instead</strong></summary>

After initialization, add an entry like this to your client's MCP configuration.
Use the client's documented configuration format and your project's absolute path.

```json
{
  "mcpServers": {
    "awr": {
      "command": "awr-mcp",
      "args": ["--project", "/absolute/path/to/your/project"]
    }
  }
}
```

Reconnect the client and confirm the project identity before making changes.
For multiple clients and projects, use the
[shared HTTP MCP service](docs/dev/reference/mcp-service.md). See the
[MCP reference](crates/awr-mcp/README.md) for configuration and tool discovery.

</details>

### 4. Open the local project workspace

```sh
awr overview
```

Search the cards for projects already managed by AWR. Select one to inspect its
nodes, mainline dependencies or collaboration swimlanes, and use **Back to projects**
to return. **Take over project** creates a pending card from an absolute directory
path and provides instructions for your Agent. **Delete** hides a card persistently.
Use **Refresh projects** when needed; the list does not poll every minute.

Opening a personal project reads its latest recorded SQLite state. **Sync project sources**
is the explicit action for importing source-file changes. On `main`, select **Change task status**
beside the current status to cancel a task or confirm completion for work covered
by the project’s ordinary-work policy.

**Team projects in the development build** open the verified team page when
available. Ask your connected assistant to “continue my work and tell me what
still needs checking.” Local notes stay on your device. Only progress the team
has received can help someone else continue. See [working with several assistants](docs/dev/integrations/team-agent-workflow.md#one-outcome-several-assistants).

## Architecture

<p align="center">
  <img src="docs/assets/awr-architecture.png" alt="Project Markdown and YAML remain the source of truth. AWR indexes project state, compiles focused context and stores checkpoints and evidence. People and AI agents use CLI or MCP to obtain context and record progress; reviewed changes go back to the project sources." width="960" />
</p>

1. **Your files hold the intent.** Markdown/YAML describe goals, plans, work,
   constraints and decisions; AWR indexes them without silently replacing them.
2. **AWR maintains continuity.** Local state holds projections, sessions, claims,
   checkpoints and evidence. Context compilation runs locally and makes no model
   calls; revision checks protect writes from stale state.
3. **People and agents do the work.** CLI/MCP connects the facts to the chosen
   host. Agents bring their own models, tools and conversations; reviewed changes
   and progress return to the project.

AWR preserves **project continuity across finite context windows**. Native
compaction and the agent's private conversation remain host responsibilities;
recorded checkpoints do not reconstruct unrecorded history. See
[context continuity](docs/dev/integrations/context-continuity.md).

## Agent ecosystem

Use the agent you already work with. **The common entry point is CLI/MCP**;
optional lifecycle adapters provide deeper integration where supported.

| Entry point | Documentation |
| --- | --- |
| Claude Code | [Hook & MCP setup](docs/dev/integrations/claude-code.md) · [Session workflow](docs/dev/integrations/session-workflow.md) |
| Codex | [L1 host note and optional L2 adapter](docs/dev/integrations/codex.md) |
| Grok | [Host integration note](docs/dev/integrations/grok.md) |
| ZCode | [Host integration note](docs/dev/integrations/zcode.md) |
| Kimi Code | [Host integration note](docs/dev/integrations/kimi.md) |
| Cursor | [Client configuration](docs/dev/integrations/cursor.md) |
| Trae | [Host integration note](docs/dev/integrations/trae.md) |
| WorkBuddy | [Host integration note](docs/dev/integrations/workbuddy.md) |
| DeepSeek Harness | [Host integration note](docs/dev/integrations/deepseek-harness.md) |
| Application or custom harness | [Host contract](docs/dev/reference/host-contract.md) · [1.0-rc capability matrix](docs/dev/reference/v1-capability-matrix.md) |

Hook availability and activation depend on the host. A configuration file alone
does not prove an automatic checkpoint or handoff occurred.
[Integration layers and boundaries](docs/dev/integrations/README.md).

## Put the context budget into the current task

AWR compiles focused project context locally, without an additional model call.
This gives the agent the relevant goals, rules, dependencies and evidence within
a budget, reducing the need to read every project source on each handoff.

On the [public, reproducible context benchmark](docs/dev/benchmarks/README.md):

| Input material | Tokens | Reduction vs. reading all sources |
| --- | ---: | ---: |
| Complete Markdown/YAML corpus | 18,955 | — |
| Largest rendered task context | 4,998 | **73.6%** |
| Largest complete CLI JSON response | 12,748 | **32.7%** |

The sample contains **150 synthetic tasks**, with all **39 active tasks** checked
and **676/676 required facts** retained. Counts use `o200k_base` with a 5,000-token
context budget. The baseline is reading every source, not optimized retrieval.
JSON metadata adds overhead. These figures measure input material, **not total
model bills or answer quality**; chat history, model output and MCP framing are
excluded.

A separate [30-run workflow comparison](docs/dev/benchmarks/workflow.md) reduced tool
calls by **18–27%** and returned text by **3.4–4.7%** while retaining the same
completion contracts. It does not measure real model-token or billing savings.
Context compilation measured **108 ms at p95** on one Apple M3 Max/macOS host
(30 calls after warmup), not a concurrency guarantee.

## Project updates

| Resource | What you will find |
| --- | --- |
| [Releases](https://github.com/originoneai/awr/releases) | Published changes, installation artifacts and upgrade notes. |
| [Issues](https://github.com/originoneai/awr/issues) | Bug reports, feature requests and design proposals. |
| [Pull requests](https://github.com/originoneai/awr/pulls) | Development and review; merged source may precede a package release. |
| [Official website](https://awr.originoneai.com/) | Product overview and usage entry points. |

## Contributors

Thanks to everyone who improves AWR through code, documentation, bug reports and
real project feedback. See the [contribution guide](CONTRIBUTING.md) to get started.

[![AWR contributors](https://contrib.rocks/image?repo=originoneai/awr)](https://github.com/originoneai/awr/graphs/contributors)

## Community and support

- [Report a bug or suggest a feature](https://github.com/originoneai/awr/issues/new/choose).
- [Review or contribute a change](https://github.com/originoneai/awr/pulls).
- [Build from source and run checks](CONTRIBUTING.md).

When reporting a problem, include the AWR version, operating system, reproducible
steps and redacted output. Keep credentials and private project sources out of
public reports.

## License

AWR is licensed under [Apache License 2.0](LICENSE).
