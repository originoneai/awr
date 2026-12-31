# Team governance

A source may declare **governance** for a Team: which work needs a recorded, approved admission
decision before it is claimed or run, and what each governed work is defined to be. The Team reuses
the rules of [plan admission](admission.md) (`evaluate_admission`, with the same binding of contract,
definition, examples and policy), supplies the facts from its own store, and attributes every
decision to the **verified** caller. A source describes governance; it cannot approve anything.

## What a snapshot declares

A publish package may carry `governance.json` (`awr_source::PublishPrepOptions::governance` writes
it and `governance_digest` binds it). It holds the effective admission policy of the source and, for
each governed work, its tags, its declared definition and the summary of its definition report
(whether a definition is declared, whether its intent is adopted, the codes of its gaps). The summary
is computed where the whole source is at hand and is the publisher's statement, like the rest of the
package; the Team does not recompute it. The file is canonical (works in the order of their keys,
once each, only works of the snapshot) and installs with the snapshot into `snapshot_governance`
and `work_governance`.

* A work the declaration does not list owes a definition, so work added to a governed snapshot can
  never escape governance by being absent from it.
* Once a snapshot has declared governance, a package without `governance.json` is refused: publishing
  cannot drop admission for every work at once.
* Contract codecs and contract hashes do not change. A definition or policy change makes an earlier
  decision stale through its own binding, not through the contract hash.

## Reading and deciding

`work.admission` (a read) says whether the work is governed, its state (`missing`, `pending`,
`denied`, `approved`, `stale`), the diagnostics with the reason of each, the `binding_fingerprint`
of the scope a decision will be checked against and the `admission_version`, the number of decisions
recorded so far.

`admission.decide` records one decision in the append-only `work_admissions` table. It needs the
planning approval permission (`planning.approve`), so a developer cannot admit work, and it takes
`admission_decision`, the `binding_fingerprint` and the `expected_admission_version` that were read.
A decision on a scope that moved since it was read is refused as a changed precondition and records
nothing. So is a decision made after another one was recorded: two deciders who read the same
history get one decision, the other reads again and decides on what the first one decided.

| `admission_decision` | needs | meaning |
| --- | --- | --- |
| `proposed` | `admission_judgment` | a request for a decision; it admits nothing |
| `approved` | `admission_judgment`, or `admission_proposal_id` | admits the work for the scope it binds |
| `denied` | `admission_reason` | refuses admission; a later decision replaces it |

The decider is the verified actor of the request, never a label in the body, and the person it is
linked to is recorded with it. When the policy requires independent review for the work's tags, an
approval answers a proposal made for the same scope by **another person**; the program shows only
that the persons differ, never that the reasoning is independent. The same `request_id` returns the
original receipt.

## What is held

With an enforced policy (`governed_enforce`), `claim.acquire`, `task.assign`,
`task.accept_assignment`, `task.claim_available`, `handoff.accept`, `execution.prepare` and
`execution.start` answer
`AdmissionRequired` with the reason (`admission_missing`, `admission_pending`, `admission_denied`,
`admission_stale`, `admission_obligations_unmet`) until the decision is current. Claim and dispatch
share one check, so the same decision serves both. Reading, checkpoints, ending a session, releasing a
claim, reporting or cancelling an execution and every other recovery path are never held. Under
`legacy_observe` the state is shown and nothing is held.

Source ingest, import and restore never write a decision: an imported snapshot that declares
governance starts with none, and logical backups carry no admission rows (see the backup limits).

Callers can race, and the decision still decides: the project writer lock serializes commands, two
deciders who read the same history get one decision, rival claims of one decision give one claim, and
a denial that follows a claim holds `execution.prepare` and `execution.start` without taking anything
from the session, which can still checkpoint and release the claim. A transfer needs the decision to be
current when `handoff.accept` runs, not only when the claim was taken. Admission belongs to the work
and its stream: reading or deciding work of another stream needs that stream's own grant and is
refused otherwise, a decision of one work never stands for another work that requires it or is
required by it, and an admitted work still waits for the work it requires.

## Reviews cover the scope they opened under

A review round for governed work records the fingerprint of the governed scope (contract, declared
definition, examples and policy) when it opens (`governance_binding`, also in the `review.open`
receipt). If the definition, the examples or the policy of **that work** change in a later snapshot,
the round no longer covers it: `review.accept`, `review.return` and `review.decide` on the old round
and `work.complete` on an approval given before the change answer `ReviewRequired`, and a new
`review.open` starts a round under the new scope. Other work is untouched, because a round binds only
its own work's scope, and nothing is deleted: sessions, checkpoints, evidence and earlier rounds
stay readable, so a session can still recover and continue.

## Findings of a review

