# Team session feedback

Check `capabilities.session_feedback.version` before using these optional v1
fields. Team schema 34 stores feedback alongside existing sessions and checkpoints.
Old clients remain valid. The existing scoped command envelope, request replay,
session version, context hash and credential checks still apply.

## Client declaration

`session.start` and `session.checkpoint` accept optional `client_info`:

```json
{
  "product": "Example Agent",
  "version": "1.2.3",
  "model": {"id": "example-model", "provider": "example", "source": "host_metadata"},
  "capabilities": {"model": "supported", "usage": "unsupported", "progress": "supported"}
}
```

Omit unknown version/model fields. Each capability is `supported`, `unsupported`
or `unknown` (the default). Model source is `host_metadata` or
`client_configuration`; configuration describes the requested model and does not
prove provider routing. Do not guess model names. A supplied client declaration
replaces the previous declaration; omission preserves it.

These are **caller-declared metadata**, not an authentication method. Actor and
credential-client identity still come from the credential. Formal responsibility,
delegated executor and current claim remain separate. Metadata cannot grant
permission or satisfy an authorized model binding.

## Nonterminal progress

Batch `progress` with an ordinary `session.checkpoint`. Its existing `next_action`
and `open_loops` remain required. For example, add:

```json
{
  "phase": "testing",
  "summary": "Atomic writes implemented; durability checks are next.",
  "completed": ["Implemented atomic storage writes"],
  "blockers": [],
  "artifacts": [{"label": "Implementation", "reference": "src/store.rs"}],
  "tests": [{"name": "durability", "outcome": "not_run"}]
}
```

Phases: `starting`, `implementing`, `testing`, `waiting_user`, `blocked`,
`ready_for_review`, `waiting_dependency`, `reviewing`, `reworking`, `integrating`
and `delivered`. Check `capabilities.session_feedback.declared_phases` or the
advertised command schema before using extensions with an older server.
Every phase, including `delivered`, is descriptive; it does not change work status, create
a user wait, renew a lease, settle execution or accept delivery. Use the existing
operations for those transitions. `execution.report` remains a terminal outcome
claim; do not use it as a progress heartbeat. Effect settlement and artifact
completion are separate. An explicit workspace contract may allow scoped
caller-asserted settlement; unknown/shared effects retain authorized recovery.
See [execution settlement](team-execution-settlement.md).

Keep `progress.summary` nonblank and within **2,048 UTF-8 bytes**. Measure the
decoded string in UTF-8 before sending it. For example, 683 copies of `测`
take 2,049 bytes. The MCP schema publishes this limit as `x-max-utf8-bytes`.
If the summary exceeds the limit, `InvalidInput` identifies
`/args/progress/summary` and reports `actual_bytes` and `maximum_bytes`
without echoing the text. Shorten the summary and submit the corrected
checkpoint. An explicit size rejection leaves the session version unchanged
and still records the request in the access audit.

The completed, blocker, artifact and test lists each allow up to eight entries.
Keep completed items, blockers and references within 1,024 bytes each.
Labels and test names allow up to 256 bytes each.
Optional structured waits live under `progress.waits`
and appear under `structured_waits` in `work.snapshot`, `work.observe`, and
`work.graph`; see [structured waits](structured-waits.md). Tests use `passed`, `failed` or `not_run`, with optional
`reference`. These are reported outcomes and references, not verified evidence.
No files or URLs are fetched automatically. Submit concise, redacted business
facts; raw logs, private prompts and credentials do not belong here.

## Optional host usage

Only submit counters actually exposed by the host and whose meaning is known:

```json
{
  "source": "native_host_event",
  "source_ref": "logs/example-session.jsonl#event-3",
  "counter_id": "host-session-counter-1",
  "scope": "host_session",
  "coverage": "partial",
  "observed_at_unix_ms": 1700000000000,
  "input_tokens": 4000,
  "output_tokens": 500,
  "cached_input_tokens": 1000
}
```

`usage` is a **cumulative snapshot of a named host session counter**, never a
delta, task total or bill. The host session may cover other work. AWR retains
snapshots but does not sum them, allocate them to tasks, estimate cost or invent
coverage. `coverage` is `complete`, `partial` or `unknown` for that host counter.
At least input or output is required; cached input is optional and a subset of
input. Integers must fit JavaScript's safe integer range. Source/counter labels
are at most 128 bytes, `source_ref` at most 1,024 bytes.

