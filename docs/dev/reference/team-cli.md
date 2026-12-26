# Team CLI reads and continuity

This guide covers the development build with a separately deployed Team
service. Enable the [Team runtime switch](team-switch.md) before use.

## Connect to a project

Give the assistant its own project credential through the host's secret
settings. With `AWR_TEAM_TOKEN` supplied securely, use the project URL to
connect a checkout once.

```sh
awr --project /path/to/project team join https://team.example/v1/projects/demo/mcp
awr --project /path/to/project team work next
```

The verified connection stores the member and client returned by the service.
The credential stays in a separate local file. When sharing a directory, use
a distinct `AWR_TEAM_BINDING_FILE` per assistant outside version control and
select the same file when returning. Keep credentials out of URLs.
Do not copy bindings or share token files between profiles. When leaving,
check the preview for retained files. Older credentials with unclear ownership
are preserved. Leaving does not revoke access on the server.

A repeated push can return the original receipt without applying a new change.
For a replay, check whether the original snapshot is still active. If the team
has moved on, compare the versions before intentionally applying earlier
content with a new `--request-id` and `--sync --apply`. Keep the original
request ID when retrying the same operation.

An archived item may have been retired before completion. Only an explicit
outcome or an unambiguous completion record restores it as completed when
exporting to Personal. Imported history does not establish Team approval.

For individual remote reads without joining the checkout, a named remote
stores only the environment variable's name in its profile.

```sh
export AWR_TEAM_ENABLED=1
awr --project /path/to/project remote add team-dev \
  --endpoint https://team.example/awr \
  --project-key demo \
  --credential-env AWR_TEAM_TOKEN
awr --project /path/to/project --json team capabilities --remote team-dev
awr --project /path/to/project team work next --remote team-dev
```

`AWR_TEAM_TOKEN` must already contain the issued Bearer credential. No credential
value is stored in the profile or accepted through a new CLI token flag.
`--project` locates the local switch and `.awr/team-remotes/NAME.toml`; the
profile's `project_key` is the server's public project alias. The service binds
tenant, project, actor, client and permissions from its registration and credential.

The endpoint is a **service base address**. This example sends requests to
`https://team.example/awr/v1/projects/demo/query`. Path prefixes are retained,
trailing slashes are normalized, and the alias is encoded as one path segment.
Use HTTPS, or HTTP on loopback for local deployments. Endpoint credentials,
query strings and fragments are rejected. Do not configure an MCP URL or a full
query route: the CLI appends the route without guessing or stripping suffixes.

A bound checkout uses the Team service in its project binding. With no
binding or named remote, `awr team capabilities` reports local capabilities.
A named remote selects the configured service for the individual reads below.
A bound `team command --body JSON` can **write** to the service. Use
`command inspect` to read a prior request without resubmitting it.

## Continue a conversation

Use a verified project binding and an individual connection per assistant.
For hosts without a native hook dialect, use `generic` with a stable,
host-prefixed conversation ID. Never use a credential as the conversation ID.

```sh
awr team work next
awr team pickup --dry-run
awr team pickup --client generic --external-session editor:conversation-17 --json
```

The first two calls do not claim work. The last can start a session and take
responsibility. It checks the bound conversation or a unique current session,
then favors work already owned by this client, an assignment to this member,
and finally an eligible pool task. A supplied task or workstream narrows selection.
A known session can be outside the default workstream. If another conversation
is still working, continue there or choose a different task.

Pickup can read several pages and recheck the selected task. Follow the returned
`next_query` and current guidance before execution. A prior checkpoint describes
unfinished work at the time it was saved. A changed contract needs fresh review.
Taking responsibility does not authorize starting execution.

`client progress` saves local progress. `team publish-checkpoint` publishes a
progress update for a bound conversation. `finish --summary "…"` in a Team
checkout publishes a checkpoint and ends the matching local binding on success.
It leaves the Team session open. Review and completion require separate actions.
The last checkpoint's open items carry forward on a matching contract.
Use `team sync-checkpoint --open-loop` for each item in a replacement list or
`--clear-open-loops` to explicitly resolve all remaining items.
If a response is lost, inspect the original request before retrying. The local
MCP service cannot continue Team work from a historical personal database.
Connect the assistant to the Team endpoint using its own credentials.

Local notes and conversation bindings are separated by connection. Entries
created before connection scoping are retained locally and are not attributed
to a Team member automatically. Inspect historical personal notes with
`AWR_MODE=personal awr personal list`. A new verified binding can resume
from the last shared checkpoint. Local separation does not protect files
against other users who can read the same database.

## Start and report a local execution