`review.accept`, `review.return` and `review.decide` take optional `findings` and `resolutions`. A
finding names itself (`finding_key`), says what it found (`summary`) and what it is measured against:
an acceptance `criterion` or a hard `rule` of the contract (word for word), a reproducible
`counterexample` (given, when, then) or a stated `risk` (`security` or `data_loss`, with its
reasoning). **It never states a severity**: the severity is derived from the record, with the rule of
[findings](findings.md). A stated risk blocks; a finding that breaks a required criterion (the tier
adopted in the work's definition, `required` unless the definition says `later`) or a hard rule and
shows it with a counterexample blocks; everything else is a deferred record that blocks nothing.
Findings and resolutions are appended to `review_findings` under the verified reviewer, and
`review.inspect` shows them.

To cite an entry, read the current `work.prepare` response. For an acceptance condition, use the
value at the same index in `data.finding_references.acceptance` as the selected entry in
`data.published_contract.acceptance`. Send the value as `criterion_ref`. For a hard rule, take
`rule_ref` from the matching position in `data.finding_references.hard_rules`. Use both arrays
from the same response. When references are omitted, a valid exact entry can still be sent in
`criterion` or `rule`. A null slot has no usable short reference. Text must fit 2048 UTF-8 bytes.
Supply only one form per entry. Keep the explanation in `summary` and the reproduction
in `counterexample`.

The service resolves each reference to the current entry before judging the finding and recording
the original wording. A stale, unknown or mismatched reference cannot authorize a decision.
Refresh the work and round before correcting a rejected request. If the outcome is uncertain,
check `command.inspect` before making another decision.

A decision in `review.inspect` may include `reviewer_display_name` when the reader has directory
access and the reviewer still resolves to the recorded active person. The name is optional.
Review authority and history remain bound to the recorded identities.

For governed work:

* each return needs a blocking finding in that decision. An unresolved finding from a previous
  round alone cannot justify another return. A return without a current blocker answers
  `FindingsBlock` and records nothing.
* an approval resolves every blocking finding that was open, one `resolutions` entry each, and is
  refused while any remains; `work.complete` is refused while a blocking finding is open;
* `review.open` of a later round says what the re-review covers (`re_review`): the unresolved
  blocking findings and whether the bundle changed since the last decided round under the same
  contract and governance binding. After that decision, a finding must cite an `unresolved`
  blocker or a `delta` to block again. A delta on an unchanged evidence bundle is deferred.
  The reviewer still has to establish the relevance of a changed bundle. A stated security or
  data-loss risk always blocks. Resolve open blockers even when the scope has changed.
* the authenticated command path checks the scope again at decision, rework and approval use.
  Only the latest returned round for the current scope can be acknowledged by `work.rework`.
  The legacy library entry cannot make a governed review or completion decision.

Other work keeps its review semantics and may record findings too.

## Limiting repeated work

Each rejected review round consumes one cycle for the same scope. Two findings on one return
consume one cycle. Retrying a request, acknowledging a return and reopening an undecided
review consume none. The default limit is two returns for work without a governance definition
and for work outside the policy's selected tags. An observation-only policy does not enforce
the limit on the work it covers.
Enforced definitions use `budget.rework_cycles` when present and otherwise use the same
default. The return that reaches the limit is recorded and opens a decision. A limit of zero
still permits the initial review and requires a decision on the first return.

Read `work.admission` for `rework.returns`, `rework.allowed` and
`rework.reassessment_required`, even when `governed` is false. Review the open findings with
`review.inspect`. The latest admission approval can remain in history while further work
is on hold. New assignments and executions wait. Recovery, reporting an existing execution
and saving progress remain available.

For older returns that reached the limit before a decision record was created, the read can
include `rework_escalation_basis: "recorded_rejections"`. The same authenticated command
below records and resolves the missing decision in one transaction. Reading the task alone
never writes or reopens a decision.

An authorized human supervisor can resolve an open decision through the authenticated Team
command channel. In the CLI, use the bound project with `awr team query --body` and
`awr team command --body`. Read the current work and contract again before deciding. When
`can_resolve_rework` is true, use `work.rework.resolve` with the open
`rework_escalation.escalation_id`, one `decision` and a short `note` explaining why.

| Decision | Result |
|---|---|
| `increase_budget` | Allows one more revision on this scope. The owner must still address the findings and submit fresh evidence for review. |
| `reduce_scope` | Records the need to narrow the work. Scope changes still require reviewed planning. |
| `pause_or_cancel` | Records the decision to stop further work on this scope. It grants no extra revision. |

The decision neither approves a submission nor closes the task. Inspect the original request
if its result is uncertain. Re-read admission after a decision or a change of scope. A previous
scope retains its own history. An Agent can explain the hold to the supervisor, but cannot
exercise the supervisor's personal authority.

The Team uses the publisher's definition summary. Other containment, reassessment and gap rules
remain Core features.
