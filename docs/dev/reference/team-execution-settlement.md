# Team execution settlement contracts

**Development on `main`: explicit source contracts and caller-managed workspace
settlement, with readable artifact verification and independent Agent review.**
Published 0.5.1 packages do not provide this Team capability. Native team business
acceptance is separate from database regression checks.

A task's execution report, artifact verification and effect settlement are
different facts. A caller can report that work stopped; this does not prove
that an external process stopped, that an artifact meets its acceptance
criteria, or that a repository change was integrated.

## Explicit independent workspace agreement

Contract V3 adds one closed `execution_settlement` policy:

```json
{
  "mode": "independent_workspace_v1",
  "workspace_id": "worker-a"
}
```

This agreement is for caller-managed work with workspace-local effects and no
shared external operation. `workspace_id` is a stable, opaque identity, not a
filesystem path, sandbox proof or permission grant. It uses 1–128 ASCII bytes,
starts with a letter or digit, and otherwise allows letters, digits, `.`, `_`,
`:` and `-`. Different workspaces require different identities; an execution
must use the identity selected by its task contract.

The contract requires nonempty scoped paths and verification requirements,
with `completion_policy: caller_managed_execution_and_agent_review`. That
policy keeps caller evidence at its original trust level and requires
accessible artifact bytes and an independent Agent review before completion.
Selecting the workspace policy grants neither trusted executor authority nor
human approval, and cannot select self-review or `ordinary_confirm` instead.

Before preparing an update after a stale-target integration rejection, compare
the target and workspace. Include imported baseline paths in the intended
effects, as well as edited paths. If any exceed the current task scope, stop
and ask the supervisor for a separately source-reviewed exact-path baseline
task before importing. `baseline_transition` records provenance only; neither
it nor an update instruction expands scope or settles an unknown execution.

The workspace policy, completion policy, scope and verification requirements
are part of the canonical contract hash. Changing them creates a new contract
basis; it cannot reinterpret a previous run or receipt.

## Publish from an authoritative source

Add the policy to the selected work item in a YAML workstream ledger:

```yaml
id: API-1
title: Implement the inventory API
workstream: api
paths:
  - src/inventory
acceptance:
  - Inventory responses satisfy the agreed API contract
verification_requirements:
  - Independently verify the delivered artifact and API checks
completion_policy: caller_managed_execution_and_agent_review
execution_settlement:
  mode: independent_workspace_v1
  workspace_id: worker-a
```

Publish preparation emits contract `awr-team-contract-v3` for this item,
bundle `awr-team-workstreams-v3`, and parser version `awr-team-workstreams/3`.
Other items preserve their existing contract codec and semantic hash. A V3
bundle can contain V1, V2 and V3 contracts; existing dependency assurance and
same-workstream restrictions still apply.

The preview's `execution_settlement_diffs` identifies the exact work item and
old/new policy. Adding, changing or removing the policy is visible. When no
policy changes exist, this field is omitted, preserving legacy preview output.
Removing the source policy returns that item's codec to the one appropriate
for its remaining fields; it does not rewrite historical execution facts.

## Report an ordinary workspace outcome

Preparation stores the source-selected policy. Admission stores the selected
execution mode and the original lease generation. A caller cannot add a policy
to a historical run, change its workspace, or obtain attestation authority by
including new report fields. Caller-managed V3 reservations use the declared
workspace as a lexical namespace; named and integration resources retain their
project-wide protection. A distinct workspace identifier is an agreement, not
evidence that two processes actually use separate clones or isolated Git data.

`execution.report` accepts an optional, closed `workspace_settlement` declaration
in its existing arguments. Replace the illustrative identities, versions and
SHA-256 values with the current preparation, admission and claim facts:

```json
{
  "session_id": "current-session",
  "expected_session_version": "1",
  "execution_id": "admitted-run",
  "expected_execution_version": "2",
  "outcome": "succeeded",
  "output_digest": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
  "observed_paths": ["src/inventory/result.json"],
  "note": "Workspace execution stopped with no external effects.",
  "workspace_settlement": {
    "workspace_id": "worker-a",
    "input_digest": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    "environment_digest": "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc",
    "claim_id": "current-claim",
    "expected_fence": "1",
    "expected_lease_version": "1",
    "executor_stopped": true,
    "no_external_effects": true
  }
}
```

