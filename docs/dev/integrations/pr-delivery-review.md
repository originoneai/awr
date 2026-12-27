# PR delivery ∩ authorized review & completion (AWR-TMCP-031)

## Provider-neutral delivery protocol

`awr_team::delivery` defines `awr-delivery` version 1 records without network
access, a database driver or repository effects. GitHub URLs and PR numbers
are optional provider locators. `RevisionRef` explicitly distinguishes Git
SHA-1, Git SHA-256 and opaque artifact revisions; artifact-only delivery and
delivery without a change request are valid.

| Record | Meaning and binding |
| --- | --- |
| `DeliveryCandidate` | Inspectable artifact manifest and exact candidate binding. |
| `ChangeRequest` | Optional provider resource associated with that candidate. |
| `VerificationRun` | Candidate-bound outcome, result artifact and original source. |
| `ReviewDecision` | Reference to an existing AWR review round, decision and evidence bundle. |
| `IntegrationRequest` | Stable intent ID, operation, expected target and review/check references. |
| `IntegrationObservation` | Separate observed outcome, resulting target revision and candidate manifest. |
| `AdapterCapabilities` | Mechanical support; never an authenticated permission grant. |

Every candidate binding contains tenant/project/scope/workstream/work identity, candidate ID and
decimal-string version, source contract hash, complete manifest digest, optional
source revision, required check set and target precondition. Targets require an
explicit absence or exact revision expectation. Changes to any bound fact require
reevaluation of checks and review; `validate_against` verifies equality, not trust.
Manifest digests use the existing canonical hash codec with a delivery-specific
domain. Artifact locators are inspectable references; validation does not open or
rehash their contents. The authenticated storage/adapter layer must do that.

`parse_delivery_record` enforces the protocol/version, strict fields and a 64 KiB
record limit. Manifests contain 1–128 unique artifact identities; check sets have
at most 64 unique names. Counters use canonical decimal strings. Known observation
and recording times are distinct; an absent observation time remains null.
Malformed-input errors do not echo source values.

Observations retain caller-declared, operator-recorded or adapter-observed origins.
An authenticated ingress must derive/confirm those origins and assign recording
time; a parsed enum or a capability declaration cannot upgrade trust. A passed
verification describes an inspectable result, not proof that a trusted runner ran
it. A review reference must resolve to the existing AWR round, evidence and
authorized decision. An external repository approval never substitutes for that
decision. Human approval, dependency assurance and fencing policies are unchanged.

Integration intent, observed repository success and authoritative source writeback
are separate. An applied observation identifies both the actual target revision
and exact manifest; an unknown outcome remains unknown. Before retrying a mutation
with an uncertain result, reconcile its stable request and target. Webhooks may
wake a current-resource inspection; polling/reconciliation must recover missed
notifications. Neither receiving an event nor validating a record finalizes work.

This module provides pure record validation. Durable ingestion, actual provider
adapters, version-bound finalization and source-writeback confirmation are separate
integration layers; this protocol alone does not claim an operational delivery
pipeline. Existing PR operations below retain their compatibility and permission
boundaries.

## Purpose

Reuse the WS-018 evidence / review / rework / complete domain flow on the same
Team MCP management plane, with **independent** `review.decide` and
`delivery.finalize` permissions. Bind deliveries to exact repository, task
contract, PR, head SHA, test evidence, and merge SHA when applicable. Keep
GitHub PR facts visually and mechanically separate from AWR acceptance.

## Permissions