Duplicate requests replay their original receipt. Older observations and conflicting same-time samples are rejected across the
session, including counter resets. For the same source/counter, decreasing
counters are also rejected; a host counter reset needs a new `counter_id`. Future timestamps beyond
five minutes are rejected. Unknown host counter semantics mean omit `usage`;
raw events are not automatically added together.

## Read and freshness

`work.observe` keeps the selected session and claim for action guidance. With no
session selector, execution, progress and usage are independently selected from
the current workstream/ownership scope. A reviewer opening a session does not
erase the developer's execution or host counter. An explicit session selector
restricts those observations to that session. Previous ownership is not inherited.
Authorized work readers can see summaries. Raw execution receipts keep their
stricter ownership/reconciliation gate. Missing raw receipts say `permission_restricted`.

When the selected session has a live claim, `work.observe` and the observation
in `work.snapshot` also return `current_progress`. It has the same shape as
`progress` and contains the latest report that matches the current contract
and was recorded in that session since the claim began. An explicit `null`
means the claimant has yet to report on this attempt. For example, a supervisor's
dispatch note stays in `progress` while the new assignee begins work. For
current work, fall back to `progress` only when `current_progress` is absent,
as on an older server or when the selected session has no live claim.

For open work, the phase, reported outcome, blocker, next action and report
attribution in `work.list` and `work.search` use this selection. Guidance and
inbox reminders keep the current attempt's scope.
`structured_waits` and the list's `external_wait` keep the existing report scope
and timestamps. The list marks external waits with their own report's
`stale` flag. The web overview excludes expired self-reports and completed
work from current external blockers. An open user question still applies
to the whole work item.

A supervisor can record delivery before the author's claim expires. Once
the work is completed with a selected receipt for its current contract, list,
search and web detail can show the latest authorized report at or after the
claim report's revision. The reporter and time come from that report. The
assignee and claim history stay unchanged. Reopening the work restores the
current attempt's reporting rules. A valid upstream delivery alone does not
tell the viewer to continue work. The dependent task must also be open.

Execution and reports include `origin` with the recorded actor, credential-client
and session IDs; names are current display labels. `last_participation` identifies
the latest recorded session activity, independently of the live claim. The
selected session's `client`/`model` remain its latest caller declaration, with
`reporting.client_origin` and declaration time. They do not identify the model
that produced a historical execution. Execution model remains unknown when no
execution-time record exists. A bounded `session_execution` contains only advice
inputs, preventing historical display facts from admitting a new session.

Each report includes its checkpoint ID, server report time, caller-declared
provenance and contract match. A later checkpoint without feedback preserves the
last report and its original timestamp. Usage freshness uses the host measurement
time, not ingestion time. A contract mismatch or age beyond 15 minutes marks the
report `stale`; this is an observation age, not proof the Agent stopped working.
The response's `observed_at_unix_ms` is query time, never report time.

`reported_contract_hash` and `recorded_project_revision` identify the stored
report's contract and server audit revision at registration. That revision is
not a claim about the client's last consumed cursor: unrelated audit changes
may preserve its scoped context hash. Reports are selected by this monotonic
recorded revision before receive time, so a receive-clock change does not make
an older report replace a newer one. `report_order_basis` states that basis.
`client_observed_at_unix_ms` retains the known usage measurement time; progress
v1 has no client collection time, so that value stays null. Server receive,
client measurement and current query times remain distinct.

Missing reasons distinguish `no_session`, `client_capability_unknown`,
`client_collection_unsupported` and `not_reported_by_client`. Old clients are
unknown-capability clients; absence is not silently labeled a reporting failure.

## Atomic context and observation

Use `work.snapshot` when one response needs both current context and feedback:

```json
{"protocol_version":1,"op":"work.snapshot","work_id":"API-1","max_context_bytes":65536}
```