From a bound checkout, pick up the task, read its current contract and measure
the inputs you actually used. Include every intended workspace effect in
the scope, repeating `--scope` for separate paths.

```sh
awr team execution start --work "$WORK" --input-digest "$INPUT_SHA256" --scope src
```

Start work only on the original successful admission and within the live
lease. The CLI checks the current caller, session, claim and contract. It
prepares and starts one caller-managed execution. An optional `--session`
confirms the session. A dry run previews the next request without sending it.
If the result is uncertain, inspect the original request and the execution
before proceeding. A replay cannot authorize another run.

Stop the executor and check its effects before publishing. For example, for
a successful workspace run that changed one file and had no external effects:

```sh
awr team execution report "$EXECUTION_ID" --work "$WORK" \
  --outcome succeeded --output-file src/filter.js --observed-path src/filter.js \
  --executor-stopped true --no-external-effects true --note "Filter tests passed"
```

Repeat `--observed-path` for every affected path, including removals and
imports, or explicitly state `--no-changes`. The CLI hashes the exact file
locally and measures the reporting system, architecture and CLI version.
The file contents stay local until a separate evidence submission.
Use `--observed-path` for each change, including files deleted or imported.
Do not include a dependency merely because your tests read it. If a reported
path exceeds the known scope, the CLI stops before sending anything. For a
real out-of-scope change, keep the path and use `--confirm-out-of-scope` to
request recovery. This flag never expands the scope or authorizes acceptance.

Use both declarations only for a workspace settlement and state each
truthfully. If the outcome is unknown, report `unknown` and follow the
recovery instructions. An execution report does not approve or merge work.
See [execution settlement](team-execution-settlement.md) for the full policy.

If inputs changed while an earlier run was only prepared, use the reported
execution ID with `execution start --replace-prepared EXECUTION_ID` and the
newly measured input and scope. The preview shows the cancellation first.
The client requires the current session, live claim, exact preparation and a
confirmed stop before it requests fresh admission. Never reuse an old digest
to make a new workspace match. An uncertain cancellation or start needs
inspection before further work.

## Review a submission

After checking the actual submission and the requested behavior, use
`awr team review --work WORK --review-id ROUND --decision approve --note "…"`
or use `--decision return` with the required corrections. Specify the round
you inspected. The CLI can start a reviewer session without claiming the
author’s work. If you already have a session, supply its ID with `--session`.
The decision receipt includes the session ID for follow-up. Preview with
`--dry-run` to see the next request without writing. Approval does not merge code.

## Submit a published branch without a pull request

For a Team task with a single active local Git connector, finish and report
your local execution first. Publish the development branch to the project's
authorized `origin` separately. From a clean checkout, name the agreed target
branch and the primary file from that execution.

```sh
awr team submit-git --work WORK --target main --file src/result.txt --dry-run
awr team submit-git --work WORK --target main --file src/result.txt
```

The preview reads Team and Git references. It prints the proposed binding and
manifest without sending file contents. The second command selects the exact
commit, sends the named UTF-8 file as evidence and requests independent review.
Use a nonempty file up to 64 KiB whose SHA-256 matches the reported output.
Use the full delivery protocol for multiple manifest entries or binary content.
The command checks that the published tip matches HEAD and contains the
current target. It never pushes, merges or grants approval. The independent
connector must still verify the commit. After an interruption, inspect the
current submission before retrying. After a return, read the feedback, report
a new execution, publish a new commit and use the same command. It replaces
only the current returned version and requests a fresh decision. An open or
approved review, or a concurrent change to that selection, blocks replacement.

Use `submit-delivery` only for a real hosted pull request. A local branch is
not a pull request. A registered URL is a reported observation and cannot
establish successful verification, approval, or integration.

## Individual reads

For the following commands, omit `--remote NAME` to use the project binding.
Global `--project` and `--json` work before or after known subcommands.

The Team command has a workflow-oriented grouped help surface:

```sh
awr team help
awr team help navigation
awr team help inspection
awr team help recovery
awr team help submission
awr team help all
```

Navigation is listed first; inspection contains capabilities and the session,
claim, execution and original-command reads; recovery contains current-ownership
recovery; submission holds the legacy `command` envelope path; and `all` returns
the complete detailed Team command tree. The existing `awr help team` and
`awr team --help` detailed help paths remain unchanged.

