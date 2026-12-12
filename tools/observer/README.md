# AWR Observer

The Agent-first observation workspace shows project goals, work, delivery evidence, activity and connection state.

## Run from source

Use Node.js 24 or later.

```sh
cd tools/observer
npm ci
npm run build
node server.js --demo
```

The local server listens on <http://127.0.0.1:7390>. For a configured Team service, use
`node server.js --team-url http://127.0.0.1:9908`. Set `--team-public-url` when members connect to a
public MCP address that differs from the proxy's upstream service address. Configure the Team
service's allowed Web origin for this server.

Browser login exchanges a member credential for an HttpOnly session cookie. The workspace uses
that session for authorized reads. Project work continues through the member's connected Agent.

## Find your work

Start in **My work** to see decisions that need you, work you can continue and
what you are waiting for. Opening a suggestion leaves the task unclaimed.
Ask your connected assistant to continue or pick up work. If it cannot confirm
the project or your identity, check the account menu before proceeding.
Signing into the website and authorizing an assistant are separate steps.

Under **Projects**, choose a project and open **Progress**, **Results** or
**Resources**. Results separates review from project closure. A review alone
does not establish business approval or delivery to a recipient. Missing or
incomplete records are identified in the view.

The browser no longer submits task commands, planning decisions, answers or
handoffs. Older clients must use the authorized assistant for those actions.
Member and connection management still require their own permissions. A new
member's temporary passphrase is valid for up to 15 minutes and can be reused
until expiry. Share it through a protected channel, never in chat or a URL.

Open **Progress** and select **Swimlanes and map** for project nodes,
mainline dependencies and collaboration swimlanes. These views share PPO's
renderer, layout and interactions and read current Team state through the
authenticated `/api/team/graph` bridge. Refresh reads the current project again.
Graph pages must agree on a project revision and source snapshot. Incomplete
reads and restricted dependencies are reported explicitly. The frozen personal
database is retained for historical evidence.

## Service ownership

`server/team-bridge.js` owns the existing `/api/team/*` bridge routes, report mapping and upstream
session handling. `server/observation-contract.js` is the single source for read freshness, ordering
and paging semantics. The Vite application imports that same module through its contract alias.

Bridge regressions and their evidence fixtures live under `test/`. The shared display derivations
remain in `src/core/observation/`.

For local project maps and standalone HTML export, use
[Project Progress Overview](../project-progress-overview/README.md).

## Verification

```sh
npm run typecheck
npm test
npm run build
node --test test/*.test.js
```

Build before server tests so the static production assets are available.
