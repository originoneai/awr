# Unreleased

Personal CLI/MCP release changes are listed in [0.8.1](0.8.1.md),
[0.8.0](0.8.0.md) and [0.7.0](0.7.0.md).
The Team/Observer changes and standalone library work below remain outside the packaged releases.

## Added

- Read-only goal coverage aggregation (`awr goal coverage [--cached]` and MCP `awr_goal_coverage`,
  negotiable via capability `goal.coverage` and listed under `query.coherent_snapshot`): aggregates
  declared goals, supporting non-archived works with per-status counts, `uncovered_goal` (in-service
  `active`/`confirmed` goals with no live non-cancelled work), and `orphan_work` (live works
  referencing a missing, cancelled, or archived goal) at the project's live `project_revision`.
  Goals with an unrecognized status (for example a typo such as `activ`) stay listed in `goals` and
  are omitted from both `uncovered_goal` and `orphan_work`. See
  [CLI / MCP contract](../reference/cli-mcp-contract.md#goal-coverage).

- The generic Team read adapter (`POST /api/team/read`) now serves the real `work.next`
  response. Upstream's identity-scoped navigation read carries only
  `{ data, project_revision, protocol_version }` — no scope/snapshot attribution
  envelope — so the OBS-002 envelope check rejected every real `work.next` as
  `BadGateway`. `work.next` is now treated as what it is: the response must still be
  well formed (protocol version, object `data`, valid `next_cursor`) and is still
  refused if it claims `execution_authorized`, but no envelope is required or
  fabricated for it. Its freshness planes say the truth: `authoritative` is
  `not_measured` (a bare `project_revision` is not a comparable measurement and never
  borrows another clock), `page_read` is `measured`, and `report_received` follows the
  usual contract. Envelope-carrying reads are unchanged.

- A compact Team MCP tool catalog for clients whose model provider caps the size of a tool schema
  (AWR-TF-014AN). Moonshot's API refuses `awr_team_command` because its full input schema is about
  130 KB (`schema exceeds maximum allowed size`), which stopped every Kimi Code turn against a Team
  MCP project. An MCP URL with `?catalog=compact` lists the same tools in the same order without the
  per-operation `allOf` branches of their input schemas (about 43 KB for the command tool) and says
  so in the tool description. `properties.op.enum` still names every operation,
  `awr_team_input_contract` still reads the exact input of one operation from the full catalog, and
  every call is still checked against the full schema. The default and `?catalog=full` are
  unchanged; any other value, or the parameter given twice, is refused when listing.

- One observation freshness and coverage contract for the Observer Team reads (AWR-OBS-002): every
  read (`POST /api/team/read`, `/api/team/inbox-detail`, `GET /api/team/inbox`, `GET /api/team/work`)
  carries a `freshness` envelope that presents the report-received clock, the authoritative
  measurement (project revision, source snapshot, coordinator epoch, query time) and the page-read
  clock side by side. Each plane is exactly `measured`, `stale`, `failed` or `not_measured`, and one
  state never substitutes for another: an unmeasured plane says so instead of borrowing another
  clock's value, a stale report-received plane is decided by the service's own declaration
  (`progress.stale`, or the age against the service-declared `reporting.stale_after_ms`), a stale
  authoritative plane is always decided against the bridge's own declared bound — never the
  report's — with `stale_after_ms` and `age_ms` reported next to every measurement, and a failed
  read keeps its clocks with the planes marked `failed`. The bridge's default bounds
  (`OBSERVATION_STALE_AFTER_MS`, `READ_TIMEOUT_MS`, `OVERVIEW_DEADLINE_MS`) are exported constants
  of the contract module. The pure ordering rule lives in `tools/observer/server/observation-contract.js` (importable by
  the bridge and the browser): an incoming authoritative measurement replaces the held one only for
  the same source snapshot and coordinator epoch with a numerically higher or equal revision; a
  lower revision never replaces; anything else is incomparable and says so. The generic read route
  and the coordination detail route share one attribution semantics: the response must belong to
  the requested work, workstream and scope, a read response that claims `execution_authorized` is
  refused, and a single-object read whose query names an identity must echo it (`READ_ECHOES`) — a
  response that omits the echo is refused rather than unattributable. `GET /api/team/overview`
  composes with a declared `coverage` (authorized scope enumeration, per-stream succeeded/failed,
  enumerated versus server-reported totals, truncation with a resume cursor, per-part as-of and the
  bridge's own `read_at_unix_ms`): a capped enumeration is declared truncated instead of counted as
  all, a non-auth part failure retains the confirmed pages with their as-of and resume cursor, an
  auth/permission revocation clears the whole response, a mixed-revision composition claims no
  common version, and the whole composition answers within one deadline with whatever is left
  unread declared failed as `ReadTimeout` rather than as empty data.

- Team evidence keeps the caller's claim and the recorded outcome of an execution apart. `evidence.submit` compares a
  claim bound to an execution with the Team's record of it (same work, scope, contract and input digest; a claim of
  success against a recorded failure or cancellation, or the reverse) and refuses a provable contradiction as
  `EvidenceInvalid` before anything is stored. In its response `claimed_success` is what the caller said,
  `execution_success` is now the recorded outcome and null until the execution is terminal (it used to repeat the
  claim), and `execution_consistency` says `consistent`, `unverifiable` or `contradicted` and why, always with
  `independent_verification: false`. `evidence.inspect` and the review provenance recompute the same answer when
  they are read, and only after the work binding, the replay of the evidence digest, the current review contract and
  the current work binding of the execution; otherwise they say `unverifiable` with a reason and show no execution
  fact. Completion and integration keep their strict result binding. No schema change.

- Governed work in a Team: a snapshot may declare governance (`governance.json`, written by
  `PublishPrepOptions::governance`), the Team reuses the Core admission rules on its own facts, and
  `admission.decide` records decisions attributed to the verified caller (`planning.approve`, a
  different person for independent review). Claim, dispatch and execution prepare and start answer
  `AdmissionRequired` until the decision is current; a package without governance cannot replace a
  governed snapshot. A review round records the governed scope it opened under, so a change of the
  definition, the examples or the policy of that work needs a new review and touches no other work.
  Review decisions take findings whose severity is derived from the record: for governed work a
  return needs a blocking finding, an approval resolves the open ones, a re-review covers the open
  blocking findings and the delta, and a new non-blocking finding in a later round is deferred
  instead of reopening it. New schema version 58 (`snapshot_governance`, `work_governance`,
  append-only `work_admissions`, `review_rounds.governance_binding`, append-only `review_findings`).
  See [Team governance](../reference/team-governance.md).

- The contract of a context packing kernel with no store (`awr-context-kernel`, a library crate, not in the binaries): a request of fixed
  text chunks with stable names, entities and revisions, required and ranked optional chunks, atomic groups and a token or byte budget;
  a result that is a consistent partition of it; `validate_request` and `check_result` that say why a request or a result is refused, with
  a corpus of 69 offline cases. Mandatory content is never dropped to fit, unsupported input fails by name, and nothing a result carries
  says anything of authority, readiness or acceptance. The packing itself moves out of `awr-context` in a later step. See
  [context packing kernel](../reference/context-component.md).

- The capabilities of the Team workstream protocol say, for each of the five result layers (work readiness,
  execution admission, context completeness, delivery observation, completion validity), which Team operations carry
  it and which entries of the personal CLI and MCP server have no Team operation, with the reason; the report is checked
  against the protocol's own operation lists. Asking for such an entry is still refused as `Unsupported`.

- A bounded, read-only observation entry in the Observer Team bridge (`POST /api/team/read`): every implemented Team
  query is reachable except the deferred full ops audit (`audit.history`, `audit.export`, `audit.count`); commands are
  never exposed, an arbitrary command or a full audit export cannot be requested. Each operation's selectors, paging and
  byte budgets are checked against a hand mirror of the service's `WorkstreamQuery` rules — guarded by a drift test that
  reads the service's query list — selector values are never echoed in errors, per-operation response limits apply
  (`artifact.segment` pages stay at 64 KiB), and unsupported operations, denials, timeouts, partial pages and stale
  cursors come back as explainable errors. The bridge adds no identity and grants no authority: the upstream service
  reauthorizes the caller's own cookie session on every forwarded read. The `awr_team_command` MCP description now
  matches the fixed delivery capability it declares.

- Goal drift guard on work completion (`GoalDrift` error code): claiming a work item (`work.claimed`
  or `session.started` with `claim: true`) records `goal_fingerprints` for the work's `supports`
  goal edges. Before committing `work complete` (CLI or MCP `awr_work_transition` with
  `action=complete`), AWR compares the current goal section fingerprints against the latest claim
  snapshot and refuses mismatches with `GoalDrift` (`details.work`, `details.drifts`). Releasing and
  re-claiming the work refreshes the snapshot; `work reopen` is not blocked so closed work can
  always be reopened after a goal changes. Drift detection relies on goal `section_fingerprint`
  (produced by Markdown and directory goal sources; `yaml-ledger-v1` goals currently carry no
  `section_fingerprint`). See [CLI / MCP contract](../reference/cli-mcp-contract.md).

## Changed

- `awr init` and `awr takeover` stop at the secret boundary only for the documents the intake maps (#661):
  sources found by conventional name or directory, `README.md` and `AGENTS.md`, `--manifest` sources, or
  the sources of a reviewed draft. A refused document outside the mapping no longer stops the intake: it is
  listed by path and size with `sha256: null`, is not read as a source, and is named without its content as
  `path:line (category)` (ten at most, with the exact count) in a draft observation, in `refused_documents`
  of the `init --json` preview, and in the takeover record and receipt; plain takeover output prints the
  count. A finding in a mapped document stops as before. A reviewed draft that maps a refused document stops
  at it, and a takeover then suggests leaving the file out of the reviewed mapping. Projects without findings
  get the same draft and output as before.

- Follow-ups of the early digest check: `delivery.integration.prepare` now refuses evidence whose declared output digest or
  stored artifact digest differs from the settled execution's reported output with the same 409 `EvidenceInvalid` reasons,
  digest prefixes and repair as `review.open` (stage `prepare`), instead of the generic refusal; the refusal at an approving
  `review.decide` is written for the reviewer (return the round); a present but malformed declared digest is shown as
  `invalid` instead of `none`; the input contracts of `evidence.submit`, `delivery.evidence.submit`, `review.open` and
  `delivery.submit_and_request_review` state the rule; and such a refusal is audited as `failed` instead of `unknown`.
  An already prepared integration whose evidence no longer binds is refused at its lease, dispatch or recheck with guidance
  of its own (reject the prepared intent while it is prepared or leased; inspect it once it is dispatched), and the refusal at
  `review.decide` names `/args/round_id`. No schema change.

- Evidence for a workspace-settled execution is checked against the execution's reported result when a review
  round is bound to it, not only at completion and integration. `review.open` and an approving `review.decide`
  refuse it with HTTP 409 `EvidenceInvalid` when the `payload.output_digest` it declares or the sha256 of its stored
  artifact differs from the output the execution reported; the response lists every failing reason, shows 12-character
  digest prefixes and names the repair (new evidence with matching digests, or a new execution that reports the
  stored artifact's hash). `evidence.submit` still accepts such evidence (one execution can have auxiliary evidence)
  and reports the relation in `execution_consistency.result_binding`. Works whose completion does not verify an exact
  result, and executions that are not workspace-settled, are unchanged. No schema change.

- A work that delivers a selected candidate into a repository (a connector is configured for it, a
  candidate is selected and its completion policy can be integrated) can no longer be completed before
  that candidate's integration is confirmed. `delivery.finalize` and `work.complete` (and the library
  `ReviewStore::complete`) are refused with HTTP 409 `IntegrationNotConfirmed` unless an integration of
  the selected candidate is `confirmed` for the current binding, and the `reason` names the missing
  step: `integration_not_prepared`, `integration_prepared`, `integration_dispatched`,
  `integration_unknown`, `integration_rejected`, `integration_target_changed` (rebuild on the new
  target) or `integration_confirmation_not_current`. `work.prepare` and `work.inbox` show an
  `integration` step instead of `finalization` until then. All other works behave as before,
  completion receipts that already exist are not changed, and an integration confirmation
  still never creates a completion receipt by itself. See
  [delivery integration](../integrations/delivery-integration.md#finalize-only-after-the-integration-is-confirmed).

## Fixed

- Single-port Team deployment (`docker/Dockerfile.team`, `docker/team-single-topology.yml`,
  `docker/Caddyfile.team`, `examples/team-mcp-deploy/team-service.compose.toml.example`) now runs
  dedicated `awr-server` and Node 24 `observer` targets so browser Observer API calls
  (`/api/team/*`) route through `tools/observer/server/team-bridge.js` instead of returning `404`
  from `awr-server --web-dist`. `tools/observer/server.js` keeps its default `127.0.0.1` loopback
  binding and origin guards intact while adding explicit opt-in `--host` (`AWR_OBSERVER_HOST`),
  `--allowed-host` (`AWR_OBSERVER_ALLOWED_HOSTS`), `AWR_OBSERVER_TEAM_PUBLIC_URL`, and
  `--proxy-team-api` (`AWR_OBSERVER_PROXY_TEAM_API=1`) flags to forward `/v1/*` (excluding internal
  `/v1/web/*`), `/oauth/*`, `/.well-known/*`, and `/webhooks/*` transparently to `--team-url` with
  strict `Host` enforcement, streaming MCP SSE passthrough, and browser cookie isolation. Added
  `scripts/team-deploy/build-team-release.sh` to build and checksum-verify version-pinned
  `awr-server --features tls` + Observer release bundles and updated deploy-pack validation and
  schema guidance (`awr-server check` / schema 70+).

- Mapped documentation with empty-or-placeholder environment parameter expansions (such as
  `token: "${CUBEJS_API_TOKEN:-}"`, `${VAR:?}`, and `${env:AWR_ENGINEERING_TOKEN}`) or
  `Authorization: Bearer`/`Basic` placeholder headers (such as
  `"Authorization": "Bearer ${env:AWR_ENGINEERING_TOKEN}"`) is no longer rejected as
  `labelled_value`. Before, `placeholder()` recognized only bare `$VAR` and `${VAR}`, so
  Docker Compose / POSIX empty-default expansions like `${CUBEJS_API_TOKEN:-}` in a mapped
  root `README.md` stopped `awr init` (and `ASSIGNMENT` also matched `{CUBEJS_API_TOKEN:` inside
  the braces). Non-empty fallback defaults (such as `${VAR:-secret}` or `${VAR:-0}`), message-bearing
  `${VAR:?msg}`, and non-placeholder `Bearer`/`Basic` values remain rejected, and closing
  delimiters on quoted placeholders now require a valid token boundary so glued suffixes such as
  `export PASSWORD="${VAR:-}"secret` or `export PASSWORD=""secret` are caught as well.
  `SECRET_POLICY_VERSION` moves from 11 to 12 and FTS `POLICY_VERSION` moves from 13 to 14 so
  existing search caches rebuild on first read.

- A command that needs a live claim now says what to do when the claim is no longer live.
  `claim.renew`, `execution.prepare`, `execution.start` and `delivery.candidate.select` still
  refuse it with HTTP 409 `LeaseExpired` and the message `lease expired`, and the body now adds
  `reason: "claim_lease_expired"`, a `next_step` and `action_guidance`: an expired claim cannot be
  renewed; read `session.inspect` and `work.prepare`, settle or cancel an unfinished execution,
  call `claim.acquire` with the current `expected_session_version` and `expected_work_version`,
  and continue only with the new claim. The text is fixed, repeats no value of the request and is
  identical over HTTP, the Web entry and MCP. Before, the body held only the code and the message,
  and a member whose claim had expired needed two failed attempts to find `claim.acquire`.
  `LeaseExpired` from any other command (the source publication commands, the delivery workers, a
  settlement that races with expiry in `execution.report`) and every other refusal are unchanged
  (AWR-TFQ-024).

- `awr_team_planning_draft` in `create` mode with a `candidate_id` that already exists no longer
  answers `resumed: true` for a different request. Only a retry of the creation that candidate
  recorded (same changes, suggestion IDs, spec roots, goal keys, self-approve policy and author)
  resumes; any other request is refused before any command is reserved as `InvalidInput` with the
  reason `candidate_exists_with_different_request`, `differs_in`, the existing candidate's
  `candidate_id`, `draft_revision`, `candidate_digest` and `state`, and a next step (use `edit` with
  that `candidate_id`, or `create` with a new one or none). Before, a supervisor that reused a
  candidate ID with new changes was told the draft was created while it still held the old changes
  (AWR-TFQ-023).

- A `succeeded`, `failed` or `cancelled` `execution.report` for a caller-managed run admitted
  under a stored workspace settlement policy must now state `executor_stopped` and
  `no_external_effects` in `workspace_settlement` as `true` or `false`. A report that omits
  `workspace_settlement`, omits either declaration or leaves it `null` (the placeholder of
  `terminal_reporting`) is refused with HTTP 400 `InvalidInput`, reason
  `settlement_declaration_incomplete`, `invalid_field` naming the declaration and
  `request_reserved: false`. Nothing is recorded, so the same `request_id` works with both
  declarations. Before, such a report was committed as unsettled: the execution became `unknown`,
  the task's recovery was blocked and its reservations were marked unknown, and only a
  `project_admin` reconcile could clear it, so the member's run stopped. Outcome `unknown`, explicit
  `false` declarations, other settlement mismatches and runs without a stored policy are unchanged
  (AWR-TFQ-022).

- A work that was integrated, completed and written back to the source is no longer shown as stale
  after a later plan activation that left its contract alone. Before, every activation made the
  project snapshot differ from the one recorded with the selection and the source publication, so
  `work.observe` reported the delivered work's candidate, review round and integration binding as
  not current, `delivery.source.status` reported `source_synchronized` false,
  `delivery.neutral.inspect` reported its selection and facts as not current, and the Observer
  said the earlier integration record does not apply to the current result, although the delivered
  bytes and the contract had not changed and nothing could repair it. A completed work now stays
  current while its contract hash is the same in the current snapshot, and turns stale when an
  activation changes it. The reads of a work that is not completed, integration preparation,
  dispatch, the reservation of a new inspection, `delivery.schedule` and
  `delivery.submission.describe` are unchanged (AWR-TFQ-021).

- `awr_team_planning_draft` in `edit` mode without a `candidate_id`, or whose mode is neither
  `create` nor `edit`, is now refused before any command is reserved or candidate created:
  `InvalidInput` at `/candidate_id` (constraint `required_when_editing_a_draft`) or at `/mode`
  (`create_or_edit`), with the next step. `edit` changes an existing planning candidate by the
  `candidate_id` of your earlier `create`; to start a draft, including a change to existing work,
  use `create` with the changes (each one carries the exact prior definition in `before`).
  The tool description and schema say what `mode` means. Before, such a request was answered with
  the generic "query fields or bounds are invalid" text, and a supervisor that picked `edit` for
  existing work could not recover (AWR-TFQ-020).

- `review.inspect` of an open round now ends its reading guidance with the reviewer's next step:
  read what the delivery service observed in `delivery.neutral.inspect`, then record the decision
  with `review.decide` (approve or reject, with a reason that states what was verified and what
  could not be). A source revision that the reviewer cannot verify (no source locator disclosed)
  is a limit to state in the decision, not a reason to withhold it; approval still integrates and
  delivers nothing. For a candidate without a source revision the note says that
  `delivery.integration.prepare` refuses it. Before, the reviewer was told only that the revision
  needs an authorized-channel check "else version unverified", and a careful reviewer agent read
  the review as blocked and made no decision. The neutral inspection and decided rounds are
  unchanged (AWR-TFQ-019).

- The next-action guidance after a repository target moved no longer tells the developer to
  update against the current target, or to rebuild, "in a new admitted execution"
  (AWR-TF-014AN). It appeared in the integration inspection of a rejected integration, in the work
  inbox of the developer who owns the rejected work and in the `IntegrationNotConfirmed` refusal
  for `integration_target_changed`. An admitted execution scope checks every observed workspace
  effect, imported baseline paths included, so that update failed with a scope violation whenever
  the new target touched files outside the work's scope. The guidance now says to update the
  workspace as a separate baseline step before the next coding execution begins, then retest in a
  new admitted execution and publish a new candidate; all three places build the text from one
  module. Wording only: no rule, schema or protocol changes.