It accepts the same work/session selectors and context bounds as `work.prepare`.
The context fields keep the existing hash protocol and can be consumed before
checkpointing. `data.observation` contains the same scoped summaries as
`work.observe`, including separate execution report, artifact verification,
effect settlement and recovery dimensions. `data.snapshot` identifies the
source snapshot, epoch, project revision and server query time. Both sections
come from one authenticated PostgreSQL RepeatableRead transaction. Equal
contract hashes from two separate queries do not prove this runtime consistency.

The complete snapshot data must fit `max_context_bytes` (default 65,536;
maximum 262,144). Required context and observations are not silently truncated;
insufficient space returns `ContextIncomplete`. `work.prepare` and `work.observe`
remain available with their existing hash/budget and permission boundaries.
An optional duplicate context-level hint may be omitted to fit the budget;
the observation and its guidance remain complete. Incomplete context always
selects restoration guidance in both sections.
Snapshot metadata, feedback and advice do not enter the context hash, admit
execution, complete work or increase the raw-receipt visibility grant.

Transient PostgreSQL serialization conflicts use at most eight complete read
attempts with exponential backoff, totaling at most 635 ms of retry delay.
Every attempt starts a fresh snapshot and authenticates again. Denial, invalid
input, missing context and response-budget errors are not retried. No result or
authority escapes an aborted attempt; persistent contention remains an error.
This retry mechanism applies to scoped work queries, not commands or side effects.

## Observer observations and refresh

The Observer bridge prefers `work.snapshot` and validates its work/stream, contract,
revision, source snapshot, epoch, query time and runtime fields. It uses the
legacy `work.prepare`/`work.observe` pair only after an explicit Unsupported
response. Legacy runtime consistency is labeled unconfirmed; denial, context
errors, malformed snapshots and read failures never trigger a downgrade.

The work plan reads each task's status and next action together. An empty
current report clears the previous instruction. If the task read is older
than the grouped list or the two revisions cannot be compared across source
snapshots, the row withholds both fields until the next consistent refresh.
A list without version measurements can still show the task's own report.

The observation response keeps execution outcome reporting, artifact verification,
scoped effect settlement and recovery separate. Missing legacy booleans remain
unknown. Caller-asserted workspace settlement retains its declared basis and
does not become repository integration or task acceptance. Expanded sources
show report/checkpoint and recorded audit versions, supplied measurement time,
receive time and current query time without inferring a client-consumed cursor.
Each execution, progress report and host counter shows its own participant and
session. Counters from different sessions are never added together.

`collaboration.publication` is the recorded publication phase. Detailed work
reads separately measure `collaboration.source_state` using the same source,
fingerprint, projection and publication validation as `delivery.source.status`.
`source_synchronized` is null when no current measurement is available or bounded
history cannot establish the result. Shallow inbox reads return `not_measured`
and a follow-up query rather than scanning the source for every item. The
PostgreSQL snapshot does not freeze the filesystem; source currentness is an
observation during that read and is rechecked before writes.
Publication receipts describe effects **of that operation**, not current task
state. New confirmation receipts label `operation_effects` explicitly; persisted
historical replay receipts remain unchanged. Neither historical confirmation
nor current synchronization by itself proves task acceptance.

Visible idle workspaces refresh on a five-second cadence. The selected task is
read first, followed by a batch of up to 60 tasks with four concurrent reads.
Healthy responses render incrementally; a slow or failed peer does not hold all
feedback. Scoped bridge detail reads have a four-second total deadline, including
legacy fallback; supported browser detail fetches also have a five-second bound.
Mutating commands do not inherit these read deadlines or automatic retries.
Selection, form focus, in-flight deduplication and generation/auth invalidation
remain protected. Hidden pages and active editing pause automatic refresh.

The normal-network p95 target is ten seconds from feedback registration to
render for this bounded visible-page scale, with scoped HTTP responses within
250 ms. Larger projects, legacy multi-query reads, editing pauses or degraded
networks need a separately measured envelope. Synthetic browser/protocol latency
checks do not count as complete native collaboration acceptance.

Optional anonymous GitHub observations run independently with two concurrent
background lookups and a bounded public metadata cache. They never delay AWR
feedback or grant authority. Cached observations retain their original time;
pending/unavailable reads and another-head CI are explicit. Repository delivery
and AWR acceptance remain separate from these presentation observations.