| CLI after `awr team` | `awr_team_query` operation | Optional parameters |
| --- | --- | --- |
| `capabilities --remote NAME` | `capabilities` | None |
| `workstream list --remote NAME` | `workstreams.list` | `--limit`, `--cursor` |
| `work next --remote NAME` | `work.next` | `--limit`, `--cursor` |
| `work inbox --remote NAME` | `work.inbox` | `--limit`, `--cursor`, `--max-context-bytes` |
| `work list --remote NAME` | `work.list` | `--workstream`, `--limit`, `--cursor` |
| `work search TEXT --remote NAME` | `work.search` | `--workstream`, `--limit`, `--cursor` |
| `work prepare [WORK] --remote NAME` | `work.prepare` | `--session`, `--workstream`, `--max-context-bytes` |
| `work snapshot [WORK] --remote NAME` | `work.snapshot` | `--session`, `--workstream`, `--max-context-bytes` |
| `work observe [WORK] --remote NAME` | `work.observe` | `--session`, `--workstream`, `--max-context-bytes` |
| `session inspect SESSION_ID --remote NAME` | `session.inspect` | `--work`, `--workstream` |
| `claim inspect CLAIM_ID --remote NAME` | `claim.inspect` | `--work`, `--session`, `--workstream` |
| `execution inspect EXECUTION_ID --remote NAME` | `execution.inspect` | `--work`, `--session`, `--workstream` |
| `command inspect REQUEST_ID --remote NAME` | `command.inspect` | `--work`, `--session`, `--workstream` |
| `work recovery [WORK] --remote NAME` | `work.recovery` | `--session`, `--workstream` |

Prepare, snapshot, observe and recovery require WORK or `--session ID`, and allow both;
the service checks that selectors agree. A workstream alone cannot select a task.
Claim, execution and command inspection require `--work WORK` or `--session ID`
in addition to the positional record ID, and also allow both. Record IDs do not
replace task scope; these individual reads do not look up a work ID in a second request. Session
inspection uses its required positional session directly, with optional
`--work WORK` to confirm task scope. All selectors remain subject to the service's
current authorization and consistency checks.

`--workstream` is a ULID, not a title or external key. If list/search cannot
uniquely select a workstream, specify one from `workstream list`; the CLI does
not pick the first visible stream or aggregate across streams. Search is a
case-insensitive **literal title substring** within the selected workstream.

Limits are 1..100; byte budgets are 1..262144, not token counts. Unspecified
options are omitted so the service remains responsible for defaults. Current
defaults are 50 items for workstream/list/search, 20 for next/inbox, and 65536
bytes for budgeted reads. Work, session, claim, execution and request selectors
are nonempty, at most 128 UTF-8 bytes without controls; they are not trimmed or
required to be ULIDs. Search is at most 512 bytes. Cursors are opaque strings
of at most 4096 bytes.

```sh
awr team work list --remote team-dev --workstream WORKSTREAM_ULID --limit 10
awr team work search 'Observer' --remote team-dev --workstream WORKSTREAM_ULID
awr --json team work prepare WORK_ID --remote team-dev
awr --json team work snapshot --session SESSION_ID --remote team-dev \
  --max-context-bytes 131072
awr --json team work observe WORK_ID --remote team-dev
awr --json team session inspect SESSION_ID --work WORK_ID --remote team-dev
awr --json team claim inspect CLAIM_ID --work WORK_ID --remote team-dev
awr --json team execution inspect EXECUTION_ID --work WORK_ID --remote team-dev
awr --json team command inspect ORIGINAL_REQUEST_ID --work WORK_ID --remote team-dev
awr --json team work recovery WORK_ID --remote team-dev
```

These are business reads. They do not claim work, start execution, report
progress, grant authority, or initialize Personal SQLite state. Normal Team
access audit records are still written. Session/claim/execution, handoff,
planning, access and delivery/review writes continue to use existing interfaces.

## Results, completeness and pagination

JSON mode emits one original service result object on stdout. Keep stdout and
stderr separate. There is no added `result` wrapper: capabilities and
workstream lists are flat, while other operations use their service envelopes.
Unknown fields, nulls, versions, context hashes, permissions and gaps are retained.
Ordinary output summarizes navigation pages; detail reads, including runtime
inspection and recovery, retain the full returned object with terminal controls
escaped. Missing observations are not converted to zero usage,
successful completion, or proof of a running process.

**Exit 0 means a successful read.** A valid Team prepare/snapshot result with
`data.context_complete=false` still exits 0, matching the Team MCP read. JSON
stderr is empty; the flag, `completeness_reasons` and guidance remain in stdout.
Human output explicitly warns about incomplete context. A script that needs
complete context must also check `data.context_complete == true`. This differs
from Personal `work prepare`'s incomplete-context exit convention. A server
error such as HTTP 409 `ContextIncomplete` exits 1 with no result on stdout.
Neither complete context nor a successful read grants execution admission.