The outer command still requires its current project, workstream, work,
ownership, coordinator epoch, contract and request binding. The environment
digest references the measured environment; keep credentials and environment
dumps outside the record. For a successful workspace run, `output_digest` is
the digest of the artifact bundle that will be submitted for review.

For a run admitted as `caller_managed` under a stored settlement policy, a
report with outcome `succeeded`, `failed` or `cancelled` must state both
`executor_stopped` and `no_external_effects` as JSON booleans. The
`terminal_reporting` template carries them as `null` placeholders; replace each
with `true` or `false`. The two declarations are independent facts.
`executor_stopped` is `true` when nothing of yours is still running for this
execution; the AWR execution record stays `running` until you report, which does
not matter. `no_external_effects` is `true` when the run had no external effects
(defined in [Workspace effects and repository delivery](#workspace-effects-and-repository-delivery)).
Write `false` only for the declaration you cannot truthfully assert, including
prior or unknown external effects, or report outcome `unknown` if you do not
know what happened; both keep the recovery path for an authorized operator.

A terminal report that omits `workspace_settlement`, omits either declaration or
leaves it `null` is refused before any write with `InvalidInput`, reason
`settlement_declaration_incomplete`, `invalid_field` naming the missing
declaration (for example `/args/workspace_settlement/no_external_effects`) and
`request_reserved: false`. Omission is never treated as a declaration. The
refusal writes no receipt and changes no execution, task, reservation or
recovery state, so the same `request_id` can be sent again with both
declarations. An outcome `unknown` report needs no declarations. Runs without a
stored settlement policy keep their previous behavior.

MCP command discovery exposes this declaration and its closed fields. The schema
keeps both declarations optional and nullable without a default, so a client
can never fill them in automatically.
Construct the review artifact before reporting success, hash its exact bytes,
then submit the same bytes through `artifact_text` or decoded `artifact_hex`.
Keep `payload.output_digest` and the execution report bound to that hash. The
server separately checks the submitted bytes; passing tests alone cannot supply
the stopped/effect assertions. Other execution policies retain their distinct
output and artifact digest semantics.

Before requesting independent review of Git work, make sure the reviewer can retrieve the exact
commit and its parents from an authorized source or a verifiable bundle. A commit ID in a report
does not provide the Git objects. Do not update the shared target or send credentials to enable
review. Workspace settlement grants no publication rights.

For a review without a delivery route, `review.inspect` can expose a read query under
`data.review.submission.artifacts` for the primary evidence bound to the round. Use
`segment_query` when offered to read all parts. Check the bytes against the digest and verify
the Git changes separately. A readable report alone establishes neither repository access nor
delivery. If the commit cannot be inspected, request the missing evidence before approval.

Completion and repository integration need one digest in four places: the
output the settled execution reported, the `payload.output_digest` the evidence
declares, the receipt's, and the sha256 of the stored artifact. The service says
so early, while a repair is cheap. `evidence.submit` only reports the relation
(`execution_consistency.result_binding`: `matches` or `differs`, the failing
reasons and 12-character digest prefixes) and never refuses it, because one
execution can have auxiliary evidence. `review.open` and an approving
`review.decide` refuse evidence for a succeeded workspace-settled execution when
a relation fails, with `EvidenceInvalid` and the reasons
`evidence_declares_no_output_digest`,
`declared_output_digest_differs_from_execution_result`,
`evidence_has_no_stored_artifact` and
`artifact_digest_differs_from_execution_result`, all failing ones at once. The
repair is new evidence whose declared digest and stored artifact both have the
reported hash, or a new execution that reports the hash of the stored artifact;
a review round opened on the new evidence then completes as before.

Integration prepare applies the same relations with the same reasons (stage `prepare`) before its generic refusal, and tells the
supervisor to ask the author for new evidence; an approving `review.decide` is told to return the round instead.
Integration prepare names only these output relations; an input digest mismatch still ends in its generic refusal there.

Not caught early, and left to the late checks at integration prepare and completion: evidence submitted by an actor other than the execution's
executor, evidence that names no execution, an execution with no recorded result digest or that is not workspace-settled, a receipt output
digest that differs from the recorded result digest after a recovery or a late report, and the coverage of `artifact_refs`.

Settlement requires a running caller-managed V3 execution, a current matching
contract, the original current claim and fence, and the exact admitted path
reservations. The `independent_workspace_v1` policy also requires a live lease.
The admitted scope must be nonempty and unique. Unknown or shared resources,
another unresolved run, prior receipts or outbox exposure, dependency/planning
blocks, a preexisting recovery barrier, or observed paths outside admission keep
the conservative recovery path. No subset release or blanket barrier clearing
is allowed. Malformed declarations and identity/version mismatches refuse
without writing a report.

Success, failure and cancellation can release only the exact admitted workspace
resources. All remain `caller_asserted`; failure and cancellation leave the task
unfinished. A false stop/effect declaration, an unknown outcome, or an expired
V1 lease records the caller's observations without claiming settlement. A
terminal report with an omitted or `null` declaration is refused unchanged (see
[Report an ordinary workspace outcome](#report-an-ordinary-workspace-outcome)). V1 checks the live lease again before the transaction finishes.
After a same-fence renewal, the report binds the current lease version while
reservations retain their original admission generation.

| Fact | Ordinary settled report | Completed artifact and review chain |
| --- | --- | --- |
| `terminal_reported` | `true` | `true` |
| `artifact_verified` | `false` | `true`, after reading and hashing the bytes |
| `effects_settled` | `true`, only for admitted workspace paths | Same bounded workspace basis |
| Task complete | `false` | Only after every current completion gate passes |
| Execution assurance | Caller assertion | `caller_asserted_workspace_settled` |
| Human approval / trusted execution | Neither is inferred | Neither is inferred |

The caller receipt binds the run, workspace policy, input/environment, session,
client, ownership, contract, epoch, fence, original admission generation, current
claim version and exact released reservations. Completion rechecks that closed
receipt, its digest and current run bindings, re-reads finalized artifact bytes,
requires their SHA-256 to match the reported bundle, and verifies the independent
Agent review. Missing, altered or unrelated artifacts, self-review, invalidated
reviews and changed contracts remain failures. The old lease need not stay live
while an already settled execution waits for review.

If a report response is lost, inspect the run/receipt or repeat the exact same
request. A replay returns the committed receipt and does not authorize another
physical execution. Do not invent a new request or rerun work to resolve an
unknown outcome.

## Explicit late terminal reports

`independent_workspace_v2` is a separate source opt-in in the same closed policy
shape. Set it before preparing and admitting an execution:

```json
{
  "mode": "independent_workspace_v2",
  "workspace_id": "worker-a"
}
```

V2 permits a terminal report after elapsed lease time only. The originating claim
must still be the active, current claim, with the same authenticated actor,
client, active session, responsibility, epoch, contract, fence and current lease
version. Explicit stop and no-external-effects assertions and every resource,
scope, dependency and recovery check above remain required. Released or replaced
claims, controlled/shared effects, old unknown reports and revoked authority
cannot use this path. The policy cannot be added to an old execution afterward.

The immutable caller receipt includes the selected V2 policy and a
`lease_observation` with `basis` (`live` or `expired_current`), `expires_at` and
`observed_at`, measured using the database clock immediately before writing the
receipt. This remains a caller assertion about workspace effects. It does not
verify process termination, upgrade artifact trust or provide approval.

V2 never renews or revives the old lease. Further execution requires a fresh
claim and normal admission. Exact-request replay retrieves the same receipt;
it never starts another run. Readable artifact verification and independent
review remain necessary before finalization. Workspace settlement still cannot
settle a push, merge, deployment or other external operation.

Claim acquisition, renewal and execution admission return a bounded
`lease_guidance`: its condition, current claim/version/deadline basis, next action
and recheck trigger. Renew before the deadline when work continues; report the
actual terminal outcome when stopped. Refresh the facts after renewal,
disconnection or ownership/contract changes. These instructions do not install
a heartbeat, mutate query state or replace the host's process supervision.

V1 behavior, wire representation and contract hashes stay unchanged. Selecting
V2 changes the contract hash, and runtimes that only know V1 reject the new mode.
No historical contract, execution or receipt is automatically upgraded.

Team schema 54 updates only the closed execution-policy and Agent completion
constraints to recognize V2. It performs no provenance backfill. Upgrade with
the matching server binary and a recoverable database snapshot; older runtimes
reject schema 54. A rollback needs the matching pre-upgrade snapshot and binary,
rather than changing the recorded schema number.

## Confirm a controlled execution

An explicitly admitted `reference_write_v1` run has a separate confirmation
path. It requires a system client with the exact attestation grant version
recorded at admission. A mode name, business role, CI result or later grant does
not establish that authority. Ordinary agents continue to report at their
original caller trust level.

A caller report may attribute its recovery barrier to that run and receipt only
while the lease, contract, epoch, fence and exact admitted directory reservations
match. Scope violations, another unresolved run, additional resources, outbox
exposure and preexisting or subsequently rewritten barriers remain operator
recovery cases. A repeated valid report may bind its new receipt; old receipts
cannot clear the current barrier.

The controlled client first inspects `execution.inspect`. If
`controlled_confirmation_available` is true, it checks the actual executor and
the latest receipt, then submits `execution.attest` with its ordinary facts and:

```json
{
  "reviewed_receipt_id": "latest-inspected-caller-receipt",
  "facts": {
    "executor_stopped": true
  }
}
```

These fields supplement the required attestation arguments; this fragment is
not a complete command. The transaction rechecks all bindings, records the
confirmation and releases only that run's resources. It clears recovery only
when the outcome is terminal and no other effects remain. An unknown outcome
or explicit `executor_stopped: false` keeps resources and recovery blocked.
Omitting either confirmation field preserves legacy
privileged settlement, without automatically clearing the work barrier.

Reads expose `terminal_reported`, `artifact_verified`, `effects_settled`,
`settlement_basis`, `settlement_scope` and `recovery_blocked` independently.
Artifact verification requires the current selected completion's bound evidence
and readable finalized bytes with matching digests. A report or attestation
alone cannot mark it verified. Altered bytes or a changed completion/contract
remove that observation; historical receipts remain available.

Migration 42 stores nullable run/receipt attribution and invalidates it on
every explicit recovery-barrier update, including `true` to `true`. Historical
barriers stay unattributed. This prevents a controlled client from clearing a
second writer's recovery cause.

## Workspace effects and repository delivery

Workspace settlement does not settle a repository push, external review, shared-target merge,
deployment or shared integration operation. Close the workspace phase before
starting a separate delivery operation, carrying its exact source revision and
artifact digest. If an external effect already occurred or its result is
unknown, do not declare `no_external_effects: true` to bypass recovery; declare
`false` or report outcome `unknown`. Leaving the declaration out is refused, not
treated as either answer.

External effects here are effects outside the admitted workspace paths: a push
or other publication, an external review request, a merge into a shared target,
a deployment, a call that changes another service, or an install outside the
workspace. Local edits and commits, test runs and a local server that has been
stopped are workspace effects, not external effects; report their paths in
`observed_paths` and declare `no_external_effects: true` once the executor has
stopped.

### Actual effects and contribution provenance

`observed_paths` describes every caller-observed workspace effect of the admitted
execution, including files imported from another revision. Every path is checked
against the original declared scope. The contribution diff against an imported
target is a different fact and must not replace that list.

For example, a frontend workspace starts at `B` and imports an agreed backend
revision `I`, producing `A`. `git diff --name-only --no-renames B A` describes the
committed transition in that workspace; `git diff --name-only --no-renames I A`
describes its contribution relative to the imported target. The first list can
contain backend files while the second contains only frontend files. Also report
uncommitted, untracked or transient effects: Git commit diffs cannot enumerate
those effects by themselves.

An optional `execution.report` argument records this distinction:

```json
{
  "baseline_transition": {
    "kind": "caller_asserted_git_baseline_v1",
    "operation": "merge_no_ff",
    "workspace_before_revision": {
      "resource": "local-repository:example",
      "format": "git_sha1",
      "value": "1111111111111111111111111111111111111111"
    },
    "imported_revision": {
      "resource": "local-repository:example",
      "format": "git_sha1",
      "value": "2222222222222222222222222222222222222222"
    },
    "workspace_after_revision": {
      "resource": "local-repository:example",
      "format": "git_sha1",
      "value": "3333333333333333333333333333333333333333"
    },
    "contribution_paths": ["public/app.js"]
  }
}
```

This fragment is not a complete command. Replace the illustrative revisions with
the actual local observations. The six fields shown above are required when
reporting a transition. `operation` is `fast_forward_only` or `merge_no_ff`.
Revisions share one resource and format (`git_sha1` or `git_sha256`), with
lowercase hexadecimal values of the corresponding length. `contribution_paths`
contains at most 128 unique canonical relative paths, each at most 4 KiB UTF-8.

Measure the contribution even when the import added no new local code. For
example, if the developer kept an earlier page change while importing an
interface, the page remains a contribution. From the repository root, use the
recorded commit IDs in the following commands. Read the NUL-separated output
as complete paths, including both sides of a rename.

```sh
git diff --no-renames --name-only -z "$B" "$A" --
git diff --no-renames --name-only -z "$I" "$A" --
```

The first comparison contributes to `observed_paths`. The second supplies
`contribution_paths`. Preserve additional workspace effects in the first list.
If either measurement fails, recover the missing Git objects or access first.
An unsuccessful measurement cannot establish an empty diff.

A fast-forward to the imported commit has an empty contribution. For a
successful workspace settlement with `merge_no_ff`, distinct imported and
result commits can also have identical content. If their contribution diff
is empty, include `contribution_trees` in the transition. Set `imported` to
the result of `git rev-parse "$I^{tree}"` and `result` to the result of
`git rev-parse "$A^{tree}"`. Supply full, nonzero, lowercase tree IDs in the
repository's object format. If supplied, the two IDs must match exactly when
the contribution list is empty. The same imported and result commit cannot
have a nonempty contribution.

On `baseline_contribution_unclear`, the report was refused before settlement
and the request ID remains unused. Recheck the local comparison, refresh
the execution and claim if needed, and correct the report without repeating
the merge. If a previous response was lost, inspect that request first.
The service checks the consistency of these caller statements. Git ancestry,
files, target approval and independent review still require separate evidence.

Upgrade receipt readers before sending the optional tree pair. Earlier
servers reject unknown fields in a transition and cannot verify receipts
that contain the pair. Use a matching pre-upgrade snapshot for rollback.
Existing reports that omit the pair keep their original representation.

The full object is stored in the immutable original caller receipt, covered by
its digest and visible through existing authorized receipt reads. Report
acknowledgements and direct or reconciled artifact verification return only:

```json
{
  "baseline_transition_provenance": {
    "origin": "caller_asserted",
    "purpose": "provenance_only"
  }
}
```

The descriptor is server produced, not an input field. Reconciliation validates
the statement in the referenced original caller receipt rather than copying it
into a new reconciliation receipt. Artifact verification, review and repository
integration keep their separate meanings and do not upgrade this origin. If no
transition was reported, both the full field and descriptor are absent; existing
V1/V2 receipt shapes and canonical digests remain unchanged.

### Continuing after another contributor delivers

Compare the published branch with the current target and confirm the accepted
upstream revision using the delivery receipt. If the target already contains
the branch, inspect the existing integration and receipt before trying to
deliver again. A commit in Git alone cannot prove approval.

When the project permits a fresh workspace, preserve the original branch and
settle its execution first. Use an authorized, clean workspace already at the
verified target. Check the original contribution against the unique common
ancestor. After fresh admission, apply only that contribution within the
declared scope. Confirm the target is an ancestor of the new candidate and
check the complete difference from the target, including deletions and both
sides of renames. Retest, settle, then publish for fresh independent review.

Stop on a conflict, an unexpected path, an uncertain result or a changed
target. A requirement for separate review or retaining both original commits
still applies. When the existing workspace must import out-of-scope files, use
the bounded process below. AWR never changes a checkout during submission.

### A bounded local baseline update

When an import would exceed a coding task's scope, settle the coding execution
before attempting it. Have an authorized planner create and review a separate
baseline task, or review an exact scope amendment before a fresh execution. Bind
the intended `B`, agreed `I`, operation, affected paths and stop conditions in the
source contract. Do not widen scope around a running or unknown execution.

1. Prefer a clean fast-forward to an already available local `I` before coding.
   Review the exact incoming path set, use it as the baseline task's declared
   scope, and report all actual effects. The recorded operation is
   `fast_forward_only`; normally `A = I` and the contribution list is empty.
2. For a divergent workspace, first preserve and settle the coding result at
   `B`. Review the exact incoming paths from the merge base to `I`, then admit a
   separate baseline execution with those paths. Perform the local merge and
   report the complete transition from `B` to `A`, with `merge_no_ff` attribution.
   Existing contributions relative to `I` are provenance only.
3. If conflicts or other effects cannot be bounded before the operation, stop.
   Preserve the work and obtain a fresh reviewed plan, or replay the preserved
   scoped contribution in a clean workspace at `I`. Effects already outside
   scope or otherwise unknown retain recovery and all affected reservations.

The baseline task authorizes only its reviewed paths under the existing
caller-asserted settlement agreement. Its revision intent is contract hashed;
the service does not independently prove that the caller used those revisions.
No metadata field supplies approval for an arbitrary target or exempts a path.
Keep the workspace exclusive through the host while synchronizing; AWR path
reservations do not provide an OS lock. Do not replace a large incoming set with
repository-root scope to evade the 128-path limit.

A source-reviewed workspace-local merge is part of that bounded workspace
execution. A push, publication, shared-target merge or deployment is a separate
external operation and must follow workspace settlement. This ordering lets a
new local `A` settle before publication; it does not require a remote adapter to
read an unpublished commit. Acquiring a missing `I` needs separately authorized
host/network work; a baseline report does not grant fetch or publication rights.

Existing dependency assurance modes do not accept the new workspace basis.
In particular, `agent_reviewed_caller_asserted_reconciled` still requires actual
operator reconciliation. A new producer capability does not silently broaden a
consumer's acceptance policy. Repository providers and downstream adoption have
separate contracts.

## Compatibility and execution boundaries

- V1 and V2 retain their original wire representation and canonical hashes.
  They reject `execution_settlement`, including empty and null values.
- V3 requires an explicit valid policy. Unknown modes or fields, duplicate
  policy keys, missing workspace identity and implied trust flags are rejected.
- Source publication rejects duplicate YAML mapping keys before conversion.
  A malformed explicit V3 completion policy cannot fall back to a mapping
  default. Previously valid V1/V2 source mappings retain their behavior.
- A V1 or V2 workstream bundle cannot silently carry a V3 contract.
- No existing contract or execution is automatically migrated to this policy.
  A source status such as `completed` remains a source note, not verification.
- V1/V2 caller reports retain the conservative reconciliation mechanism.
  Controlled admission cannot select ordinary settlement through report fields.
- PostgreSQL migration 41 is additive and transactional. Historical policy,
  mode and admission generation remain null, and the new observation flags
  default to false. Migration does not guess old provenance or upgrade trust.

Ordinary settlement never replaces process supervision or physical isolation.
Old contracts, V1 expired attempts, scope violations and unknown effects retain
their recovery protection. V2 relaxes only elapsed time for the explicitly
admitted, otherwise unchanged terminal workspace report described above.

A controlled adapter follows its separately delegated authority and may attest
only to runs it controls. CI can verify an artifact; it cannot prove a process
stopped. See [delegated execution authority](../integrations/delegation-execution-auth.md).