| Business action | Command ops | Who |
| --- | --- | --- |
| `delivery.submit_and_request_review` | `evidence.submit`, `delivery.evidence.submit`, `review.open`, `delivery.submit_and_request_review`, `delivery.register_pr`, `delivery.observe_pr`, `work.rework` | developer / maintainer / project_admin (template). `work.rework` is author acknowledgment of a return, not independent review. |
| `review.decide` | `review.accept`, `review.return`, `review.decide` | Human reviewers need an explicit `independent_review` grant on an eligible template (developer / maintainer / project_admin). Agent reviewers use only `review.decide` under an [explicit Agent review policy](#explicit-agent-review). |
| `delivery.finalize` | `work.complete`, `delivery.finalize` | maintainer / project_admin |

Legacy membership label `reviewer` maps to the reader template and **cannot**
receive `independent_review`. Grant the developer (or higher) template plus the
flag via project-admin access apply (`independent_review: true`).

A `Review` delegation alone does not grant an Agent finalization authority.
An Agent additionally needs explicit live `finalize_delivery` delegation and a
supported current completion contract. Otherwise an authorized human/system
maintainer or project administrator finalizes through the same completion gates.

A work with a selected delivery candidate is finalized only after that candidate's
repository integration is confirmed for the current selection. Otherwise
`work.complete` and `delivery.finalize` return HTTP 409 `IntegrationNotConfirmed`
with a `reason` that names the missing step, and record nothing. See
[delivery integration](delivery-integration.md#finalize-only-after-the-integration-is-confirmed).

## Review command discovery and returned work

`awr_team_command` publishes a closed argument schema for each review action.
Every action below includes `session_id` and the current
`expected_session_version` as a positive JSON decimal string.

| Operation | Additional required arguments | Optional arguments |
| --- | --- | --- |
| `review.open`, `delivery.submit_and_request_review` | `evidence_id` | — |
| `review.accept`, `review.return` | `round_id`, `reason` | — |
| `review.decide` | `round_id`, `decision` (`approve` or `reject`), `reason` | — |
| `work.rework` | `round_id`, `note` | — |
| `work.complete`, `delivery.finalize` | `evidence_id`, `context_complete` | `requested_policy` (string or null) |

Unknown fields fail. Identity fields permit at most 128 UTF-8 bytes without
control characters; `note` and `reason` must be nonblank and at most 4096 UTF-8
bytes. Discovery describes request shape; authorization, artifact verification
and exact-version review remain server-side gates.

`work.rework` acknowledges a review already returned by an authorized reviewer
(`state: rejected`). An open, approved or invalidated round returns HTTP 409
`ReworkRequiresReturnedReview`; an unavailable round returns HTTP 404
`ReviewUnavailable`. MCP exposes the same structured errors. These are definite
rejections without business-state changes and carry bounded condition, basis,
next-action and recheck guidance. They do not reveal submitted values or internal
parser details. Malformed fields retain separate `InvalidInput` diagnostics.

Inspect `review.inspect` using `review_round_id` from the original `review.open`
receipt's `round_id`. Await the current authorized independent decision. When
results change before a return, submit newly verified evidence and open a new
round. After a return, acknowledge it with `note` and continue through ordinary
execution and fresh evidence/review. Recheck after the review decision, evidence
or contract changes. Acknowledgment preserves history and grants no execution,
approval or finalization authority.

## Submitting inspectable evidence

### Neutral delivery before business review

A configured neutral delivery connector or an explicitly selected candidate opts
the task into version-bound submission. Both `review.open` and
`delivery.submit_and_request_review` then require a current candidate and readable
evidence for **every manifest entry**. A report naming local files or an unbound
commit does not satisfy this requirement. Disabling a connector does not remove
the requirement. Tasks without a neutral connector/candidate retain their existing
artifact/evidence review behavior.

After a settled execution, inspect `delivery.neutral.inspect`. Its `submission`
distinguishes a missing candidate, evidence without the candidate binding, missing
manifest content, changed selection and readable current content. Its
`candidate_context` supplies the actual scope, contract, required checks and the
manifest hash codec; registered connector descriptions supply resource identities.
Observe the published source revision and target precondition through the project's
authorized delivery channel. Candidate selection still requires the current own
session, claim and versions; settlement grants no new repository authority.

Publish code and tests in the intended shared version, then
select the exact candidate using `delivery.candidate.select`. For each manifest
entry, submit its bytes with `delivery.evidence.submit` and
`args.delivery_payload.delivery_candidate_digest` equal to that selection's binding digest.
Submit the primary execution report with the same candidate binding. It may stay
in AWR without becoming a repository file. Its exact stored artifact ID, bytes and
digest are checked independently; all manifest files still require their own
bound evidence. Keep execution input/output bindings on that primary evidence as
required by the chosen policy. Review, completion and integration use the same
artifact checks. Existing reports included in the manifest remain supported.
This uses the existing neutral protocol and supports Git SHA-1/SHA-256 or artifact
revisions; GitHub and webhooks are optional.

`review.inspect` adds `review.submission` with the **original** candidate digest,
source revision and `artifacts[].query` selectors. Run those exact `artifact.content`
queries to inspect all submitted bytes. Code bodies and peer-workspace paths are
not returned in the metadata. Each content read checks current authorization.
An AWR-only primary report has `primary_evidence: true` and
`manifest_artifact_id: null`; read it alongside every manifest entry. It is not
added to the repository integration's file manifest. This artifact list covers
the manifest entries and primary report; readability proves neither complete
source nor verification, approval or integration. Other content requires an
authorized-channel check that this round's `submission.source_revision` is
immutable and candidate-bound; a non-null or validly formatted value, including
`artifact`, proves neither. If absent, do not guess: obtain a verifiable binding
and check both properties. Do not treat a moving ref, raw locator or peer path as
the candidate identity. Where no source locator is disclosed, the reviewer reads what
the delivery service observed in `delivery.neutral.inspect` (the candidate, its
adapter-observed facts and required checks). Those are the service's own observations
and stay separate from the reviewer's verification. The reviewer then records the
decision with `review.decide` and says in its reason what was verified and what
remains open. Approval integrates and delivers nothing; `delivery.integration.prepare`
separately requires adapter-observed repository facts. `review.inspect` of an open
round says this in its guidance note, and for a candidate without a source revision
the note says that `delivery.integration.prepare` refuses it.
An optional candidate `binding.source_fetch_ref` may name the ordinary advertised
`refs/heads/...` or `refs/tags/...` ref used to fetch a Git candidate. The full
ref is part of the candidate digest, but the remote ref itself remains mutable;
it locates the object and never replaces the exact `source_revision` identity.
It is distinct from the integration `target.reference`. Short names, `HEAD`,
provider-private namespaces, refspecs, wildcards, path/URL strings and malformed
Git refs are refused. This contract deliberately accepts only ASCII letters,
digits and `.`, `_`, `/`, `-`, `+`, `@`, followed by the remaining Git component
rules; other Git-legal names are outside the current portable boundary. Clients
must pass the remote and ref as separate arguments to a trusted Git process.
Shell command construction, interpolation and `eval` are forbidden; the enforced
character subset is a boundary defense, not a reason to rely on caller discipline.
Content reads default to 64 KiB of raw bytes. An exact selector adds
`max_context_bytes` only when the stored artifact needs a larger budget, up to
1 MiB; other queries retain their 256 KiB maximum. JSON escaping, base64 and
response metadata add transport overhead. Oversized persisted entries cannot
pass the neutral inspectability gate. This does not widen uploads: authenticated
workstream commands retain their 64 KiB total envelope bound. Larger pre-existing
or imported artifacts can be read within the explicit artifact budget.
Explicit artifact budgets above 64 KiB reserve bounded encoding overhead in the
full response (at most 7 MiB); defaults and other operations retain their existing
1 MiB response envelope.
Old rounds retain their original references after reselection; they cannot approve
the replacement. `max_context_bytes` bounds review metadata (65,536 bytes by
default; at most 262,144); increase it on `ResponseTooLarge` rather than treating
an incomplete read as complete.

When the current candidate uses a Git SHA-1 or SHA-256 revision and exactly one
current connector for the same work, workstream and opaque resource has a
current `awr-git-source-v1` locator, `review.inspect` also returns
`review.submission.source_navigation`. It contains the credential-free HTTPS or
canonical `ssh://git@...` remote, connector version and the candidate's
`exact_revision`. It deliberately contains no server checkout path, credential,
private key, inferred tree URL or invented branch. When the bound candidate has
`source_fetch_ref`, source navigation returns that exact field and
`source_fetch_ref_verified: false`. Fetch only the declared full ref, then verify
that the fetched commit equals `exact_revision`. A ref can move or disappear;
its presence is not proof of the advertised object, immutability or successful
fetch. Invoke Git without a shell and pass `source_fetch_ref` as one argv value;
never concatenate the field into a command string. When the field is absent,
some Git servers may refuse direct fetch of the unadvertised SHA; callers must
not substitute the integration `target.reference`
or enumerate hidden/provider-specific refs as if they were candidate facts.
`awr_checkout_verified` is always false: navigation is not proof that AWR fetched
or verified a checkout, complete tree, manifest, tests or approval.

The same `review.inspect` permission gate protects the locator. It is not added
to ordinary neutral-delivery description reads. Missing configuration, a stale
candidate, stale connector/locator version, a disabled or old-epoch connector,
resource mismatch, multiple current matches and non-Git revisions return
`source_navigation.available: false` with a reason and no URL. Callers must fix
the managed configuration or submission instead of guessing a remote or falling
back to a server or peer path.

Opening or approving an incomplete/stale submission returns HTTP 409/MCP
`ReviewSubmissionIncomplete`. The response names the precise `reason` for the
submitted evidence (for example `candidate_not_bound_in_evidence` when the
selected evidence does not bind the current candidate) with one corrective
action, falling back to one neutral inspection action when no specific
diagnosis applies. Approval
rechecks currentness and stored content integrity. Rejection remains available
for business rework. These checks establish **inspectability**, not passing tests,
independent approval, verified repository publication or task completion. Adapter
verification, integration, finalization and authoritative source confirmation keep
their separate existing gates.

### Bind the evidence to the execution

`evidence.submit` requires `session_id`, `expected_session_version`, `payload`
and the boolean `dirty_tree`. Generic evidence accepts any JSON payload. For
Agent-reviewed caller completion, provide `execution_id`, the `input_digest`
from `execution.prepare`, and a payload object with a passing result in `passed` and
`output_digest` matching the successful `execution.report`. These bindings are
checked again at completion against the reconciled execution and review.
Simulated-member evidence always requires `args.execution_id`, including for
auxiliary files.
For workspace-settled Agent executions, review opening and approval also require
the same top-level `args.input_digest`. An `input_digest` inside `payload` or
`delivery_payload` does not establish that binding. Missing or changed input
bindings return `EvidenceInvalid` with a field-specific repair before approval;
auxiliary evidence remains storable. To fix the primary evidence binding, submit
corrected evidence and open a new review.

For selected delivery candidates, use `delivery.evidence.submit` with
`args.delivery_payload` instead of `args.payload`. Supply a JSON object with the
selection receipt's lowercase 64-hex `delivery_candidate_digest`; `passed` must be
a boolean and `output_digest` a lowercase 64-hex string when present. Other
object properties are preserved. Malformed typed payloads are rejected before
storage with a field-specific correction; session, execution and review checks
still apply. Existing generic `evidence.submit` records, including object-based
delivery bindings, remain compatible.

For a text report, send `artifact_text` directly. The service stores the exact
UTF-8 bytes after JSON decoding, including whitespace, line endings and Unicode
normalization; it does not reformat JSON reports. Binary callers may continue
using mechanically generated `artifact_hex`. Supply at most one non-null
encoding. Both produce identical evidence digests for identical bytes and
payloads, with the existing 1 MiB artifact byte limit. The whole MCP request
still has a 64 KiB limit, so keep inline reports compact.

The receipt returns `artifact_id` and `artifact_digest` (both null without an
artifact). `evidence.inspect` also returns this locator. Before opening review,
read `artifact.content` with the same `work_id`, returned `artifact_id` and
`expected_sha256: artifact_digest` to check the submitted content. This read
retains existing work access and response-size limits. For workspace-settled
executions, the SHA-256 of the exact primary artifact bytes and the payload's
`output_digest` must both match the reported execution output digest. Other
policies can track these digests separately. Encoding changes never upgrade
caller evidence trust or grant approval.

### Report each required check by name

Read `data.published_contract.verification_requirements` in `work.prepare`.
For a selected candidate, include its required checks too. The combined list
appears in `completion.inspect` under `data.five_facts.verified.required_checks`.
Use the actual verification record for this output to report results.
`execution.report` records the terminal outcome of the execution.

Put these fields directly inside `args.payload` for `evidence.submit` or
`args.delivery_payload` for `delivery.evidence.submit`.

| Field | What to report |
| --- | --- |
| `passed` | The boolean must match the bound execution outcome. Use false for a failed execution. |
| `check` | One exact check name, such as `"import.row_count"`. |
| `verified_checks` | For multiple successes, a string array such as `["import.row_count", "import.encoding"]`. Include only checks that actually passed on this output. |
| `failed_checks` | Exact names of failed checks, such as `["import.encoding"]`. |

If a check fails after a successful execution, submit separate evidence with
`failed_checks` and omit `passed`. A false value would contradict the recorded
execution. Keep the original execution and candidate bindings.

An aggregate `passed` result can suffice when no checks are required by name.
Neither a nested `checks` list nor a run's summary label supplies a check name.
Even if that label matches a requirement, the check remains missing until a
matching result is recorded.

When the contract names checks and `passed` is true, the submission receipt
includes `data.verification_reporting.scope`. It compares `check` and
`verified_checks` against the contract only. The value is `summary_only` for
no names, `named` for at least one match or `unmatched` for names with no match.

For actual coverage including candidate requirements, read `completion.inspect`
after submission. Check
`data.five_facts.verified.status`, `missing_required_checks` and `failed_checks`.
Follow `data.verification_guidance` when present. A task can have a completion
receipt while a check is missing. Verification, approval and
`data.five_facts.goal_closable` are separate facts.

If the original response is uncertain, inspect its `request_id` with
`command.inspect` first. If only a name was omitted and the original record
proves the result, an authorized member can append evidence with a fresh
`request_id` and current session version, even after completion. Keep the same
contract, execution ID, input and output digests, artifact bytes and any selected
candidate binding. Preserve the original execution report, primary evidence and
review. Recheck the missing names after submission. If a check was skipped or
the record is unavailable, obtain a real result under current authorization.
Changed output requires fresh evidence and review.

## PR version evidence (v1)

`delivery.register_pr` records:

- `repository`, `pr_number`, `pr_url`, `head_sha` (40-char lowercase hex)
- optional `merge_sha`, `test_evidence_id`
- attribution: `author_actor_id`, `owner_person_id`, `executor_actor_id`
- `fact_source`: `authorized_human_github_verification` or `operator_recorded_observation`
- `observed_at`: RFC3339 timestamp of the observation

This is **not** webhook auto-sync. A URL alone is insufficient; green CI, admin
role, or `gh_merged=true` never complete the work.

`delivery.observe_pr` updates GitHub approved/merged observations while rechecking
`expected_head_sha`. A head or live-contract mismatch **invalidates** the delivery
and open/approved AWR review rounds bound to the old contract.

When a rework changes the PR head, use `delivery.register_pr` to bind the new
head and evidence before requesting a fresh review. `delivery.observe_pr` only
updates observations for its already-bound head.

## Status surfaces

`delivery.inspect` returns separate blocks:

- `github.submitted` / `github.approved` / `github.merged`
- `awr_acceptance.complete` / runtime state / selected completion id
- `cannot_skip_acceptance_via`: `pr_url_alone`, `green_ci`, `admin_role`, `already_merged`
- `webhook_auto_sync: false`

Both `delivery.inspect` and the legacy `ReviewStore::delivery_status` retain
every existing PR field and add `neutral_observation`. This compact
`awr-legacy-delivery-observation-v1` view preserves the recorded source, original
timestamp string/offset and external submitted/approved/merged assertions. It
lists the missing candidate identity/version, full scope binding, manifest,
target precondition, required checks, version-bound verification, AWR decision
and integration content proof. `acceptance_ready` is always false; existing AWR
runtime acceptance remains a separate block. No active PR yields null on both
surfaces, including after head invalidation.
The legacy store remains available only in legacy project mode; enabling
workstreams still requires the authenticated scoped query. Compatibility does
not bypass that admission rule.

Historical PR revisions support SHA-1 only. Invalid or unsupported data stays
readable in the old fields; the additive view leaves its reported revision
missing and emits a value-safe issue. A source name containing `human` or
`trusted`, a test evidence ID, or an approved/merged flag supplies no missing
proof. The view is deliberately not a `DeliveryRecord` and cannot be ingested
as a review decision or applied integration.

`LegacyPrSnapshot::change_request` can associate an existing provider locator
only when supplied with a complete current candidate/manifest and explicit
provenance. It reuses the neutral binding and envelope validators and rejects
different source revisions, contracts, targets, scopes, versions or check sets.
It never creates verification, approval or content-integration evidence.

The public `delivery-facts-v1.json` corpus covers the pure reference wire and
historical hosted PR shape. SHA-256 and no-PR/artifact-only candidates are valid
neutral cases; the old hosted shape explicitly reports unsupported/absent cases
instead of inventing a SHA-1 or PR. These are conformance boundaries, not live
repository adapters. Durable ingestion/source writeback, optional GitHub
query/poll/webhook support, local Git/artifact effects and version-bound
finalization are subsequent integration work. Webhook delivery is not required
for correctness. Pure conformance and SQL regressions do not count as complete
native-client business acceptance.

## Independence & attribution

Independence follows WS-015/018 person relations: two agents of the same person
are not team-independent. Existing human-review contracts reject Agent approvals.

Completion receipts attribute **author**, **owner**, **executor**, **reviewer**,
and **final submitter** separately (`approved_by_json` plus dedicated columns).
Failed / rejected / invalidated history is retained; only mismatched open rounds
are invalidated on head/contract change.

## Explicit Agent review

### Explicit simulated-member contract (V4)

The kernel and source publisher support the closed
`awr-team-contract-v4` policy below. Distinct authenticated simulated members
may share a physical operator; neither a model name nor a controller count
establishes their identities or grants review authority.

```yaml
completion_policy: caller_managed_execution_and_simulated_member_review
paths: [src/api.rs]
verification_requirements: [verify the delivered API artifact]
execution_settlement:
  mode: independent_workspace_v1
  workspace_id: developer-workspace
```

V4 requires that exact policy, explicit supported settlement, scoped paths and
nonempty verification requirements. V1/V2/V3 reject the new policy and retain
their existing serialized bytes, hashes and human/ordinary Agent review meaning.
Publishing the declaration selects `awr-team-workstreams-v4` and source parser
`awr-team-workstreams/4`; mixed bundles preserve every nested older contract hash.
The preview exposes `completion_policy_diffs` with the prior and proposed policy.
Missing or malformed settlement refuses preparation without changing the source.

Check `capabilities.simulated_member_review` before using this policy. Each Agent
needs a unique active member binding with an active actor and membership. The
reviewing simulated member needs the `agent_review` membership grant and a live
`Review` delegation. Its member, actor and client must each differ from those of
the executor, evidence submitter and review opener.

Use `review.decide` for the decision and `review.inspect` to see the original
identities and review basis. Approval records
`independence_kind: simulated_member_independent`. Both `human_approval` and
`team_independent_acceptance` remain false.

An authorized finalizer can then use `work.complete` or `delivery.finalize`.
An Agent also needs a live `finalize_delivery` delegation. Completion rechecks
the successful execution, workspace settlement, artifact bytes and exact
approved evidence. A selected candidate also requires confirmed integration.
Downstream work still needs explicit dependency acceptance under its own policy.

After finalization, read `completion.inspect`. A current selected receipt under
the default simulated-member policy can report
`five_facts.simulated_review_completion: true`. The result must still match the
current contract, independent decision and verified evidence. Required checks
and any required integration must have succeeded. Open decisions, failed checks,
invalidated reviews or a rollback prevent this indication. A contract that
specifies its own completion stages keeps those requirements.

This indication describes the task only. The formal approval fact remains
`simulated_only`, the missing formal stage remains `approved` and
`goal_closable` stays false. Do not interpret a missing indication as proof of
failure or ask for another approval solely because a simulation ended. Inspect
the current receipt, requirements and outstanding work before taking action.

### Ordinary Agent review

For a contract with `completion_policy: caller_managed_execution_and_agent_review`,
use `review.decide` with an authenticated Agent identity. An administrator must
explicitly grant `agent_review: true`; an active WS-016 `Review` delegation must
also cover that Agent, client, session and work. Role names alone grant nothing.
Model names remain descriptive metadata and do not establish identity or authority.

The reviewer must differ from the round author in both actor and client, and
cannot be the evidence creator or execution actor. Two Agents may have the same
responsible person. Decisions persist `approval_basis: agent_review`, actual
actor/client attribution, `human_approval: false`, and
`team_independent_acceptance: false`. `review.inspect` exposes the same facts.

`review.accept` and `review.return` remain human-review aliases. The legacy
ReviewStore does not support Agent review. The unified command path supports
completion with the reconciled caller-execution chain below. Agent-reviewed
completion cannot unlock human-independent dependencies.
Existing human policies are unchanged and cannot be downgraded through planning.

## Recheck boundaries

Admission and effect phases re-run TMCP action auth. Completion still requires
WS-018 evidence gates. An active PR delivery must match the live contract hash;
GitHub merge is recorded but never substitutes for AWR acceptance.

### Caller-managed completion with Agent review

An explicit `caller_managed_execution_and_agent_review` contract may complete
with the developer Agent's `caller_asserted` evidence after an authorized
operator reconciles the matching successful caller receipt. The evidence must
include retrievable artifact bytes and the execution input and output digests.
A distinct authorized Agent must approve the exact evidence and current contract.
Unsettled effects, modified artifacts, stale review or contradictory receipts
refuse completion. Reconciliation does not upgrade evidence trust.

The completion receipt records `execution_basis: caller_asserted_reconciled`,
`approval_basis: agent_review`, `human_approval: false` and
`team_independent_acceptance: false`. Such a completion does not release required
downstream work by default, even within the same workstream. Existing same-stream
ordinary and human completion policies retain their behavior; cross-workstream
delivery adoption still requires human-independent acceptance. Existing contracts
are never converted automatically.

### Explicit same-workstream dependency acceptance

A consumer may explicitly accept one predecessor's Agent-reviewed, reconciled
caller result in its source ledger:

```yaml
depends_on: [API-1]
dependency_acceptance:
  API-1: agent_reviewed_caller_asserted_reconciled
```

Publishing this field produces `awr-team-contract-v2` for that consumer and an
`awr-team-workstreams-v2` bundle. Unchanged contracts retain V1 bytes and hashes.
The publish preview shows the policy before and after; it needs the same source
review and activation as other contract changes. Planning V1 preserves the map
on unrelated edits and refuses dependency edits that would orphan it.

Each mapped predecessor must belong to the same workstream. The selected receipt
must match its current contract and the exact Agent-review/caller-reconciliation
basis, with both human and team-independent acceptance false. Missing entries
retain the existing dependency rule. This does not extend WS-030 cross-workstream
adoption or authorize execution by itself.

Completion binds the exact predecessor receipt IDs. Source activation reopens
completed work whose contract changed and downstream completions that consumed
an invalidated receipt. Historical receipts remain inspectable. Clients must
prepare fresh context and repeat applicable work and review after such changes.
