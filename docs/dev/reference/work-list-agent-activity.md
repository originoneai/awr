# Agent activity in `work.list` summaries

The overview read model uses an explicit session-activity fact to determine whether an Agent is currently running. Report times and audit activity retain their separate meanings.

## Summary field

A `work.list` item with summary version 1 carries this field; consumers must
still tolerate its absence from older services:

```json
{
  "execution": {
    "value": {
      "session_state": "active",
      "last_checkpoint_at_unix_ms": 1795088880000,
      "executor_agent_name": "Build assistant",
      "session_matches_executor": true
    },
    "as_of_unix_ms": 1795089600000,
    "reason": null
  }
}
```

`session_state` is either `active` or `ended`. `last_checkpoint_at_unix_ms` is a timestamp or `null`; it describes the selected session and is not itself evidence that the session is active.

When no session exists, the field is:

```json
{
  "execution": {
    "value": null,
    "as_of_unix_ms": null,
    "reason": "no_session"
  }
}
```

## Field reference

| Aspect | Definition |
| --- | --- |
| Assigned agent | `executor_agent_name` carries the display name from current responsibility, or `null` when unavailable. |
| Session attribution | `session_matches_executor` is true only when the selected session belongs to that agent. Older services may omit both attribution fields. |
| Selected session | The same session of record as `work.observe`, restricted to the work's current ownership version: a session holding a live claim first, then an active session, then the latest checkpoint, then the newer session id. The ownership join matches scope, work, workstream and `ownership_version`. |
| Session state | The selected session's `sessions.state`; only `active` reads as `active`. `ended`, `interrupted` and `incomplete` all read as `ended`. |
| Last checkpoint time | `created_at` of the selected session's latest checkpoint, from the session's `latest_checkpoint_id` pointer. Checkpoint contents stay unread. |
| As-of time | The read transaction's page timestamp, like the other populated summary fields. |
| Absence | A work with no session under the current ownership version — including works whose sessions all belong to older ownership versions — reads as `no_session`, with no guessed state. |

## Why the field stays within the read boundary

The summary is already filtered to works the reader may read; this field adds
the selected session's activity and the work's assigned agent within that
boundary. It carries no session, client, conversation or
actor identifier, no checkpoint content, and no claim or lease state. Reading
it grants no execution permission; agent readers' delegation scope is
unchanged. A hidden work stays absent, with or without this field.

## Observer adaptation

The bridge keeps the report author separate from the assigned agent. For a
named executor it attributes activity only when `session_matches_executor` is
true. It also omits another agent's checkpoint time from that activity.
With a matching session, or an older response that provides only session
activity, `active` maps to true and `ended` to false. An explicit `no_session`
maps to false. The bridge leaves an unknown agent unnamed.

If `execution` is absent, the bridge leaves `agentActive` unset. The derivation then keeps Agent activity unknown. The bridge must not substitute report timestamps, checkpoint timestamps, claims, or audit events for this fact.

The synthetic full demo emits the field from each task's recorded `agent_active` value and uses the report time as its checkpoint time.

## Service status

The production Team service provides this field in every `work.list` and
`work.search` summary item (AWR-PPD-056). The existing bounded page query
carries the liveness fact from its selected session of record; it adds no
separate page query or per-work queries. See [Team workstream
service](team-workstream-service.md) for the summary envelope.