Runtime inspection also exits 0 for ended sessions, expired/released claims and
failed/settled executions. `lease_live`, `effects_settled`, `artifact_verified`
and `settlement_basis=caller_asserted` describe different facts; successful
inspection does not renew a lease, resume execution or prove independent
acceptance. Permission-hidden receipt details remain null.

`command inspect` accepts the **original request ID** and preserves the service's
`data.state`. Both `committed` and `unknown` are successful reads (exit 0).
`unknown` means no committed receipt is currently visible; it does not establish
that the original command failed, never ran or cannot still commit. Human output
states this uncertainty. The CLI does not generate a new request ID, replay a
command or repeat external effects. Planning and delivery outcome protocols
retain their separate entry points.

`work recovery` returns at most two session/checkpoint candidates belonging to
the current ownership binding. It is not full session history. Empty `items`
is a successful read. Checkpoint actions and context hashes are historical;
follow current guidance and read fresh `work prepare` before continuing. The CLI
does not automatically resume work. Session/claim/execution/command inspection
and recovery do not accept `--limit`, `--cursor` or `--max-context-bytes`.

Each invocation issues one query. For paginated operations, pass `next_cursor`
unchanged with the same operation and filters to continue. The CLI does not
preflight capabilities, automatically retry, follow hints, or restart an expired
cursor. After source/permission changes, start a fresh traversal explicitly.

An inbox page can have no items **and still have a continuation cursor**; it
does not establish that the project has no coordination items. Continue until
the cursor is null. Next's resume list is limited to 20 independently of item
pagination; `resume_truncated` remains visible. A `next_query` may name an
operation outside the fourteen CLI reads; use MCP for unsupported operations.
Snapshot uses one service transaction, rather than combining separate reads.

## Personal to Team migration

Preview or submit a provenance-preserving Personal AWR migration into an authenticated
Team project without mutating `.awr/state.db` or forging Team completion receipts or claims:

```sh
export AWR_TEAM_ENABLED=1
# Default read-only preview (computes dependency closure & SHA-256 provenance digests)
awr --project /path/to/personal-project --json team migrate --work W-2

# Export a deterministic read-only provenance bundle without touching Team
awr --project /path/to/personal-project team migrate --export-bundle ./migration-bundle

# Apply idempotently via reviewable Team planning suggestions
awr --project /path/to/personal-project --json team migrate \
  --remote team-dev --workstream main --apply
```

Dry-run is the default when `--apply` is omitted. Authoritative source files (`GOALS.md`,
`work-ledger.yaml`, and configured sources) are indexed in memory, and `.awr/state.db` is
opened strictly read-only to capture local evidence and checkpoint SHA-256 provenance
digests. Imported Personal records stay labeled as unverified Personal provenance and gain
no Team completion receipt, lease, or claim authority until reviewed through Team.

## Failures and verification

Domain/transport failures exit 1; usage errors exit 2. In JSON mode errors are
one object on stderr. Server codes and diagnostic extensions are retained,
including unknown codes and errors such as `{"code":"Busy"}` without a
message. Consumers must use `code`, not require an error message. Existing
Personal errors retain their previous format.

Client failures use `TeamTransport`, `TeamTimeout`, `TeamRedirect`,
`TeamHttpError`, `TeamResponseInvalid`, or `TeamResponseTooLarge`, with a message
and structured details. Requests have a 35-second total deadline, never follow
redirects, and accept at most 2 MiB of response bytes. This transport limit is
separate from the service context budget. No truncated result or raw proxy HTML
is printed as a successful read; HTTP client diagnostics and credentials are
not echoed.

`team_query_cli` tests invoke the native CLI against a mock service. The server's
`workstream_cli` tests additionally compare all fourteen reads against
authenticated MCP with a process-owned PostgreSQL fixture. Runtime records are
created through domain commands, inspected before and after termination, and
checked for unknown results and scope mismatches. A second client verifies that
existing execution receipts are hidden from other readers, committed
command outcomes remain client-bound, and all five runtime reads reject a client
after its target workstream read grant is revoked, including through an existing
MCP connection. These tests preserve domain facts and check normal audit writes
separately:

```sh
cargo test -p awr-cli --test team_query_cli --test team_cli --test team_switch --locked
cargo test -p awr-server --features pg-tests --test workstream_cli --locked
```

The PostgreSQL fixture uses only `AWR_TEAM_TEST_DATABASE_URL` (or its documented
loopback default) and creates a uniquely named test database. It never adopts
the runtime database. It builds the native CLI through Cargo to locate the
correct executable. Interface/fixture coverage does not claim live Agent
workflow acceptance or released package support.
