/**
 * Team Web bridge helpers (WS-044).
 * Demo fixtures when not live; live `--team-url` proxies to awr-server `/v1/web`
 * (cookie session, authorized reads and dedicated management routes).
 */
'use strict';

const { forDisplay, mapObservation, mapStructuredWaits, validStructuredWaits, createGithubObserver } = require('./team-progress');
const { projectDirectory } = require('./directory');
const { createDemoOrganization, DemoReadError, DEMO_FUTURE_READ_OPS, canonicalOverviewInput, demoOverviewAsOf,
  canonicalProjectList, canonicalPeriodUpdates, canonicalOrganizationDirectory,
  canonicalPerspectiveFacts, canonicalDepartmentFacts } = require('./demo-organization');
const { OBSERVATION_STALE_AFTER_MS, READ_TIMEOUT_MS, OVERVIEW_DEADLINE_MS, compareAuthoritative, resolveCurrency } = require('./observation-contract');

const crypto = require('crypto');
const fs = require('fs');
const http = require('http');
const https = require('https');
const path = require('path');
const { StringDecoder } = require('string_decoder');
const { setTimeout: delay } = require('node:timers/promises');
const upstreamClient = require('./upstream');

// Project import can spend 30s creating the project and 60s bootstrapping
// it. Only observation reads should inherit the short page deadline.
const WEB_OPERATION_TIMEOUT_MS = 120_000;

/**
 * Parse a single SSE frame (without the trailing `\n\n` delimiter) into its
 * event type and decoded data payload.
 */
function parseSseFrame(rawFrame) {
  let eventName = null;
  let id = null;
  const dataLines = [];
  for (const line of rawFrame.split('\n')) {
    if (line === '' || line.startsWith(':')) continue;
    const colon = line.indexOf(':');
    const field = colon === -1 ? line : line.slice(0, colon);
    let value = colon === -1 ? '' : line.slice(colon + 1);
    if (value.startsWith(' ')) value = value.slice(1);
    if (field === 'event') eventName = value;
    else if (field === 'data') dataLines.push(value);
    else if (field === 'id') id = value;
  }
  if (dataLines.length === 0) {
    return {
      rawFrame,
      event: eventName,
      id,
      rawData: null,
      data: null,
      commentOnly: eventName === null,
    };
  }
  const rawData = dataLines.join('\n');
  let data = null;
  try {
    data = JSON.parse(rawData);
  } catch {
    data = null;
  }
  return {
    rawFrame,
    event: eventName || 'message',
    id,
    rawData,
    data,
    commentOnly: false,
  };
}

/**
 * Incremental `\n\n`-delimited SSE frame parser safe across arbitrary TCP chunk
 * boundaries and multi-byte UTF-8 sequences.
 */
function createSseFrameParser(onFrame) {
  const decoder = new StringDecoder('utf8');
  let buffer = '';

  function drain() {
    let sep = buffer.indexOf('\n\n');
    while (sep !== -1) {
      const rawFrame = buffer.slice(0, sep);
      buffer = buffer.slice(sep + 2);
      onFrame(parseSseFrame(rawFrame));
      sep = buffer.indexOf('\n\n');
    }
  }

  return {
    push(chunk) {
      const text = Buffer.isBuffer(chunk) ? decoder.write(chunk) : String(chunk);
      if (!text) return;
      buffer = (buffer + text).replace(/\r\n/g, '\n');
      drain();
    },
    end() {
      const tail = decoder.end();
      if (tail) buffer = (buffer + tail).replace(/\r\n/g, '\n');
      drain();
      if (buffer.trim().length > 0) {
        const remaining = buffer;
        buffer = '';
        onFrame(parseSseFrame(remaining));
      }
    },
  };
}

function parseNumericRevision(value) {
  if (typeof value !== 'string') return null;
  const trimmed = value.trim();
  return /^(0|[1-9]\d*)$/.test(trimmed) ? trimmed : null;
}

function maxNumericRevision(a, b) {
  const left = parseNumericRevision(a);
  const right = parseNumericRevision(b);
  if (!left) return right;
  if (!right) return left;
  return BigInt(left) >= BigInt(right) ? left : right;
}

function revisionOlderThan(candidate, minimum) {
  const min = parseNumericRevision(minimum);
  if (!min) return false;
  const cur = parseNumericRevision(candidate);
  if (!cur) return true;
  return BigInt(cur) < BigInt(min);
}

/** Owned Observer path so browsers attach the session to /api/team/* routes. */
const OWNED_COOKIE_PATH = '/api/team';
const UPSTREAM_COOKIE_PATH = '/v1/web';
const INBOX_PAGE_SIZE = 20;
const INBOX_READ_OPS = new Set(['work.prepare', 'work.admission', 'work.observe', 'work.recovery',
  'review.inspect', 'delivery.neutral.inspect', 'delivery.integration.inspect', 'delivery.source.status']);

/**
 * Bounded read-only observation adapter (AWR-OBS-001). Every implemented Team
 * query is reachable except deferred full ops audit and route setup discovery;
 * commands are never exposed. The
 * selector, paging and budget rules mirror the authoritative upstream
 * WorkstreamQuery validation so bad requests fail here with an explainable
 * error; the upstream service reauthorizes the caller's own cookie session on
 * every forwarded read. Selector values are never echoed in errors.
 */
// Route setup belongs to the Agent workflow, not this observation surface.
// The drift guard pins this explicit boundary.
const READ_DEFERRED_OPS = new Set(['delivery.routes']);
const READ_PROJECT_WIDE = new Set(['capabilities', 'workstreams.list', 'work.inbox', 'updates.list', 'update.inspect']);
const READ_WORK_LIST = new Set(['work.list', 'work.graph', 'work.search', 'planning.outcome', 'planning.candidates']);
const READ_AUDIT = new Set(['audit.requests', 'audit.development', 'audit.history', 'audit.export', 'audit.count']);
const READ_EXACT_WORK = new Set(['task.assignees', 'delivery.neutral.inspect',
  'delivery.submission.describe', 'delivery.neutral.outcome', 'delivery.source.status',
  'delivery.integration.inspect']);
const READ_WORK_SELECTION = new Set(['work.prepare', 'work.admission', 'work.snapshot',
  'work.observe', 'work.recovery', 'command.inspect', 'claim.inspect', 'execution.inspect',
  'handoff.inspect', 'evidence.inspect', 'review.inspect', 'review.rounds', 'completion.inspect',
  'delivery.inspect', 'artifact.content', 'artifact.segment', 'delivery.exports']);
const READ_PAGED = new Set(['workstreams.list', 'work.list', 'work.graph', 'work.search', 'events.list',
  'work.next', 'work.inbox', 'task.assignees', 'delivery.exports', 'planning.candidates', 'sources.inspect', 'documents.list', 'decisions.list', 'updates.list', 'review.rounds', 'review.rounds.list', 'review.queue', 'team.reviewers', 'approvals.list', 'handoff.list', 'dependencies.list', 'goals.list', 'goal.inspect', 'lessons.list']);
const READ_CONTEXT_BUDGET = new Set(['work.prepare', 'work.snapshot', 'work.observe', 'work.inbox',
  'source.content', 'artifact.content', 'artifact.segment', 'review.inspect',
  'delivery.neutral.inspect', 'delivery.submission.describe', 'planning.candidates', 'sources.inspect', 'documents.list', 'document.history', 'decisions.list', 'updates.list', 'review.rounds', 'review.rounds.list', 'review.queue', 'team.reviewers', 'approvals.list', 'handoff.list', 'dependencies.list', 'usage.summary', 'goals.list', 'goal.inspect', 'lessons.list']);
const READ_REQUIRED_SELECTOR = {
  'command.inspect': 'request_id',
  'planning.outcome': 'request_id',
  'delivery.neutral.outcome': 'request_id',
  'delivery.integration.inspect': 'request_id',
  'claim.inspect': 'claim_id',
  'execution.inspect': 'execution_id',
  'handoff.inspect': 'handoff_id',
  'evidence.inspect': 'evidence_id',
  'review.inspect': 'review_round_id',
  'source.content': 'source_path',
  'document.history': 'source_path',
  'session.inspect': 'session_id',
  'goal.inspect': 'goal_id',
  'update.inspect': 'update_id',
};
const READ_OPS = new Set([
  ...READ_PROJECT_WIDE, ...READ_WORK_LIST, ...READ_AUDIT, ...READ_EXACT_WORK,
  ...READ_WORK_SELECTION, ...READ_CONTEXT_BUDGET, ...READ_PAGED,
  ...Object.keys(READ_REQUIRED_SELECTOR),
]);
const DEMO_REQUIRED_SELECTOR = {
  'goal.inspect': 'goal_id',
  'lesson.inspect': 'lesson_id',
};
const DEMO_LIST_OPS = new Set(['goals.list', 'lessons.list']);
const READ_ID_KEYS = new Set(['work_id', 'session_id', 'request_id', 'claim_id', 'execution_id',
  'handoff_id', 'evidence_id', 'review_round_id', 'artifact_id', 'export_id', 'workstream_id',
  'change_id', 'member_actor_id', 'category', 'recipient_person_id', 'decision_id',
  'update_id', 'goal_id', 'lesson_id']);
const READ_RESPONSE_LIMIT = { default: 1048576, 'artifact.content': 8388608, 'artifact.segment': 65536 };

/**
 * Single-object reads whose query names an object identity must echo it back
 * (AWR-OBS-002): a reply that omits the echo cannot be attributed to the
 * requested object and is refused. Each entry maps a response path inside
 * data to the query selector it must equal. work.admission and work.recovery
 * carry no object echo in their upstream response today, so they stay
 * attributable only by their request binding (server-side follow-up).
 */
const READ_ECHOES = {
  'work.prepare': [{ path: ['work_id'], selector: 'work_id' }],
  'work.snapshot': [{ path: ['work_id'], selector: 'work_id' }],
  'work.observe': [{ path: ['work_id'], selector: 'work_id' }],
  'sources.inspect': [{ path: ['work_id'], selector: 'work_id' }],
  'documents.list': [{ path: ['work_id'], selector: 'work_id' }],
  'document.history': [
    { path: ['path'], selector: 'source_path' },
    { path: ['work_id'], selector: 'work_id' },
  ],
  'review.rounds': [{ path: ['work_id'], selector: 'work_id' }],
  'handoff.list': [{ path: ['work_id'], selector: 'work_id' }],
  'dependencies.list': [{ path: ['work_id'], selector: 'work_id' }],
  'review.inspect': [
    { path: ['review', 'work_id'], selector: 'work_id' },
    { path: ['review', 'round_id'], selector: 'review_round_id' },
  ],
  'evidence.inspect': [
    { path: ['evidence', 'work_id'], selector: 'work_id' },
    { path: ['evidence', 'evidence_id'], selector: 'evidence_id' },
  ],
  'execution.inspect': [
    { path: ['work_id'], selector: 'work_id' },
    { path: ['execution_id'], selector: 'execution_id' },
    { path: ['claim_id'], selector: 'claim_id' },
  ],
  'claim.inspect': [{ path: ['claim_id'], selector: 'claim_id' }],
  'artifact.content': [
    { path: ['work_id'], selector: 'work_id' },
    { path: ['artifact_id'], selector: 'artifact_id' },
  ],
  // Segments require their artifact, but work attribution stays at the
  // request binding; completion.inspect likewise has no work echo and is
  // bound by the UI through selected_completion_id instead.
  'artifact.segment': [{ path: ['artifact_id'], selector: 'artifact_id' }],
  'delivery.inspect': [{ path: ['delivery', 'work_id'], selector: 'work_id' }],
  'delivery.neutral.inspect': [{ path: ['work_id'], selector: 'work_id' }],
  'delivery.submission.describe': [{ path: ['work_id'], selector: 'work_id' }],
  'delivery.neutral.outcome': [{ path: ['work_id'], selector: 'work_id' }],
  'delivery.source.status': [{ path: ['work_id'], selector: 'work_id' }],
  'delivery.integration.inspect': [{ path: ['integration_id'], selector: 'request_id' }],
  'update.inspect': [{ path: ['update', 'update_id'], selector: 'update_id' }],
  'goal.inspect': [{ path: ['goal', 'goal_id'], selector: 'goal_id' }],
  'lessons.list': [{ path: ['work_id'], selector: 'work_id' }],
  'lesson.inspect': [{ path: ['lesson', 'lesson_id'], selector: 'lesson_id' }],
};

function invalidRead(message) {
  return { error: { code: 'InvalidInput', message } };
}

function isBoundedId(value) {
  return typeof value === 'string' && value.length > 0 && value.length <= 128
    && !/[\x00-\x1f\x7f]/.test(value);
}

function isControlledSourcePath(value) {
  return typeof value === 'string' && value.length > 0 && value.length <= 512 && !value.startsWith('/')
    && !value.includes('..') && !value.includes('\\') && !value.includes(':') && !/[\x00-\x1f\x7f]/.test(value);
}

function validateReadQuery(query, additionalOps = null) {
  if (!query || Array.isArray(query) || typeof query !== 'object') {
    return invalidRead('One bounded read query required');
  }
  if (query.protocol_version !== 1) return invalidRead('Unsupported read protocol version');
  const op = query.op;
  const demoFuture = additionalOps?.has(op) === true;
  if (typeof op !== 'string' || !READ_OPS.has(op) && !demoFuture) {
    return { error: { code: 'Unsupported', message: 'Read operation is not exposed by this adapter' } };
  }
  // Key allow-list: identity and authority fields can never ride a read body.
  const allowed = new Set(['protocol_version', 'op']);
  const allowIds = (...keys) => keys.forEach((key) => allowed.add(key));
  if (demoFuture) {
    // Future read shapes stay selector-minimal until their service contracts land.
    if (op === 'lessons.list') allowIds('work_id', 'workstream_id');
  } else if (READ_PROJECT_WIDE.has(op)) {
    // Navigation reads are selector-free.
  } else if (READ_WORK_LIST.has(op)) {
    allowIds('workstream_id');
  } else if (op === 'goals.list' || op === 'goal.inspect' || op === 'approvals.list') {
    allowIds('workstream_id');
  } else if (op === 'lessons.list') {
    allowIds('work_id', 'workstream_id');
  } else if (op === 'sources.inspect' || op === 'documents.list' || op === 'dependencies.list' || op === 'team.reviewers' || op === 'review.rounds.list') {
    allowIds('work_id', 'workstream_id');
  } else if (op === 'usage.summary') {
    allowIds('work_id', 'workstream_id', 'member_actor_id');
  } else if (op === 'document.history') {
    allowIds('work_id');
  } else if (op === 'decisions.list') {
    allowIds('work_id', 'workstream_id', 'decision_id');
    allowed.add('decision_state');
  } else if (op === 'review.queue') {
    allowIds('work_id', 'workstream_id', 'recipient_person_id');
  } else if (op === 'handoff.list') {
    allowIds('work_id', 'workstream_id', 'recipient_person_id');
    allowed.add('handoff_state');
  } else if (READ_AUDIT.has(op)) {
    allowIds('work_id', 'change_id', 'member_actor_id', 'category', 'request_id');
    allowed.add('include_denies');
  } else if (READ_EXACT_WORK.has(op)) {
    allowIds('work_id', 'workstream_id');
  } else if (op === 'work.next') {
    // work.next is selector-free navigation.
  } else {
    allowIds('work_id', 'workstream_id', 'session_id');
  }
  if (READ_PAGED.has(op) || READ_AUDIT.has(op) || DEMO_LIST_OPS.has(op) || op === 'artifact.segment') allowed.add('cursor');
  if (READ_PAGED.has(op) || READ_AUDIT.has(op) || DEMO_LIST_OPS.has(op)) allowed.add('limit');
  if (op === 'work.search' || op === 'task.assignees' || op === 'documents.list') allowed.add('search');
  if (READ_CONTEXT_BUDGET.has(op) || demoFuture) allowed.add('max_context_bytes');
  const required = READ_REQUIRED_SELECTOR[op] || (demoFuture ? DEMO_REQUIRED_SELECTOR[op] : undefined);
  if (required) allowed.add(required);
  if (op === 'artifact.content' || op === 'artifact.segment') allowIds('artifact_id', 'export_id');
  if (['source.content', 'artifact.content', 'artifact.segment'].includes(op)) allowed.add('expected_sha256');
  for (const key of Object.keys(query)) {
    if (!allowed.has(key)) return invalidRead(`Selector ${key} is not valid for ${op}`);
  }
  for (const key of allowed) {
    if (!(key in query)) continue;
    if (READ_ID_KEYS.has(key) && !isBoundedId(query[key])) return invalidRead(`Selector ${key} is invalid`);
  }
  if (op === 'goal.inspect' && typeof query.goal_id === 'string'
    && (Buffer.byteLength(query.goal_id, 'utf8') > 128 || /\p{Cc}/u.test(query.goal_id))) {
    return invalidRead('Selector goal_id is invalid');
  }
  if (required && !(required in query)) return invalidRead(`Selector ${required} is required for ${op}`);
  if (READ_WORK_SELECTION.has(op) && !query.work_id && !query.session_id) {
    return invalidRead(`${op} requires a work or session selector`);
  }
  if (READ_EXACT_WORK.has(op) && !query.work_id) return invalidRead(`${op} requires a work selector`);
  if (!demoFuture && op === 'lessons.list' && !query.work_id) {
    return invalidRead('lessons.list requires a work selector');
  }
  if ('handoff_state' in query && !['pending', 'history', 'all'].includes(query.handoff_state)) {
    return invalidRead('Handoff view is invalid');
  }
  if ('decision_state' in query && !['open', 'replied', 'cancelled', 'all'].includes(query.decision_state)) {
    return invalidRead('Question view is invalid');
  }
  if ('search' in query) {
    const search = query.search;
    if (typeof search !== 'string' || search.length === 0 || search.length > 512
      || /[\x00-\x1f\x7f]/.test(search)) return invalidRead('Selector search is invalid');
  }
  if (op === 'work.search' && query.search === undefined) return invalidRead('Selector search is required');
  if ('cursor' in query) {
    if (!isBoundedCursor(query.cursor)) {
      return invalidRead('Selector cursor is invalid');
    }
  }
  if ('limit' in query) {
    if (!Number.isInteger(query.limit) || query.limit < 1 || query.limit > 100) {
      return invalidRead('Selector limit must be 1 through 100');
    }
  }
  if ('max_context_bytes' in query) {
    const bound = op === 'artifact.content' ? 1048576 : op === 'artifact.segment' ? 4096 : 262144;
    if (!Number.isInteger(query.max_context_bytes)
      || query.max_context_bytes < 1 || query.max_context_bytes > bound) {
      return invalidRead('Selector max_context_bytes is out of bounds');
    }
  }
  if ('expected_sha256' in query) {
    if (typeof query.expected_sha256 !== 'string' || !/^[0-9a-f]{64}$/.test(query.expected_sha256)) {
      return invalidRead('Selector expected_sha256 must be 64 lowercase hexadecimal characters');
    }
  }
  if (op === 'artifact.segment' && query.expected_sha256 === undefined) {
    return invalidRead('Selector expected_sha256 is required for artifact.segment');
  }
  if (op === 'artifact.content' || op === 'artifact.segment') {
    if (('artifact_id' in query) === ('export_id' in query)) {
      return invalidRead('Exactly one of artifact_id or export_id is required');
    }
  }
  if ('source_path' in query) {
    if (!isControlledSourcePath(query.source_path)) {
      return invalidRead('Selector source_path must be a controlled project-relative path');
    }
  }
  if ('include_denies' in query && typeof query.include_denies !== 'boolean') {
    return invalidRead('Selector include_denies must be a boolean');
  }
  return { ok: true };
}

function validWorkstreamList(reply) {
  return reply && typeof reply === 'object' && !Array.isArray(reply)
    && Array.isArray(reply.items)
    && reply.items.every(item => item && typeof item === 'object' && !Array.isArray(item) && isBoundedId(item.id))
    && Number.isSafeInteger(reply.total) && reply.total >= reply.items.length
    && (reply.next_cursor === null || typeof reply.next_cursor === 'string'
      && reply.next_cursor.length > 0 && reply.next_cursor.length <= 4096);
}

function validGoals(reply, op) {
  const d = reply.data;
  const keys = (v, allowed) => v && typeof v === 'object' && !Array.isArray(v)
    && Object.keys(v).every((key) => allowed.includes(key));
  const count = (v) => Number.isSafeInteger(v) && v >= 0;
  const text = (v) => typeof v === 'string';
  const cursor = (v) => v === null || typeof v === 'string' && v.length > 0 && v.length <= 4096;
  const ordered = (values, key) => values.every((value, i) => {
    if (i === 0) return true;
    const previous = key(values[i - 1]), current = key(value);
    for (let j = 0; j < previous.length; j++) {
      const order = Buffer.compare(Buffer.from(previous[j]), Buffer.from(current[j]));
      if (order !== 0) return order < 0;
    }
    return false;
  });
  const outcome = (v) => keys(v, ['completion_status', 'receipt_id', 'independently_verified', 'personal_verified', 'return_count', 'rework_count'])
    && ['current', 'stale', 'not_completed', 'cancelled'].includes(v.completion_status)
    && (v.completion_status === 'current' ? isBoundedId(v.receipt_id) : v.receipt_id === null)
    && typeof v.independently_verified === 'boolean' && (!v.independently_verified || v.completion_status === 'current')
    && (!('personal_verified' in v) || typeof v.personal_verified === 'boolean' && (!v.personal_verified || v.completion_status === 'current'))
    && (v.completion_status === 'cancelled' ? v.return_count === null && v.rework_count === null
      : count(v.return_count) && count(v.rework_count) && v.rework_count <= v.return_count);
  const task = (v) => keys(v, ['work_id', 'key', 'title', 'status', 'shared', 'outcome'])
    && isBoundedId(v.work_id) && isBoundedId(v.key) && text(v.title) && text(v.status)
    && (!('shared' in v) || typeof v.shared === 'boolean')
    && (!('outcome' in v) || outcome(v.outcome) && (v.status === 'cancelled') === (v.outcome.completion_status === 'cancelled'));
  const progressFields = ['visible_tasks', 'active_tasks', 'cancelled', 'shared_tasks', 'completed', 'independently_verified',
    'open', 'stale_completions', 'returned_tasks', 'rework_tasks', 'return_count', 'rework_count'];
  const progressAllowed = [...progressFields, 'personal_verified'];
  const progress = (v, total) => keys(v, progressAllowed) && progressFields.every((field) => count(v[field]))
    && (!('personal_verified' in v) || count(v.personal_verified) && v.independently_verified + v.personal_verified <= v.completed)
    && v.visible_tasks === total && v.active_tasks + v.cancelled === total
    && v.completed + v.open === v.active_tasks && v.independently_verified <= v.completed
    && v.stale_completions <= v.open && v.shared_tasks <= v.active_tasks && v.returned_tasks <= v.active_tasks
    && v.rework_tasks <= v.returned_tasks && v.returned_tasks <= v.return_count
    && v.rework_tasks <= v.rework_count && v.rework_count <= v.return_count;
  const coverage = (status) => ['complete', 'partial', 'not_collected'].includes(status);
  const effort = (v) => keys(v, ['session_count', 'active_session_count', 'duration', 'tokens', 'cost', 'coverage',
    'additive_across_goals', 'usage_provenance', 'duration_basis'])
    && keys(v.duration, ['status', 'summed_ms', 'wall_clock_ms', 'sessions_with_duration', 'sessions_without_duration'])
    && keys(v.tokens, ['status', 'input_tokens', 'output_tokens', 'cached_input_tokens', 'sessions_with_usage', 'sessions_without_usage'])
    && keys(v.cost, ['status', 'amount_micros', 'currency']) && v.cost.status === 'not_collected'
    && validRollup(v) && v.tokens.sessions_with_usage + v.tokens.sessions_without_usage === v.session_count
    && v.duration.sessions_with_duration + v.duration.sessions_without_duration === v.session_count
    && keys(v.coverage, ['duration_status', 'usage_status', 'tasks_without_sessions'])
    && coverage(v.coverage.duration_status) && coverage(v.coverage.usage_status) && count(v.coverage.tasks_without_sessions)
    && v.additive_across_goals === false && v.usage_provenance === 'caller_declared_host_session'
    && v.duration_basis === 'recorded_session_events';
  const boundedOrphanGoalId = (v) => typeof v === 'string' && v.length > 0 && v.length <= 512
    && !/[\x00-\x1f\x7f]/.test(v);
  const orphan = (v) => keys(v, ['kind', 'goal_id', 'task', 'reason'])
    && v.kind === 'orphan_work' && boundedOrphanGoalId(v.goal_id) && task(v.task)
    && ['unknown_goal', 'cancelled_goal', 'archived_goal'].includes(v.reason);
  const goal = (v, preview) => keys(v, ['kind', 'goal_id', 'key', 'title', 'status',
    'success_criteria', 'departments', 'department_reason', 'tasks', 'hidden_task_count',
    'uncovered', 'progress', 'effort', ...(preview ? ['task_total', 'tasks_next_cursor'] : [])])
    && v.kind === 'goal' && isBoundedId(v.goal_id) && v.key === v.goal_id
    && text(v.title) && text(v.status) && Array.isArray(v.success_criteria)
    && v.success_criteria.every(text) && Array.isArray(v.departments) && v.departments.length === 0
    && v.department_reason === 'goal_department_not_registered'
    && Array.isArray(v.tasks) && v.tasks.every(task)
    && (!('progress' in v) && !('effort' in v) || progress(v.progress, preview ? v.task_total : d.total)
      && effort(v.effort) && v.effort.coverage.tasks_without_sessions <= v.progress.active_tasks
      && v.tasks.every((t) => t.outcome && typeof t.shared === 'boolean'))
    && ordered(v.tasks, (t) => [t.work_id])
    && count(v.hidden_task_count) && typeof v.uncovered === 'boolean'
    && (!preview || v.tasks.length <= 20 && count(v.task_total) && v.task_total >= v.tasks.length
      && cursor(v.tasks_next_cursor) && (v.tasks_next_cursor !== null) === (v.task_total > v.tasks.length));
  if (!keys(reply, ['protocol_version', 'scope_id', 'selection_basis', 'source_snapshot_id',
    'project_revision', 'coordinator_epoch', 'project_status', 'workstream_id', 'authority_version', 'data'])
    || !text(reply.project_status)
    || !keys(d, ['items', 'goal', 'total', 'next_cursor', 'truncated', 'orphan_work',
    'read_only', 'execution_authorized', 'as_of']) || d.read_only !== true
    || d.execution_authorized !== false || !count(d.total) || !cursor(d.next_cursor)
    || d.truncated !== (d.next_cursor !== null)
    || !keys(d.as_of, ['at_unix_ms', 'source_snapshot_id', 'project_revision'])
    || !Number.isSafeInteger(d.as_of.at_unix_ms) || d.as_of.at_unix_ms < 0
    || d.as_of.source_snapshot_id !== reply.source_snapshot_id
    || d.as_of.project_revision !== reply.project_revision) return false;
  if (op === 'goals.list') return !('goal' in d) && !('orphan_work' in d)
    && Array.isArray(d.items) && d.items.length <= d.total
    && d.items.every((v) => v?.kind === 'goal' ? goal(v, true) : orphan(v))
    && ordered(d.items, (v) => v.kind === 'goal' ? ['0', v.goal_id, ''] : ['1', v.task.work_id, v.goal_id]);
  return !('items' in d) && goal(d.goal, false) && d.goal.tasks.length <= d.total
    && Array.isArray(d.orphan_work) && ordered(d.orphan_work, (v) => [v?.task?.work_id ?? '', v?.goal_id ?? ''])
    && d.orphan_work.every((v) => orphan(v)
      && v.goal_id === d.goal.goal_id && d.goal.tasks.some((t) => ['work_id', 'key', 'title', 'status'].every((key) => t[key] === v.task[key])));
}

function validLessons(reply) {
  const d = reply.data;
  if (!isPlainObject(d) || !isBoundedId(d.work_id) || !Array.isArray(d.items)
    || typeof d.truncated !== 'boolean'
    || d.use_for_personnel_evaluation !== false
    || d.execution_authorized !== false
    || !(d.next_cursor === null || (typeof d.next_cursor === 'string' && d.next_cursor.length > 0 && d.next_cursor.length <= 4096))
    || d.truncated !== (d.next_cursor !== null)) {
    return false;
  }
  return d.items.every((item) => {
    if (!isPlainObject(item)
      || !isBoundedId(item.lesson_id)
      || item.work_id !== d.work_id
      || !isBoundedId(item.author_person_id)
      || !isBoundedId(item.source_session_id)
      || !['candidate', 'project', 'team_rule'].includes(item.stage)
      || !['active', 'revoked'].includes(item.status)
      || typeof item.lesson_version !== 'string' || !/^[1-9]\d*$/.test(item.lesson_version)
      || !Number.isSafeInteger(item.created_at_unix_ms) || item.created_at_unix_ms < 0
      || !Number.isSafeInteger(item.updated_at_unix_ms) || item.updated_at_unix_ms < 0
      || !Number.isSafeInteger(item.not_applicable_count) || item.not_applicable_count < 0
      || item.use_for_personnel_evaluation !== false
      || item.original_words_provenance !== 'recorded_by_authors_agent') {
      return false;
    }
    if (item.status === 'revoked') return item.content === null;
    const c = item.content;
    return isPlainObject(c)
      && typeof c.title === 'string' && c.title.length > 0
      && typeof c.original_words === 'string'
      && typeof c.when_to_use === 'string'
      && typeof c.not_applicable === 'string'
      && typeof c.observed_result === 'string';
  });
}

function validOpsAuditResponse(reply, op) {
  if (!isPlainObject(reply) || reply.protocol !== 'awr-ops-audit-v1') return false;
  if (!['project', 'self'].includes(reply.scope)) return false;
  if (reply.execution_authorized === true) return false;
  if (op === 'audit.count') {
    return typeof reply.records === 'number' && Number.isFinite(reply.records) && reply.records >= 0
      && typeof reply.denies === 'number' && Number.isFinite(reply.denies) && reply.denies >= 0;
  }
  if (!Array.isArray(reply.records) || !Array.isArray(reply.denies)) return false;
  if (op === 'audit.export' && reply.export !== true) return false;
  return true;
}

function validReadResponse(reply, op, demoFuture = false) {
  if (reply?.execution_authorized === true) return false;
  // workstreams.list is a flat catalog page without a protocol/data envelope.
  if (op === 'workstreams.list') return validWorkstreamList(reply);
  // Ops audit queries return flat awr-ops-audit-v1 responses without a data wrapper.
  if (op === 'audit.history' || op === 'audit.export' || op === 'audit.count') {
    return validOpsAuditResponse(reply, op);
  }
  // Live Team audit.development / audit.requests responses wrap { data: { scope, items, ... } }
  // without a top-level protocol_version; accept omitted or v1 protocol_version.
  if (op === 'audit.development' || op === 'audit.requests') {
    if (!reply || (reply.protocol_version !== undefined && reply.protocol_version !== 1)) return false;
    if (reply.execution_authorized === true) return false;
    const data = reply.data;
    if (!data || typeof data !== 'object' || Array.isArray(data)) return false;
    if (data.execution_authorized === true) return false;
    if (data.next_cursor != null
      && (typeof data.next_cursor !== 'string' || data.next_cursor.length === 0
        || data.next_cursor.length > 4096)) return false;
    return Array.isArray(data.items);
  }
  if (!reply || reply.protocol_version !== 1) return false;
  // capabilities is flat discovery; the remaining reads carry data.
  if (op === 'capabilities') return reply.protocol === 'awr-team-workstream';
  const data = reply.data;
  if (!data || typeof data !== 'object' || Array.isArray(data)) return false;
  if (data.next_cursor != null
    && (typeof data.next_cursor !== 'string' || data.next_cursor.length === 0
      || data.next_cursor.length > 4096)) return false;
  if (op === 'work.graph') {
    return Array.isArray(data.items) && data.items.every((item) =>
      asObject(item) && (item.structured_waits === undefined || validStructuredWaits(item.structured_waits)));
  }
  if (op === 'work.snapshot') {
    const observation = data.observation;
    if (observation?.execution_authorized === true || !validExecutionHealth(observation?.execution_health)
      || observation?.work_id != null && observation.work_id !== data.work_id
      || observation?.contract_hash != null && observation.contract_hash !== data.contract_hash) return false;
    const waits = observation?.structured_waits;
    if (waits !== undefined && !validStructuredWaits(waits)) return false;
    if (observation?.five_facts !== undefined
      && !validFiveFacts(observation.five_facts, data.work_id, data.contract_hash)) return false;
    if (data.five_facts !== undefined && !validFiveFacts(data.five_facts, data.work_id, data.contract_hash)) return false;
    if (data.acceptance_evidence !== undefined && mapAcceptanceEvidence(data.acceptance_evidence) === null) return false;
    return true;
  }
  if (op === 'work.observe') {
    return validExecutionHealth(data.execution_health)
      && (data.structured_waits === undefined || validStructuredWaits(data.structured_waits))
      && (data.five_facts === undefined
        || validFiveFacts(data.five_facts, data.work_id ?? null, data.contract_hash ?? null));
  }
  if (op === 'sources.inspect') return validRequiredSources(reply);
  if (op === 'documents.list') return validDocuments(reply);
  if (op === 'document.history') return validDocumentHistory(reply);
  if (!demoFuture && (op === 'goals.list' || op === 'goal.inspect')) return validGoals(reply, op);
  if (!demoFuture && op === 'lessons.list') return validLessons(reply);
  if (op === 'decisions.list') return validDecisions(reply);
  if (op === 'updates.list') return validUpdatesList(reply);
  if (op === 'update.inspect') return validUpdateInspect(reply);
  if (op === 'review.rounds') return validReviewRounds(reply);
  if (op === 'review.rounds.list') return validProjectReviewRounds(reply);
  if (op === 'approvals.list') return validApprovalsList(reply);
  if (op === 'review.queue' || op === 'team.reviewers') return validReviewQueue(reply, op);
  if (op === 'handoff.list') return validHandoffs(reply);
  if (op === 'dependencies.list') return validDependencies(reply);
  if (op === 'usage.summary') return validUsageSummary(reply);
  if (op === 'completion.inspect') {
    if (data.five_facts !== undefined && !validFiveFacts(data.five_facts, null, null)) return false;
    return true;
  }
  if (op === 'delivery.inspect') {
    if (data.delivery?.five_facts !== undefined
      && !validFiveFacts(data.delivery.five_facts, data.delivery.work_id ?? null, null)) return false;
    if (data.delivery?.dependencies !== undefined) {
      return Array.isArray(data.delivery.dependencies) && data.delivery.dependencies.every((item) =>
        validDependency(item, data.delivery.work_id) && !('work_title' in item) && !('dependency_position' in item));
    }
    return true;
  }
  return true;
}

function validExecutionHealth(value) {
  return value == null || isPlainObject(value) && isBoundedId(value.state) && isBoundedId(value.reason)
    && typeof value.needs_attention === 'boolean' && typeof value.wait_review_due === 'boolean'
    && (value.wait_since_unix_ms === null || Number.isSafeInteger(value.wait_since_unix_ms) && value.wait_since_unix_ms >= 0)
    && value.execution_authorized === false && value.automatic_resume === false && value.automatic_release === false;
}

function validRollup(r) {
  const nonNegInt = (v) => Number.isSafeInteger(v) && v >= 0;
  if (!asObject(r) || !nonNegInt(r.session_count) || !nonNegInt(r.active_session_count)
    || r.active_session_count > r.session_count) return false;
  const dur = r.duration;
  if (!asObject(dur) || !['collected', 'partial', 'not_collected'].includes(dur.status)
    || !nonNegInt(dur.sessions_with_duration) || !nonNegInt(dur.sessions_without_duration)) return false;
  if (dur.status === 'not_collected') {
    if (dur.summed_ms !== null || dur.wall_clock_ms !== null || dur.sessions_with_duration !== 0) return false;
  } else if (!nonNegInt(dur.summed_ms) || !nonNegInt(dur.wall_clock_ms)
    || dur.wall_clock_ms > dur.summed_ms || dur.sessions_with_duration < 1) return false;
  const tok = r.tokens;
  if (!asObject(tok) || !['collected', 'partial', 'not_collected'].includes(tok.status)
    || !nonNegInt(tok.sessions_with_usage) || !nonNegInt(tok.sessions_without_usage)) return false;
  if (tok.status === 'not_collected') {
    if (tok.input_tokens !== null || tok.output_tokens !== null || tok.cached_input_tokens !== null
      || tok.sessions_with_usage !== 0) return false;
  } else {
    const optTok = (v) => v === null || nonNegInt(v);
    if (!optTok(tok.input_tokens) || !optTok(tok.output_tokens) || !optTok(tok.cached_input_tokens)
      || tok.sessions_with_usage < 1) return false;
  }
  const cost = r.cost;
  if (!asObject(cost) || !['collected', 'not_collected'].includes(cost.status)) return false;
  if (cost.status === 'not_collected') {
    if (cost.amount_micros !== null || cost.currency !== null) return false;
  } else if (!nonNegInt(cost.amount_micros) || typeof cost.currency !== 'string' || !cost.currency.trim()) {
    return false;
  }
  return true;
}

function validUsageSummary(reply) {
  const data = reply.data;
  const nonNegInt = (v) => Number.isSafeInteger(v) && v >= 0;
  const validGroup = (g) => asObject(g) && isBoundedId(g.id)
    && typeof g.name === 'string' && g.name.trim().length > 0 && Array.from(g.name).length <= 128;
  const validMemberCov = (m) => asObject(m) && isBoundedId(m.member_id)
    && ['person', 'actor'].includes(m.member_kind)
    && (m.person_id === null || isBoundedId(m.person_id))
    && (m.display_name === null || typeof m.display_name === 'string' && Array.from(m.display_name).length <= 128)
    && Array.isArray(m.group_ids) && m.group_ids.every(isBoundedId);
  if (!isBoundedId(data.project_id)
    || !['project', 'workstream', 'work'].includes(data.scope)
    || !(data.work_id === null || isBoundedId(data.work_id))
    || !(data.workstream_id === null || isBoundedId(data.workstream_id))
    || !asObject(data.collection)
    || data.collection.personal_ledger_collected !== false
    || data.collection.billing_collected !== false
    || data.collection.cost_status !== 'not_collected'
    || data.collection.is_historical_observation !== true
    || data.collection.is_not_estimated_remaining_time !== true
    || data.execution_authorized !== false
    || data.personal_comparison_ranking !== false
    || data.member_ordering !== 'identifier_asc'
    || !['self', 'project'].includes(data.member_scope)
    || !validRollup(data.project)
    || !Array.isArray(data.by_task)
    || !data.by_task.every((t) => asObject(t) && isBoundedId(t.work_id) && isBoundedId(t.workstream_id) && validRollup(t))
    || !Array.isArray(data.by_member)
    || !asObject(data.coverage)
    || !['complete', 'partial', 'not_collected'].includes(data.coverage.status)
    || !['collected', 'not_collected'].includes(data.coverage.cost_status)
    || !['complete', 'partial', 'not_collected'].includes(data.coverage.usage_status)
    || !['complete', 'partial', 'not_collected'].includes(data.coverage.duration_status)
    || !nonNegInt(data.coverage.hidden_work_count)
    || !asObject(data.coverage.groups) || typeof data.coverage.groups.registered !== 'boolean'
    || !Array.isArray(data.coverage.groups.collected) || !data.coverage.groups.collected.every(validGroup)
    || !Array.isArray(data.coverage.groups.missing) || !data.coverage.groups.missing.every(validGroup)
    || !asObject(data.coverage.members) || data.coverage.members.scope !== data.member_scope
    || !Array.isArray(data.coverage.members.collected) || !data.coverage.members.collected.every(validMemberCov)
    || !Array.isArray(data.coverage.members.missing) || !data.coverage.members.missing.every(validMemberCov)
    || !nonNegInt(data.coverage.members.hidden_member_count)
    || !nonNegInt(data.as_of?.at_unix_ms)
    || data.as_of.source_snapshot_id !== reply.source_snapshot_id
    || data.as_of.project_revision !== reply.project_revision) return false;
  let prevMemberId = null;
  for (const member of data.by_member) {
    if (!validMemberCov(member) || !Array.isArray(member.actor_ids) || !member.actor_ids.every(isBoundedId)
      || 'rank' in member || 'percentile' in member || !validRollup(member)) return false;
    if (prevMemberId !== null && member.member_id <= prevMemberId) return false;
    prevMemberId = member.member_id;
  }
  return true;
}

function validRequestedReviewer(value) {
  return value != null && typeof value === 'object' && !Array.isArray(value) && (value.kind === 'member'
    ? Object.keys(value).length === 2 && isBoundedId(value.person_id)
    : value.kind === 'role' && value.role === 'reviewer' && Object.keys(value).length === 2);
}

function validReviewQueue(reply, op) {
  const data = reply.data;
  const record = (value) => value != null && typeof value === 'object' && !Array.isArray(value);
  const count = (value) => Number.isSafeInteger(value) && value >= 0;
  if (!Array.isArray(data.items) || !count(data.total) || data.total < data.items.length
    || data.truncated !== (data.next_cursor !== null) || data.execution_authorized !== false
    || data.count_scope !== 'authorized_matches' || !count(data.as_of?.at_unix_ms)
    || data.as_of.source_snapshot_id !== reply.source_snapshot_id
    || data.as_of.project_revision !== reply.project_revision) return false;
  if (op === 'team.reviewers' && Object.keys(data).some((key) => ![
    'items', 'total', 'next_cursor', 'truncated', 'count_scope', 'execution_authorized', 'as_of',
    'work_id', 'workstream_id', 'recipient_person_id'].includes(key))) return false;
  if (op === 'team.reviewers') return data.items.every((item) => record(item)
    && Object.keys(item).sort().join(',') === 'name,queue_count,review_duty'
    && typeof item.name === 'string' && item.name.length > 0 && item.review_duty === 'reviewer'
    && count(item.queue_count));
  return Array.isArray(data.groups) && data.groups.every((group) => record(group)
      && validRequestedReviewer(group.requested_reviewer) && count(group.queue_count)
      && count(group.oldest_wait_ms))
    && data.items.every((item) => record(item) && isBoundedId(item.round_id)
      && isBoundedId(item.work_id) && typeof item.work_title === 'string'
      && Number.isSafeInteger(item.round_index) && item.round_index > 0
      && typeof item.contract_matches_current === 'boolean'
      && validRequestedReviewer(item.requested_reviewer)
      && count(item.opened_at_unix_ms) && count(item.wait_ms));
}

function validDecisions(reply) {
  const data = reply.data;
  const text = (value, bytes) => typeof value === 'string' && value.trim().length > 0
    && !value.includes('\0') && Buffer.byteLength(value, 'utf8') <= bytes;
  const name = (value) => value === null || typeof value === 'string' && Array.from(value).length <= 128;
  const person = (value) => asObject(value) && isBoundedId(value.person_id) && name(value.display_name);
  const actor = (value) => person(value) && isBoundedId(value.actor_id) && isBoundedId(value.client_id);
  if (!Array.isArray(data.items) || typeof data.truncated !== 'boolean'
    || data.truncated !== (data.next_cursor !== null) || data.execution_authorized !== false
    || !(data.work_id === null || isBoundedId(data.work_id))
    || !(data.decision_id === null || isBoundedId(data.decision_id))
    || !['open', 'replied', 'cancelled', 'all'].includes(data.decision_state)
    || !Number.isSafeInteger(data.as_of?.at_unix_ms) || data.as_of.at_unix_ms < 0
    || data.as_of.source_snapshot_id !== reply.source_snapshot_id
    || data.as_of.project_revision !== reply.project_revision) return false;
  return data.items.every((item) => {
    if (!asObject(item) || !isBoundedId(item.decision_id) || !isBoundedId(item.work_id)
      || !isBoundedId(item.workstream_id) || !isBoundedId(item.session_id) || !isBoundedId(item.request_key)
      || !text(item.work_title, 8192) || !text(item.question, 2048) || !text(item.impact, 2048)
      || typeof item.decision_version !== 'string' || !/^[1-9]\d*$/.test(item.decision_version)
      || typeof item.contract_hash !== 'string' || !/^[0-9a-f]{64}$/.test(item.contract_hash)
      || typeof item.baseline_matches_current !== 'boolean' || !actor(item.requester)
      || !isBoundedId(item.source_snapshot_id) || item.approval_granted !== false
      || !Number.isSafeInteger(item.created_at_unix_ms) || item.created_at_unix_ms < 0
      || !Array.isArray(item.allowed_responders) || item.allowed_responders.length < 1
      || item.allowed_responders.length > 20 || !item.allowed_responders.every(person)
      || !Array.isArray(item.allowed_responder_person_ids)
      || item.allowed_responder_person_ids.length !== item.allowed_responders.length
      || new Set(item.allowed_responder_person_ids).size !== item.allowed_responders.length
      || !item.allowed_responders.every((responder, index) => responder.person_id === item.allowed_responder_person_ids[index])) return false;
    if (item.state === 'open') return item.reply === null && item.resolution === null;
    return ['replied', 'cancelled'].includes(item.state) && text(item.reply, 4096)
      && actor(item.resolution) && item.resolution.kind === item.state
      && isBoundedId(item.resolution.session_id) && isBoundedId(item.resolution.request_id)
      && Number.isSafeInteger(item.resolution.at_unix_ms) && item.resolution.at_unix_ms >= item.created_at_unix_ms;
  });
}

function validDocuments(reply) {
  const data = reply.data;
  const fields = new Set(['path', 'name', 'summary', 'summary_kind', 'sha256', 'byte_length',
    'source_kind', 'readable', 'status', 'reason', 'document_position', 'content_work_id']);
  const boundedText = (value, maximum) => typeof value === 'string' && Array.from(value).length <= maximum;
  const fingerprint = (value) => typeof value === 'string' && /^[0-9a-f]{64}$/.test(value);
  if (!Array.isArray(data.items) || !Number.isSafeInteger(data.total) || data.total < data.items.length
    || typeof data.truncated !== 'boolean' || data.truncated !== (data.next_cursor !== null)
    || data.read_only !== true || data.execution_authorized !== false
    || data.content_read_limit_bytes !== 262144
    || !['work', 'authorized_workstreams', 'authorized_works'].includes(data.scope)
    || !Number.isSafeInteger(data.as_of?.at_unix_ms) || data.as_of.at_unix_ms < 0
    || data.as_of.source_snapshot_id !== reply.source_snapshot_id
    || data.as_of.project_revision !== reply.project_revision) return false;
  return data.items.every((item) => {
    if (!asObject(item) || Object.keys(item).some((key) => !fields.has(key))
      || !Number.isSafeInteger(item.document_position) || item.document_position < 1
      || item.document_position > data.total || item.source_kind !== 'registered_source'
      || item.summary_kind !== 'source_excerpt'
      || ('content_work_id' in item && !isBoundedId(item.content_work_id))
      || (data.scope === 'authorized_workstreams' && 'content_work_id' in item)
      || !(item.path === null || isControlledSourcePath(item.path))
      || !(item.name === null || boundedText(item.name, 256))
      || !(item.summary === null || boundedText(item.summary, 512))) return false;
    if (item.status === 'available' || item.status === 'too_large') {
      return isControlledSourcePath(item.path) && boundedText(item.name, 256) && item.name.length > 0
        && fingerprint(item.sha256) && Number.isSafeInteger(item.byte_length) && item.byte_length >= 0
        && (item.status === 'available'
          ? item.readable === true && item.reason === null && item.byte_length <= data.content_read_limit_bytes
          : item.readable === false && item.reason === 'content_exceeds_read_budget'
            && item.byte_length > data.content_read_limit_bytes);
    }
    return ['restricted', 'missing', 'changed', 'unverified'].includes(item.status)
      && item.readable === false && boundedText(item.reason, 128) && item.reason.length > 0
      && item.name === null && item.summary === null && item.sha256 === null && item.byte_length === null
      && (item.status !== 'restricted' || item.path === null && item.reason === 'permission_restricted'
        && !('content_work_id' in item));
  });
}

function validDocumentHistory(reply) {
  const data = reply.data;
  const asOf = asObject(data.as_of);
  const dataFields = new Set([
    'path', 'work_id', 'items', 'total', 'limit', 'truncated', 'order',
    'source_kind', 'attribution_basis', 'read_only', 'execution_authorized', 'as_of',
  ]);
  const itemFields = new Set([
    'source_snapshot_id', 'recorded_at_unix_ms', 'digest_prefix', 'submitted_by',
  ]);
  const boundedName = (value) => typeof value === 'string' && value.length > 0
    && Array.from(value).length <= 128;
  if (!Object.keys(data).every((key) => dataFields.has(key))
    || !isControlledSourcePath(data.path)
    || !(data.work_id === null || isBoundedId(data.work_id))
    || !Array.isArray(data.items) || data.items.length < 1 || data.items.length > 20
    || data.limit !== 20
    || !Number.isSafeInteger(data.total) || data.total < data.items.length
    || typeof data.truncated !== 'boolean'
    || data.truncated !== (data.total > data.limit)
    || (data.truncated ? data.items.length !== data.limit : data.items.length !== data.total)
    || data.order !== 'newest_first'
    || data.source_kind !== 'registered_source_snapshots'
    || data.attribution_basis !== 'snapshot_submitter'
    || data.read_only !== true || data.execution_authorized !== false
    || !asOf || Object.keys(asOf).length !== 3
    || !Number.isSafeInteger(asOf.at_unix_ms) || asOf.at_unix_ms < 0
    || asOf.source_snapshot_id !== reply.source_snapshot_id
    || asOf.project_revision !== reply.project_revision) return false;
  const seenSnapshots = new Set();
  return data.items.every((item) => {
    if (!asObject(item)
      || Object.keys(item).length !== itemFields.size
      || Object.keys(item).some((key) => !itemFields.has(key))
      || !isBoundedId(item.source_snapshot_id)
      || seenSnapshots.has(item.source_snapshot_id)
      || !Number.isSafeInteger(item.recorded_at_unix_ms) || item.recorded_at_unix_ms < 0
      || typeof item.digest_prefix !== 'string' || !/^[0-9a-f]{12}$/.test(item.digest_prefix)) {
      return false;
    }
    seenSnapshots.add(item.source_snapshot_id);
    if (item.submitted_by === null) return true;
    const submitter = asObject(item.submitted_by);
    return Boolean(submitter
      && Object.keys(submitter).length === 2
      && isBoundedId(submitter.person_id)
      && boundedName(submitter.display_name));
  });
}

function validDependency(item, work) {
  const fields = new Set(['work_id', 'provider_work_id', 'provider_title', 'version_policy', 'review_assurance',
    'required_version', 'available_version', 'adopted_version', 'consumed_version', 'adoption_valid',
    'validity', 'reason', 'invalidation_reason', 'missing', 'work_title', 'dependency_position']);
  const versionFields = ['required_version', 'available_version', 'adopted_version', 'consumed_version'];
  const missingFields = ['provider_title', ...versionFields];
  const version = (value) => value === null || asObject(value)
    && Object.keys(value).length === 3
    && Object.keys(value).every((key) => ['receipt_id', 'contract_hash', 'source_snapshot_id'].includes(key))
    && (value.receipt_id === null || isBoundedId(value.receipt_id))
    && typeof value.contract_hash === 'string' && /^[0-9a-f]{64}$/.test(value.contract_hash)
    && (value.source_snapshot_id === null || isBoundedId(value.source_snapshot_id));
  if (!asObject(item) || !Object.keys(item).every((key) => fields.has(key))
    || !isBoundedId(item.work_id) || work != null && item.work_id !== work || !isBoundedId(item.provider_work_id)
    || !(item.provider_title === null || typeof item.provider_title === 'string')
    || !['current_contract', 'fixed_delivery'].includes(item.version_policy)
    || !['valid', 'upstream_changed', 'unavailable'].includes(item.validity)
    || !(item.reason === null || isBoundedId(item.reason))
    || !(item.invalidation_reason === undefined || item.invalidation_reason === null || isBoundedId(item.invalidation_reason))
    || !(item.adoption_valid === null || typeof item.adoption_valid === 'boolean')
    || !versionFields.every((key) => version(item[key])) || !asObject(item.missing)
    || Object.keys(item.missing).length !== missingFields.length
    || !Object.keys(item.missing).every((key) => missingFields.includes(key))
    || !missingFields.every((key) => item[key] === null ? isBoundedId(item.missing[key]) : item.missing[key] === null)
    || item.validity === 'valid' && (item.available_version === null || item.required_version === null || item.reason !== null)
    || item.validity === 'unavailable' && item.available_version !== null
    || item.required_version !== null && item.available_version !== null
      && item.required_version.contract_hash !== item.available_version.contract_hash
    || item.validity !== 'valid' && item.reason === null) return false;
  const assurance = item.review_assurance;
  if (assurance !== null && !['agent_reviewed_caller_asserted_reconciled', 'simulated_member_independent'].includes(assurance)) {
    const policy = asObject(assurance?.cross_workstream);
    if (!asObject(assurance) || Object.keys(assurance).length !== 1 || !policy
      || Object.keys(policy).length !== 2
      || !['team_independent', 'simulated_member_independent'].includes(policy.review_assurance)
      || policy.version_policy !== item.version_policy) return false;
  }
  for (const field of ['available_version', 'adopted_version', 'consumed_version']) {
    if (item[field] !== null && !isBoundedId(item[field].receipt_id)) return false;
  }
  const sameVersion = (left, right) => {
    if (left === null || right === null) return left === right;
    return ['receipt_id', 'contract_hash', 'source_snapshot_id'].every((field) => left[field] === right[field]);
  };
  const sameReceipt = (left, right) => left !== null && right !== null
    && left.receipt_id === right.receipt_id && left.contract_hash === right.contract_hash;
  if (asObject(assurance)?.cross_workstream) {
    if (item.adoption_valid === true) {
      if (item.adopted_version === null || !sameVersion(item.required_version, item.adopted_version)
        || !sameVersion(item.available_version, item.adopted_version)
        || item.version_policy === 'fixed_delivery' && item.adopted_version.source_snapshot_id === null) return false;
    } else if (item.adopted_version !== null || item.available_version !== null || item.validity === 'valid'
      || (item.adoption_valid === null || item.version_policy === 'fixed_delivery')
        && item.validity !== 'unavailable') return false;
  } else if (item.adoption_valid !== null || item.version_policy !== 'current_contract'
    || !sameVersion(item.adopted_version, item.consumed_version)) return false;
  if (item.validity === 'valid' && item.consumed_version !== null
    && !sameReceipt(item.consumed_version, item.available_version)) return false;
  return true;
}

function validDependencies(reply) {
  const data = reply.data, asOf = asObject(data.as_of);
  const envelopeFields = new Set(['protocol_version', 'scope_id', 'coordinator_epoch', 'project_status',
    'source_snapshot_id', 'project_revision', 'data', 'workstream_id', 'authority_version']);
  const fields = new Set(['work_id', 'items', 'total', 'next_cursor', 'truncated', 'count_scope', 'count_limited',
    'hidden_count', 'execution_authorized', 'as_of']);
  if (!Object.keys(reply).every((key) => envelopeFields.has(key))
    || !Object.keys(data).every((key) => fields.has(key))
    || !isBoundedId(reply.source_snapshot_id) || !isBoundedId(reply.coordinator_epoch)
    || ['project_status', 'workstream_id'].some((key) => key in reply && !isBoundedId(reply[key]))
    || 'authority_version' in reply && (typeof reply.authority_version !== 'string' || !/^[1-9]\d*$/.test(reply.authority_version))
    || !(data.work_id === null || isBoundedId(data.work_id))
    || !Array.isArray(data.items) || data.items.length > 100
    || !Number.isSafeInteger(data.total) || data.total < data.items.length
    || !(data.next_cursor === null || isBoundedCursor(data.next_cursor))
    || data.truncated !== (data.next_cursor !== null) || data.execution_authorized !== false
    || data.count_scope !== 'authorized_matches' || data.count_limited !== true || data.hidden_count !== null
    || !asOf || Object.keys(asOf).length !== 3
    || !Object.keys(asOf).every((key) => ['at_unix_ms', 'source_snapshot_id', 'project_revision'].includes(key))
    || !Number.isSafeInteger(asOf.at_unix_ms) || asOf.at_unix_ms < 0
    || asOf.source_snapshot_id !== reply.source_snapshot_id || asOf.project_revision !== reply.project_revision) return false;
  const edges = new Set();
  return data.items.every((item) => {
    if (!validDependency(item, data.work_id) || typeof item.work_title !== 'string'
      || !Number.isSafeInteger(item.dependency_position) || item.dependency_position < 1
      || item.dependency_position > data.total) return false;
    const key = JSON.stringify([item.work_id, item.provider_work_id]);
    if (edges.has(key)) return false;
    edges.add(key);
    return true;
  });
}

function validHandoffs(reply) {
  const data = reply.data, asOf = asObject(data.as_of);
  const timestamp = (value) => Number.isSafeInteger(value) && value >= 0;
  const envelopeFields = new Set(['protocol_version', 'scope_id', 'coordinator_epoch', 'project_status',
    'source_snapshot_id', 'project_revision', 'data', 'workstream_id', 'authority_version', 'selection_basis']);
  const dataFields = new Set(['work_id', 'recipient_person_id', 'handoff_state', 'items', 'total', 'next_cursor',
    'truncated', 'count_scope', 'count_limited', 'hidden_count', 'execution_authorized', 'as_of']);
  const asOfFields = new Set(['at_unix_ms', 'source_snapshot_id', 'project_revision', 'handoffs_revision']);
  if (!Object.keys(reply).every((field) => envelopeFields.has(field))
    || !Object.keys(data).every((field) => dataFields.has(field))
    || !isBoundedId(reply.source_snapshot_id) || !isBoundedId(reply.coordinator_epoch)
    || typeof reply.project_revision !== 'string' || !/^(0|[1-9]\d*)$/.test(reply.project_revision)
    || ['project_status', 'selection_basis', 'workstream_id'].some((field) => field in reply && !isBoundedId(reply[field]))
    || 'authority_version' in reply && (typeof reply.authority_version !== 'string' || !/^[1-9]\d*$/.test(reply.authority_version))
    || !(data.work_id === null || isBoundedId(data.work_id))
    || !(data.recipient_person_id === null || isBoundedId(data.recipient_person_id))
    || !['pending', 'history', 'all'].includes(data.handoff_state)
    || !Array.isArray(data.items) || data.items.length > 100
    || data.execution_authorized !== false || !Number.isSafeInteger(data.total) || data.total < data.items.length
    || !(data.next_cursor === null || isBoundedCursor(data.next_cursor))
    || data.truncated !== (data.next_cursor !== null) || data.count_scope !== 'authorized_matches'
    || data.count_limited !== true || data.hidden_count !== null || !asOf
    || !Object.keys(asOf).every((field) => asOfFields.has(field)) || !timestamp(asOf.at_unix_ms)
    || asOf.source_snapshot_id !== reply.source_snapshot_id || asOf.project_revision !== reply.project_revision
    || typeof asOf.handoffs_revision !== 'string' || !/^[0-9a-f]{32}$/.test(asOf.handoffs_revision)) return false;
  const fields = new Set(['handoff_id', 'handoff_position', 'work_id', 'work_title', 'kind', 'status',
    'pending', 'expired', 'group', 'effective_status', 'version', 'from_person_id', 'to_person_id',
    'from_display_name', 'to_display_name', 'created_at_unix_ms', 'updated_at_unix_ms', 'expires_at_unix_ms']);
  const ids = new Set();
  let previous;
  for (const item of data.items) {
    if (!asObject(item) || !Object.keys(item).every((field) => fields.has(field))
      || !['handoff_id', 'work_id', 'from_person_id', 'to_person_id'].every((field) => isBoundedId(item[field]))
      || ids.has(item.handoff_id) || typeof item.work_title !== 'string'
      || !['execution', 'responsibility'].includes(item.kind)
      || !['proposed', 'inspected', 'accepted', 'rejected', 'cancelled', 'timed_out'].includes(item.status)
      || !Number.isSafeInteger(item.handoff_position) || item.handoff_position < 1 || item.handoff_position > data.total
      || typeof item.version !== 'string' || !/^[1-9]\d*$/.test(item.version)
      || !['from_display_name', 'to_display_name'].every((field) => item[field] === null || typeof item[field] === 'string')
      || !timestamp(item.created_at_unix_ms) || !timestamp(item.updated_at_unix_ms)
      || !(item.expires_at_unix_ms === null || timestamp(item.expires_at_unix_ms))) return false;
    const open = ['proposed', 'inspected'].includes(item.status);
    const deadlineElapsed = item.expires_at_unix_ms !== null && item.expires_at_unix_ms <= asOf.at_unix_ms;
    const pending = open && !deadlineElapsed, expired = item.status === 'timed_out' || open && deadlineElapsed;
    if (item.pending !== pending || item.expired !== expired || item.group !== (pending ? 'pending' : 'history')
      || item.effective_status !== (expired ? 'expired' : item.status)
      || data.handoff_state === 'pending' && !pending || data.handoff_state === 'history' && pending
      || previous && item.created_at_unix_ms < previous.created_at_unix_ms) return false;
    ids.add(item.handoff_id);
    previous = item;
  }
  return true;
}

const REVIEW_SUMMARY_FIELDS = ['state', 'bundle_hash', 'contract_hash', 'contract_matches_current',
  'artifact_digest', 'reviewer_role', 'role_basis', 'reviewer_actor_id', 'reviewer_person_id',
  'decision', 'decided_at_unix_ms', 'reason_first_line'];

function validReviewRoundItem(item, total, digest) {
  if (!asObject(item) || !isBoundedId(item.round_id)
    || !Number.isSafeInteger(item.round_index) || item.round_index < 1
    || !Number.isSafeInteger(item.round_position) || item.round_position < 1 || item.round_position > total
    || typeof item.readable !== 'boolean' || !asObject(item.missing)) return false;
  // Older servers omit both the candidate binding and its missing-field entry.
  const hasCandidate = Object.hasOwn(item, 'current_candidate') || Object.hasOwn(item.missing, 'current_candidate');
  if (!item.readable) {
    return item.reason === 'not_in_review_work_scope'
      && (!hasCandidate || item.current_candidate === null && item.missing.current_candidate === item.reason)
      && REVIEW_SUMMARY_FIELDS.every((field) => item[field] === null && item.missing[field] === item.reason);
  }
  if (item.reason !== null || !['open', 'approved', 'rejected', 'invalidated'].includes(item.state)
    || hasCandidate && (typeof item.current_candidate !== 'boolean' || item.missing.current_candidate !== null)
    || !digest(item.bundle_hash) || !digest(item.contract_hash) || typeof item.contract_matches_current !== 'boolean'
    || !(item.artifact_digest === null || digest(item.artifact_digest))
    || !(item.reviewer_role === null || ['independent_reviewer', 'author_reviewer', 'agent_reviewer', 'simulated_member_reviewer'].includes(item.reviewer_role))
    || item.role_basis !== (item.reviewer_role === null ? null : 'recorded_approval_basis')
    || !(item.reviewer_actor_id === null || isBoundedId(item.reviewer_actor_id))
    || !(item.reviewer_person_id === null || isBoundedId(item.reviewer_person_id))
    || !(item.decision === null || ['approve', 'reject'].includes(item.decision))
    || !(item.decided_at_unix_ms === null || Number.isSafeInteger(item.decided_at_unix_ms) && item.decided_at_unix_ms >= 0)
    || !(item.reason_first_line === null || typeof item.reason_first_line === 'string' && !/[\r\n\u0085\u2028\u2029]/.test(item.reason_first_line))
    || !REVIEW_SUMMARY_FIELDS.every((field) => item.missing[field] === (item[field] === null ? 'not_recorded' : null))) return false;
  const noDecision = item.decision === null;
  if (noDecision !== (item.decided_at_unix_ms === null) || noDecision !== (item.reviewer_actor_id === null)
    || noDecision !== (item.reason_first_line === null)
    || noDecision && (item.reviewer_role !== null || item.reviewer_person_id !== null)) return false;
  return true;
}

function validReviewRounds(reply) {
  const data = reply.data, asOf = asObject(data.as_of);
  const digest = (value) => typeof value === 'string' && /^[0-9a-f]{64}$/.test(value);
  if (!isBoundedId(data.work_id) || !Array.isArray(data.items) || data.items.length > 100
    || data.execution_authorized !== false || !Number.isSafeInteger(data.total) || data.total < data.items.length
    || !(data.next_cursor === null || isBoundedCursor(data.next_cursor))
    || data.truncated !== (data.next_cursor !== null) || !asOf
    || !Number.isSafeInteger(asOf.at_unix_ms) || asOf.at_unix_ms < 0
    || asOf.source_snapshot_id !== reply.source_snapshot_id || asOf.project_revision !== reply.project_revision
    || typeof asOf.rounds_revision !== 'string' || !/^[0-9a-f]{32}$/.test(asOf.rounds_revision)) return false;
  const ids = new Set();
  let previousIndex = 0;
  for (const item of data.items) {
    if (!validReviewRoundItem(item, data.total, digest)
      || ids.has(item.round_id)
      || item.round_index <= previousIndex) return false;
    ids.add(item.round_id);
    previousIndex = item.round_index;
  }
  return true;
}

function validProjectReviewRounds(reply) {
  const data = reply.data, asOf = asObject(data.as_of);
  const digest = (value) => typeof value === 'string' && /^[0-9a-f]{64}$/.test(value);
  if (!(data.work_id === null || data.work_id === undefined || isBoundedId(data.work_id))
    || !Array.isArray(data.items) || data.items.length > 100
    || data.execution_authorized !== false || !Number.isSafeInteger(data.total) || data.total < data.items.length
    || !(data.next_cursor === null || isBoundedCursor(data.next_cursor))
    || data.truncated !== (data.next_cursor !== null) || !asOf
    || !Number.isSafeInteger(asOf.at_unix_ms) || asOf.at_unix_ms < 0
    || asOf.source_snapshot_id !== reply.source_snapshot_id || asOf.project_revision !== reply.project_revision
    || typeof asOf.rounds_revision !== 'string' || !/^[0-9a-f]{32}$/.test(asOf.rounds_revision)) return false;
  const ids = new Set();
  for (const item of data.items) {
    if (!isBoundedId(item?.work_id) || !validReviewRoundItem(item, data.total, digest) || ids.has(item.round_id)) return false;
    ids.add(item.round_id);
  }
  return true;
}

function validApprovalsList(reply) {
  const data = reply.data, asOf = asObject(data.as_of);
  if (!Array.isArray(data.items) || data.items.length > 100
    || data.execution_authorized !== false || !Number.isSafeInteger(data.total) || data.total < data.items.length
    || !(data.next_cursor === null || isBoundedCursor(data.next_cursor))
    || data.truncated !== (data.next_cursor !== null) || !asOf
    || !Number.isSafeInteger(asOf.at_unix_ms) || asOf.at_unix_ms < 0
    || asOf.source_snapshot_id !== reply.source_snapshot_id || asOf.project_revision !== reply.project_revision
    || typeof asOf.approvals_revision !== 'string' || !/^[0-9a-f]{64}$/.test(asOf.approvals_revision)) return false;
  const ids = new Set();
  for (const item of data.items) {
    if (!asObject(item) || !isBoundedId(item.source_id) || ids.has(item.approval_id)
      || !['plan-approval', 'lesson-confirmation'].includes(item.kind)
      || item.approval_id !== (item.kind === 'plan-approval' ? 'plan:' : 'lesson:') + item.source_id
      || !(item.recipient_person_id === null || isBoundedId(item.recipient_person_id))
      || !(item.title === null || typeof item.title === 'string')
      || !(item.since_unix_ms === null || Number.isSafeInteger(item.since_unix_ms) && item.since_unix_ms >= 0)) return false;
    ids.add(item.approval_id);
  }
  return true;
}

function validRequiredSources(reply) {
  const data = reply.data, collection = asObject(data.collection), asOf = asObject(data.as_of);
  const timestamp = (value) => Number.isSafeInteger(value) && value >= 0;
  const reason = (value) => typeof value === 'string' && value.length > 0 && value.length <= 1024;
  const digest = (value) => typeof value === 'string' && /^[0-9a-f]{64}$/.test(value);
  const nullableReason = (value) => value === null || reason(value);
  if (!collection || !asOf || !Array.isArray(data.items) || data.items.length > 100
    || !(data.work_id === null || isBoundedId(data.work_id)) || data.execution_authorized !== false
    || !Number.isSafeInteger(data.total) || data.total < data.items.length
    || !(data.next_cursor === null || isBoundedCursor(data.next_cursor))
    || data.truncated !== (data.next_cursor !== null)
    || collection.required_total !== data.total || typeof collection.complete !== 'boolean'
    || collection.completeness !== (collection.complete ? 'complete' : 'incomplete')
    || !['work', 'authorized_workstreams'].includes(collection.scope)
    || collection.verification_basis !== 'active_source_snapshot' || collection.recovery_scope !== 'page'
    || !timestamp(collection.checked_at_unix_ms) || asOf.at_unix_ms !== collection.checked_at_unix_ms
    || asOf.source_snapshot_id !== reply.source_snapshot_id || asOf.project_revision !== reply.project_revision
    || !Array.isArray(collection.reasons) || collection.reasons.length > 100 || !collection.reasons.every(reason)
    || new Set(collection.reasons).size !== collection.reasons.length
    || collection.complete !== (collection.reasons.length === 0)
    || !Array.isArray(collection.recovery) || collection.recovery.length > data.items.length) return false;
  const positions = new Set();
  for (const item of data.items) {
    if (!asObject(item) || !Number.isSafeInteger(item.source_position) || item.source_position < 1
      || item.source_position > data.total || positions.has(item.source_position)
      || !(item.path === null || isControlledSourcePath(item.path))
      || !(item.expected_sha256 === null || digest(item.expected_sha256))
      || !(item.current_sha256 === null || digest(item.current_sha256))
      || !['consistent', 'changed', 'missing', 'forbidden', 'unverified'].includes(item.status)
      || item.checked_at_unix_ms !== collection.checked_at_unix_ms
      || !asObject(item.missing) || !['path', 'expected_sha256', 'current_sha256'].every((key) => nullableReason(item.missing[key]))
      || !nullableReason(item.reason)) return false;
    positions.add(item.source_position);
    if (item.status === 'consistent') {
      if (item.reason !== null || item.path === null
        || !digest(item.expected_sha256) || item.expected_sha256 !== item.current_sha256) return false;
    } else if (!reason(item.reason) || collection.complete || !collection.reasons.includes(item.reason)) return false;
    if (item.status === 'forbidden' && (item.path !== null || item.expected_sha256 !== null || item.current_sha256 !== null
      || item.reason !== 'required_spec_forbidden' || !Object.values(item.missing).every((value) => value === 'permission_restricted'))) return false;
    if (item.reason === 'required_spec_forbidden' && item.status !== 'forbidden') return false;
    if (item.status === 'changed' && (item.path === null || !digest(item.expected_sha256) || !digest(item.current_sha256)
      || item.expected_sha256 === item.current_sha256 || item.reason !== 'spec_digest_mismatch')) return false;
    if (item.status === 'missing' && (item.path === null || item.current_sha256 !== null || item.reason !== 'required_spec_missing')) return false;
  }
  const recoveryPositions = new Set();
  for (const entry of collection.recovery) {
    const item = data.items.find((item) => item.source_position === entry?.source_position);
    if (!asObject(entry) || !item || item.reason === null || entry.reason !== item.reason
      || recoveryPositions.has(entry.source_position) || typeof entry.recognized !== 'boolean'
      || !(entry.next_action === null || typeof entry.next_action === 'string' && entry.next_action.length <= 2048)
      || !entry.recognized && entry.next_action !== null) return false;
    recoveryPositions.add(entry.source_position);
  }
  return recoveryPositions.size === data.items.filter((item) => item.reason !== null).length;
}

function isBoundedCursor(value) {
  return typeof value === 'string' && value.length > 0 && value.length <= 4096
    && !/[\x00-\x1f\x7f]/.test(value);
}

function isPlainObject(value) {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

function hasExactKeys(value, keys) {
  return isPlainObject(value) && Object.keys(value).length === keys.length
    && keys.every((key) => Object.hasOwn(value, key));
}

function validCalendarDate(value) {
  if (typeof value !== 'string' || !/^\d{4}-\d{2}-\d{2}$/.test(value)) return false;
  const year = Number(value.slice(0, 4));
  const month = Number(value.slice(5, 7));
  const day = Number(value.slice(8, 10));
  const leap = year % 4 === 0 && (year % 100 !== 0 || year % 400 === 0);
  const days = [0, 31, leap ? 29 : 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31][month] || 0;
  return year >= 1 && month >= 1 && month <= 12 && day >= 1 && day <= days;
}

function validPeriodKey(kind, key) {
  if (typeof key !== 'string' || key.length === 0 || key.length > 64 || /[\p{Cc}]/u.test(key)) return false;
  if (kind === 'week') return /^\d{4}-W(0[1-9]|[1-4]\d|5[0-3])$/.test(key);
  if (kind === 'month') return /^\d{4}-(0[1-9]|1[0-2])$/.test(key);
  return false;
}

const PERIOD_UPDATE_ENVELOPE_KEYS = [
  'protocol_version', 'scope_id', 'selection_basis', 'coordinator_epoch',
  'project_status', 'source_snapshot_id', 'project_revision', 'data',
];
const PERIOD_UPDATE_AS_OF_KEYS = ['at_unix_ms', 'source_snapshot_id', 'project_revision'];
const PERIOD_UPDATE_RECORD_KEYS = [
  'update_id', 'period_kind', 'period_key', 'starts_on', 'ends_on', 'status', 'summary',
  'author', 'recorded_at_unix_ms', 'version', 'supersedes_update_id', 'fact_snapshot_ref', 'current',
];
const PERIOD_UPDATE_AUTHOR_KEYS = ['person_id', 'display_name'];
const PERIOD_UPDATE_LIST_DATA_KEYS = [
  'project_id', 'items', 'next_cursor', 'truncated', 'as_of', 'execution_authorized',
];
const PERIOD_UPDATE_INSPECT_DATA_KEYS = [
  'project_id', 'update', 'fact_snapshot', 'fact_snapshot_coverage', 'as_of', 'execution_authorized',
];
const PERIOD_UPDATE_FACT_SNAPSHOT_KEYS = [
  'verified', 'completed_without_independent_review', 'waits_opened', 'waits_cleared',
  'review_returned', 'delivered_unverified', 'decisions_made',
];
const PERIOD_UPDATE_WAIT_KINDS = new Set(['decision', 'dependency', 'review', 'external', 'unknown']);

function validPeriodUpdateEnvelope(reply) {
  return hasExactKeys(reply, PERIOD_UPDATE_ENVELOPE_KEYS)
    && reply.protocol_version === 1
    && reply.scope_id === 'main'
    && reply.selection_basis === 'project'
    && isBoundedId(reply.coordinator_epoch)
    && isBoundedId(reply.project_status)
    && isBoundedId(reply.source_snapshot_id)
    && typeof reply.project_revision === 'string' && /^(0|[1-9]\d*)$/.test(reply.project_revision)
    && Number.isSafeInteger(Number(reply.project_revision))
    && isPlainObject(reply.data);
}

function validPeriodUpdateAsOf(asOf, reply) {
  return hasExactKeys(asOf, PERIOD_UPDATE_AS_OF_KEYS)
    && Number.isSafeInteger(asOf.at_unix_ms) && asOf.at_unix_ms >= 0
    && asOf.source_snapshot_id === reply.source_snapshot_id
    && asOf.project_revision === reply.project_revision;
}

function validPeriodUpdateRecord(item, { requireCurrent = false } = {}) {
  if (!hasExactKeys(item, PERIOD_UPDATE_RECORD_KEYS)
    || !isBoundedId(item.update_id)
    || !['week', 'month'].includes(item.period_kind)
    || !validPeriodKey(item.period_kind, item.period_key)
    || !validCalendarDate(item.starts_on)
    || !validCalendarDate(item.ends_on)
    || item.ends_on < item.starts_on
    || !['ok', 'risk', 'off'].includes(item.status)
    || typeof item.summary !== 'string' || item.summary.trim().length === 0
    || Array.from(item.summary).length > 200 || /[\p{Cc}]/u.test(item.summary)
    || !hasExactKeys(item.author, PERIOD_UPDATE_AUTHOR_KEYS)
    || !isBoundedId(item.author.person_id)
    || typeof item.author.display_name !== 'string' || item.author.display_name.trim().length === 0
    || Array.from(item.author.display_name).length > 128 || /[\p{Cc}]/u.test(item.author.display_name)
    || !Number.isSafeInteger(item.recorded_at_unix_ms) || item.recorded_at_unix_ms < 0
    || typeof item.version !== 'string' || !/^[1-9]\d*$/.test(item.version)
    || !Number.isSafeInteger(Number(item.version))
    || !(item.fact_snapshot_ref === null || isBoundedId(item.fact_snapshot_ref))
    || (requireCurrent ? item.current !== true : typeof item.current !== 'boolean')) {
    return false;
  }
  return item.version === '1'
    ? item.supersedes_update_id === null
    : isBoundedId(item.supersedes_update_id) && item.supersedes_update_id !== item.update_id;
}

function validCountedWorkIds(value, unique) {
  if (!hasExactKeys(value, ['count', 'work_ids'])
    || !Array.isArray(value.work_ids)
    || !Number.isSafeInteger(value.count)
    || value.count !== value.work_ids.length) {
    return false;
  }
  for (let i = 0; i < value.work_ids.length; i += 1) {
    const id = value.work_ids[i];
    if (!isBoundedId(id)) return false;
    if (i > 0 && (unique ? value.work_ids[i - 1] >= id : value.work_ids[i - 1] > id)) return false;
  }
  return true;
}

function validWaitMetric(value) {
  if (!hasExactKeys(value, ['count', 'kinds'])
    || !Array.isArray(value.kinds)
    || !Number.isSafeInteger(value.count) || value.count < 0) {
    return false;
  }
  const seenKinds = new Set();
  let total = 0;
  for (const entry of value.kinds) {
    if (!hasExactKeys(entry, ['kind', 'count', 'work_ids'])
      || !PERIOD_UPDATE_WAIT_KINDS.has(entry.kind) || seenKinds.has(entry.kind)
      || !Array.isArray(entry.work_ids) || entry.work_ids.length === 0
      || !Number.isSafeInteger(entry.count) || entry.count !== entry.work_ids.length) {
      return false;
    }
    for (let i = 0; i < entry.work_ids.length; i += 1) {
      const id = entry.work_ids[i];
      if (!isBoundedId(id)) return false;
      if (i > 0 && entry.work_ids[i - 1] > id) return false;
    }
    seenKinds.add(entry.kind);
    total += entry.count;
  }
  return total === value.count;
}

function validPeriodUpdateFactSnapshot(snapshot) {
  return hasExactKeys(snapshot, PERIOD_UPDATE_FACT_SNAPSHOT_KEYS)
    && validCountedWorkIds(snapshot.verified, true)
    && validCountedWorkIds(snapshot.completed_without_independent_review, true)
    && validWaitMetric(snapshot.waits_opened)
    && validWaitMetric(snapshot.waits_cleared)
    && validCountedWorkIds(snapshot.review_returned, true)
    && validCountedWorkIds(snapshot.delivered_unverified, true)
    && validCountedWorkIds(snapshot.decisions_made, false);
}

function validPeriodUpdateFactSnapshotCoverage(coverage) {
  return hasExactKeys(coverage, ['complete', 'hidden_work_count'])
    && typeof coverage.complete === 'boolean'
    && Number.isSafeInteger(coverage.hidden_work_count) && coverage.hidden_work_count >= 0
    && coverage.complete === (coverage.hidden_work_count === 0);
}

function comparePeriodUpdateKeyDesc(left, right) {
  for (const field of ['starts_on', 'ends_on', 'period_key', 'update_id']) {
    if (left[field] !== right[field]) return left[field] > right[field] ? -1 : 1;
  }
  return 0;
}

function validUpdatesList(reply) {
  if (!validPeriodUpdateEnvelope(reply)) return false;
  const data = reply.data;
  if (!hasExactKeys(data, PERIOD_UPDATE_LIST_DATA_KEYS)
    || !isBoundedId(data.project_id)
    || !Array.isArray(data.items) || data.items.length > 100
    || !(data.next_cursor === null || isBoundedCursor(data.next_cursor))
    || typeof data.truncated !== 'boolean' || data.truncated !== (data.next_cursor !== null)
    || data.execution_authorized !== false
    || !validPeriodUpdateAsOf(data.as_of, reply)) {
    return false;
  }
  const seenIds = new Set();
  for (let i = 0; i < data.items.length; i += 1) {
    const item = data.items[i];
    if (!validPeriodUpdateRecord(item, { requireCurrent: true }) || seenIds.has(item.update_id)) return false;
    if (i > 0 && comparePeriodUpdateKeyDesc(data.items[i - 1], item) >= 0) return false;
    seenIds.add(item.update_id);
  }
  return true;
}

function validUpdateInspect(reply) {
  if (!validPeriodUpdateEnvelope(reply)) return false;
  const data = reply.data;
  if (!hasExactKeys(data, PERIOD_UPDATE_INSPECT_DATA_KEYS)
    || !isBoundedId(data.project_id)
    || data.execution_authorized !== false
    || !validPeriodUpdateAsOf(data.as_of, reply)
    || !validPeriodUpdateRecord(data.update, { requireCurrent: false })) {
    return false;
  }
  if (data.update.fact_snapshot_ref === null) {
    return data.fact_snapshot === null && data.fact_snapshot_coverage === null;
  }
  return validPeriodUpdateFactSnapshot(data.fact_snapshot)
    && validPeriodUpdateFactSnapshotCoverage(data.fact_snapshot_coverage);
}

function validPageCoverage(data, query, positionField) {
  const items = data.items, limit = query.limit ?? 20;
  if (!Array.isArray(items) || items.length > limit) return false;
  if (data.total === 0) return items.length === 0 && data.next_cursor === null;
  if (items.length === 0) return false;
  const first = items[0]?.[positionField];
  if (!Number.isSafeInteger(first) || !query.cursor && first !== 1
    || !items.every((item, index) => item?.[positionField] === first + index)) return false;
  const last = first + items.length - 1;
  return data.next_cursor === null ? last === data.total : last < data.total && items.length === limit;
}

/**
 * AWR-OBS-002 shared read attribution: one semantics for the generic read
 * route and the coordination detail route. Enveloped reads must belong to
 * the requested work/workstream/scope; navigation reads use their own
 * response contract. No read may grant execution. strictWorkstream
 * additionally pins the response workstream (coordination detail selects one).
 */
function readAttributionError(query, result, { strictWorkstream, project, expectedProjectId = null, demoFuture = false } = {}) {
  // The catalog page has no scope/snapshot/object attribution envelope.
  // Its project and identity are bound by the forwarded request path and
  // cookie session; the service filters visible streams and binds cursors to
  // that authority and snapshot. Do not invent missing freshness metadata.
  if (query.op === 'workstreams.list') {
    if (!validWorkstreamList(result) || result.items.length > (query.limit ?? 50)) {
      return { code: 'BadGateway', message: 'Invalid Team read response' };
    }
    if (result.execution_authorized === true) {
      return { code: 'BadGateway', message: 'A Team read response never authorizes execution' };
    }
    return null;
  }
  // work.next is an identity-scoped navigation read: the real upstream
  // response carries only { data, project_revision, protocol_version } — no
  // scope/snapshot attribution envelope exists for it (verified against a
  // live Team service). The standard envelope check therefore does not
  // apply, and nothing is fabricated for it either; its authoritative
  // freshness plane stays not_measured (readFreshness requires the full
  // triple), never a borrowed clock. The response must still be well formed
  // and must never grant execution.
  if (query.op === 'audit.history' || query.op === 'audit.export' || query.op === 'audit.count') {
    if (result && result.execution_authorized === true) {
      return { code: 'BadGateway', message: 'A Team read response never authorizes execution' };
    }
    if (!validOpsAuditResponse(result, query.op)) {
      return { code: 'BadGateway', message: 'Invalid Team read response' };
    }
    return null;
  }
  if (query.op === 'work.inbox') {
    return validInboxPage(result, query.cursor, query.limit)
      ? null : { code: 'BadGateway', message: 'Invalid current coordination page' };
  }
  if (query.op === 'work.next') {
    if (!result || result.protocol_version !== 1) {
      return { code: 'BadGateway', message: 'Invalid Team read response' };
    }
    const data = result.data;
    if (!data || typeof data !== 'object' || Array.isArray(data)) {
      return { code: 'BadGateway', message: 'Invalid Team read response' };
    }
    if (data.execution_authorized === true) {
      return { code: 'BadGateway', message: 'A Team read response never authorizes execution' };
    }
    return null;
  }
  if (query.op === 'audit.development' || query.op === 'audit.requests') {
    if (!result || (result.protocol_version !== undefined && result.protocol_version !== 1)) {
      return { code: 'BadGateway', message: 'Invalid Team read response' };
    }
    const data = result.data;
    if (!data || typeof data !== 'object' || Array.isArray(data) || !Array.isArray(data.items)) {
      return { code: 'BadGateway', message: 'Invalid Team read response' };
    }
    if (result.execution_authorized === true || data.execution_authorized === true) {
      return { code: 'BadGateway', message: 'A Team read response never authorizes execution' };
    }
    return null;
  }
  if (!result || result.protocol_version !== 1 || result.scope_id !== 'main'
    || !['source_snapshot_id', 'project_revision', 'coordinator_epoch']
      .every((k) => typeof result[k] === 'string' && result[k])
    || !/^\d+$/.test(result.project_revision)) {
    return { code: 'BadGateway', message: 'Invalid Team read response' };
  }
  const data = result.data;
  if (!data || typeof data !== 'object' || Array.isArray(data)) {
    return { code: 'BadGateway', message: 'Invalid Team read response' };
  }
  if (!demoFuture && ['goals.list', 'goal.inspect'].includes(query.op) && (
    Buffer.byteLength(JSON.stringify(result), 'utf8') > (query.max_context_bytes ?? 262144)
    || result.selection_basis !== (query.workstream_id ? 'explicit' : 'project')
    || query.workstream_id && (result.workstream_id !== query.workstream_id
      || typeof result.authority_version !== 'string' || !/^[1-9]\d*$/.test(result.authority_version))
    || !query.workstream_id && ('workstream_id' in result || 'authority_version' in result)
    || (query.op === 'goals.list' ? data.items.length : data.goal.tasks.length) > (query.limit ?? 20)
    || data.next_cursor !== null && ((query.op === 'goals.list' ? data.items.length : data.goal.tasks.length) !== (query.limit ?? 20)
      || data.total <= (query.op === 'goals.list' ? data.items.length : data.goal.tasks.length))
    || !query.cursor && data.next_cursor === null && data.total !== (query.op === 'goals.list' ? data.items.length : data.goal.tasks.length)
    || query.op === 'goal.inspect' && data.goal.goal_id !== query.goal_id)) {
    return { code: 'BadGateway', message: 'Goals are not attributable to the requested scope' };
  }
  if (query.op === 'sources.inspect' && (
    !validPageCoverage(data, query, 'source_position')
    || ((query.work_id || query.workstream_id) && (!isBoundedId(result.workstream_id)
      || typeof result.authority_version !== 'string' || !/^\d+$/.test(result.authority_version)))
    || query.workstream_id && result.workstream_id !== query.workstream_id
    || !query.work_id && data.work_id !== null
    || data.collection?.scope !== (query.work_id ? 'work' : 'authorized_workstreams'))) {
    return { code: 'BadGateway', message: 'Source observations are not attributable to the requested scope' };
  }
  if (query.op === 'documents.list' && (
    !validPageCoverage(data, query, 'document_position')
    || ((query.work_id || query.workstream_id) && (!isBoundedId(result.workstream_id)
      || typeof result.authority_version !== 'string' || !/^[1-9]\d*$/.test(result.authority_version)))
    || query.workstream_id && result.workstream_id !== query.workstream_id
    || data.work_id !== (query.work_id ?? null)
    || (query.work_id ? data.scope !== 'work' : !['authorized_workstreams', 'authorized_works'].includes(data.scope))
    || query.work_id && data.items.some((item) => item.content_work_id && item.content_work_id !== query.work_id))) {
    return { code: 'BadGateway', message: 'Documents are not attributable to the requested scope' };
  }
  if (query.op === 'document.history' && (
    data.path !== query.source_path
    || data.work_id !== (query.work_id ?? null)
    || result.selection_basis !== (query.work_id ? 'work' : 'project')
    || (query.work_id && (!isBoundedId(result.workstream_id)
      || typeof result.authority_version !== 'string' || !/^[1-9]\d*$/.test(result.authority_version))))) {
    return { code: 'BadGateway', message: 'Document history is not attributable to the requested scope' };
  }
  if (query.op === 'handoff.inspect') {
    const handoff = data.handoff;
    // The service and the demonstration fixture use different field names.
    // If both are present, neither may identify a different record.
    const ids = [handoff?.id, handoff?.handoff_id].filter((id) => id !== undefined);
    const works = [handoff?.work_item_id, handoff?.work_id].filter((id) => id !== undefined);
    if (!ids.length || !works.length || ids.some((id) => id !== query.handoff_id)
      || (query.work_id != null && works.some((id) => id !== query.work_id))) {
      return { code: 'BadGateway', message: 'Handoff does not match the requested record' };
    }
  }
  if (query.op === 'decisions.list' && (
    data.items.length > (query.limit ?? 20)
    || data.next_cursor !== null && data.items.length !== (query.limit ?? 20)
    || data.work_id !== (query.work_id ?? null) || data.decision_id !== (query.decision_id ?? null)
    || data.decision_state !== (query.decision_state ?? 'open')
    || result.selection_basis !== (query.work_id ? 'work' : query.workstream_id ? 'explicit' : 'project')
    || (query.work_id || query.workstream_id) && (!isBoundedId(result.workstream_id)
      || typeof result.authority_version !== 'string' || !/^[1-9]\d*$/.test(result.authority_version))
    || new Set(data.items.map((item) => item.decision_id)).size !== data.items.length
    || data.items.some((item, index) => query.work_id && item.work_id !== query.work_id
      || (query.work_id || query.workstream_id) && item.workstream_id !== result.workstream_id
      || query.decision_id && item.decision_id !== query.decision_id
      || data.decision_state !== 'all' && item.state !== data.decision_state
      || index > 0 && data.items[index - 1].decision_id <= item.decision_id))) {
    return { code: 'BadGateway', message: 'Questions are not attributable to the requested scope' };
  }
  if (['review.queue', 'team.reviewers'].includes(query.op) && (
    data.items.length > (query.limit ?? 20)
    || data.next_cursor !== null && data.items.length !== (query.limit ?? 20)
    || data.work_id !== (query.work_id ?? null)
    || (query.workstream_id ? data.workstream_id !== query.workstream_id
      : query.work_id ? !isBoundedId(data.workstream_id) : data.workstream_id !== null)
    || data.recipient_person_id !== (query.recipient_person_id ?? null)
    || query.op === 'review.queue' && data.items.some((item) =>
      query.work_id && item.work_id !== query.work_id
      || query.recipient_person_id && item.requested_reviewer.kind === 'member'
        && item.requested_reviewer.person_id !== query.recipient_person_id))) {
    return { code: 'BadGateway', message: 'Review queue is not attributable to the requested scope' };
  }
  if (query.op === 'review.rounds' && (!validPageCoverage(data, query, 'round_position')
    || !isBoundedId(result.workstream_id) || typeof result.authority_version !== 'string'
    || !/^\d+$/.test(result.authority_version))) {
    return { code: 'BadGateway', message: 'Review history is not attributable to the requested scope' };
  }
  if (query.op === 'handoff.list' && (!validPageCoverage(data, query, 'handoff_position')
    || data.work_id !== (query.work_id ?? null) || data.recipient_person_id !== (query.recipient_person_id ?? null)
    || data.handoff_state !== (query.handoff_state ?? 'pending')
    || (query.work_id || query.workstream_id) && (!isBoundedId(result.workstream_id)
      || typeof result.authority_version !== 'string' || !/^\d+$/.test(result.authority_version))
    || query.work_id && data.items.some((item) => item.work_id !== query.work_id)
    || query.recipient_person_id && data.items.some((item) => item.to_person_id !== query.recipient_person_id))) {
    return { code: 'BadGateway', message: 'Handoff observations are not attributable to the requested scope' };
  }
  if (query.op === 'dependencies.list' && (!validPageCoverage(data, query, 'dependency_position')
    || !query.work_id && data.work_id !== null
    || (query.work_id || query.workstream_id) && (!isBoundedId(result.workstream_id)
      || typeof result.authority_version !== 'string' || !/^[1-9]\d*$/.test(result.authority_version))
    || query.work_id && data.items.some((item) => item.work_id !== query.work_id))) {
    return { code: 'BadGateway', message: 'Dependency observations are not attributable to the requested scope' };
  }
  if (!demoFuture && query.op === 'lessons.list' && (
    result.selection_basis !== 'work'
    || !isBoundedId(result.workstream_id)
    || typeof result.authority_version !== 'string' || !/^[1-9]\d*$/.test(result.authority_version)
    || data.work_id !== query.work_id
    || data.use_for_personnel_evaluation !== false
    || data.items.length > (query.limit ?? 20)
    || data.next_cursor !== null && (data.items.length !== (query.limit ?? 20) || data.next_cursor === query.cursor)
    || data.items.some((item) => item.work_id !== query.work_id))) {
    return { code: 'BadGateway', message: 'Lessons are not attributable to the requested work' };
  }
  const projectMatches = (value) => project == null
    || value === project
    || (typeof expectedProjectId === 'string' && expectedProjectId.length > 0 && value === expectedProjectId);
  if (query.op === 'updates.list' && (
    !projectMatches(data.project_id)
    || data.items.length > (query.limit ?? 20)
    || data.next_cursor !== null && (data.items.length !== (query.limit ?? 20) || data.next_cursor === query.cursor))) {
    return { code: 'BadGateway', message: 'Period updates are not attributable to the requested project or page' };
  }
  if (query.op === 'update.inspect' && !projectMatches(data.project_id)) {
    return { code: 'BadGateway', message: 'Period update is not attributable to the requested project' };
  }
  if (data.execution_authorized === true) {
    return { code: 'BadGateway', message: 'A Team read response never authorizes execution' };
  }
  if (strictWorkstream && result.workstream_id !== query.workstream_id) {
    return { code: 'BadGateway', message: 'Invalid coordination detail response' };
  }
  if (!strictWorkstream && result.workstream_id != null && query.workstream_id != null
    && result.workstream_id !== query.workstream_id) {
    return { code: 'BadGateway', message: 'Team read response is not for the requested workstream' };
  }
  // Single-object reads must echo the identity their query named; omission
  // cannot be attributed and is refused, not skipped (AWR-OBS-002).
  for (const echo of READ_ECHOES[query.op] || []) {
    if (query[echo.selector] == null) continue;
    let seen = data;
    for (const key of echo.path) {
      seen = seen && typeof seen === 'object' ? seen[key] : undefined;
    }
    if (seen !== query[echo.selector]) {
      return { code: 'BadGateway', message: 'Team read response is not for the requested object' };
    }
  }
  // For every other op a present but mismatched work identity still refuses.
  if (query.work_id != null
    && [data.work_id, data.review && data.review.work_id].some((id) => id != null && id !== query.work_id)) {
    return { code: 'BadGateway', message: 'Team read response is not for the requested work' };
  }
  return null;
}

/**
 * AWR-OBS-002 unified freshness envelope. Three clocks are presented
 * separately and never substitute for each other; each plane is exactly one
 * of measured | stale | failed | not_measured (observation-contract.js):
 * - report_received: when the caller's report was received (progress fields).
 *   Stale is the service's own declaration (progress.stale, computed against
 *   the stale_after_ms the response declares in its reporting block); the
 *   bridge applies that declared bound when the flag is absent. The declared
 *   report_order_basis is surfaced unchanged.
 * - authoritative: the service's own measurement (envelope revision, source
 *   snapshot, coordinator epoch, and the query/observation time when known).
 *   The service declares no bound for it (reporting.stale_after_ms is the
 *   report clock's bound, never this one's), so the bridge always applies
 *   its own declared OBSERVATION_STALE_AFTER_MS — reported next to the
 *   measurement.
 * - page_read: when this bridge read the page (always measured here).
 * A plane that was not measured says not_measured instead of borrowing
 * another clock's value; a plane whose measurement failed says failed with
 * the error code (see failedFreshness) instead of vanishing with the error.
 */
function readFreshness(result, readAtMs, { asOfClock = null } = {}) {
  const data = result && result.data && typeof result.data === 'object' && !Array.isArray(result.data)
    ? result.data : null;
  const reporting = (data && (data.reporting || (data.observation && data.observation.reporting))) || null;
  const declaredBound = reporting && Number.isFinite(reporting.stale_after_ms) ? reporting.stale_after_ms : null;
  const observation = data?.observation ?? data;
  const displayed = forDisplay(observation, data?.runtime);
  const progress = displayed && Object.hasOwn(displayed, 'progress') ? displayed.progress : data?.progress;
  const report_received = progress
    && (Number.isFinite(progress.reported_at_unix_ms) || typeof progress.recorded_project_revision === 'string')
    ? {
      ...resolveCurrency({
        serviceStale: progress.stale === true,
        atUnixMs: Number.isFinite(progress.reported_at_unix_ms) ? progress.reported_at_unix_ms : null,
        readAtMs,
        staleAfterMs: declaredBound,
      }),
      ...(Number.isFinite(progress.reported_at_unix_ms) ? { at_unix_ms: progress.reported_at_unix_ms } : {}),
      ...(typeof progress.recorded_project_revision === 'string'
        ? { project_revision: progress.recorded_project_revision } : {}),
      ...(typeof progress.report_order_basis === 'string'
        ? { report_order_basis: progress.report_order_basis } : {}),
    }
    : { status: 'not_measured' };
  const revision = result && typeof result.project_revision === 'string' && /^\d+$/.test(result.project_revision)
    ? result.project_revision : null;
  const source = result && typeof result.source_snapshot_id === 'string' && result.source_snapshot_id
    ? result.source_snapshot_id : null;
  const epoch = result && typeof result.coordinator_epoch === 'string' && result.coordinator_epoch
    ? result.coordinator_epoch : null;
  const queried = asOfClock === 'read_at'
    ? readAtMs
    : asOfClock === 'as_of' && Number.isFinite(data && data.as_of && data.as_of.at_unix_ms)
      ? data.as_of.at_unix_ms
      : Number.isFinite(data && data.snapshot && data.snapshot.queried_at_unix_ms)
        ? data.snapshot.queried_at_unix_ms
        : Number.isFinite(data && data.observed_at_unix_ms) ? data.observed_at_unix_ms
          : Number.isFinite(data && data.observation && data.observation.observed_at_unix_ms)
            ? data.observation.observed_at_unix_ms : null;
  const authoritative = revision && source && epoch
    ? {
      ...resolveCurrency({
        serviceStale: false,
        atUnixMs: queried,
        readAtMs,
        staleAfterMs: OBSERVATION_STALE_AFTER_MS,
      }),
      project_revision: revision, source_snapshot_id: source, coordinator_epoch: epoch,
      ...(queried != null ? { at_unix_ms: queried } : {}),
    }
    : { status: 'not_measured' };
  return { report_received, authoritative, page_read: { status: 'measured', at_unix_ms: readAtMs } };
}

/** The clocks of a read that failed after it was attempted. */
function failedFreshness(errorCode, readAtMs) {
  return {
    report_received: { status: 'failed', error_code: errorCode },
    authoritative: { status: 'failed', error_code: errorCode },
    page_read: { status: 'measured', at_unix_ms: readAtMs },
  };
}

/** The clocks of a request that was refused before any read was attempted. */
function unmeasuredFreshness(readAtMs) {
  return {
    report_received: { status: 'not_measured' },
    authoritative: { status: 'not_measured' },
    page_read: { status: 'measured', at_unix_ms: readAtMs },
  };
}

/** A composition never carries a caller report; its failure is authoritative-side. */
function compositionFailedFreshness(errorCode, readAtMs) {
  return {
    report_received: { status: 'not_measured' },
    authoritative: { status: 'failed', error_code: errorCode },
    page_read: { status: 'measured', at_unix_ms: readAtMs },
  };
}

/**
 * A single visible tab can poll every five seconds. One composition may use at
 * most 48 non-session reads; with twelve revocation checks that leaves a hard
 * ceiling of 60 upstream calls per minute, including pagination and failures.
 */
const OVERVIEW_MODEL_READ_BUDGET = 48;
const OVERVIEW_MODEL_READ_CONCURRENCY = 8;
const OVERVIEW_MODEL_STALLED_AFTER_DAYS = 3;

function hasField(value, field) {
  return value != null && typeof value === 'object' && !Array.isArray(value)
    && Object.hasOwn(value, field) && value[field] !== undefined;
}

function copyOverviewField(target, targetField, source, sourceField = targetField) {
  if (hasField(source, sourceField)) target[targetField] = source[sourceField];
}

/** The viewer comes only from capabilities; actor ids and fixture data are not fallbacks. */
function overviewViewerMe(identity, projectId) {
  if (typeof identity?.person_id !== 'string' || identity.person_id.length === 0) return null;
  return { personId: identity.person_id, projectId };
}

function isHistoricalWork(item) {
  return [item?.definition_state, item?.summary?.runtime?.value, item?.status]
    .some((state) => ['archived', 'retired', 'cancelled', 'canceled'].includes(state));
}

// A withheld owner must not be reconstructed by joining a residual id to the directory.
function workListSummary(item) {
  const grouped = item?.key ? item.observation_summary : null;
  const summary = item?.summary?.version === 1 ? item.summary : grouped;
  if (summary?.version !== 1) return null;
  const owner = summary.owner;
  if (grouped && item.summary) {
    const other = grouped.owner;
    if (item.summary.version !== 1 || grouped.version !== 1 || owner?.reason !== other?.reason
      || owner?.value?.person_id !== other?.value?.person_id
      || owner?.value?.display_name !== other?.value?.display_name) {
      const denied = [owner, other].some((field) => field?.reason === 'permission_restricted');
      return { ...summary, owner: { value: null, reason: denied ? 'permission_restricted' : null, as_of_unix_ms: null } };
    }
  }
  if (owner?.value == null) return summary;
  const personId = owner.value.person_id;
  if (owner.reason == null && isBoundedId(personId) && personId.trim()) return summary;
  // A contradictory value is not evidence of an unassignment or a missing record.
  const reason = ['unassigned', 'not_recorded'].includes(owner.reason) ? null : owner.reason;
  return { ...summary, owner: { ...owner, value: null, reason } };
}

function overviewHistoricalWorkFromList(item, workstreamId) {
  const summary = workListSummary(item);
  const ownerValue = summary?.owner?.value;
  const runtimeState = typeof summary?.runtime?.value === 'string'
    ? summary.runtime.value
    : (typeof item?.status === 'string' ? item.status : null);
  const definitionState = typeof item?.definition_state === 'string' ? item.definition_state : null;
  const status = definitionState && ['archived', 'retired', 'cancelled', 'canceled'].includes(definitionState)
    ? definitionState
    : (runtimeState ?? definitionState ?? 'archived');
  return {
    id: String(item?.work_id ?? item?.id ?? item?.external_key ?? ''),
    title: typeof item?.title === 'string' && item.title.trim() ? item.title.trim() : null,
    workstreamId: typeof workstreamId === 'string' && workstreamId.length > 0 ? workstreamId : null,
    definitionState,
    runtimeState,
    status,
    ownerPersonId: typeof ownerValue?.person_id === 'string' ? ownerValue.person_id : null,
    ownerName: typeof ownerValue?.display_name === 'string' && ownerValue.display_name.trim()
      ? ownerValue.display_name.trim()
      : (!summary && typeof item?.owner_person === 'string' && item.owner_person.trim() ? item.owner_person.trim() : null),
  };
}

// A report can be submitted by a coordinator while the developer still holds the work.
function listedExecutor(summary) {
  const execution = summary.execution;
  const name = execution?.value?.executor_agent_name;
  return execution?.reason == null && typeof name === 'string' && name.trim() ? name.trim() : null;
}

/** Map only facts carried by work.list; unknown is not a measured absence. */
function overviewTaskFromList(item, project, workstreamId, namedMembers) {
  const task = {};
  copyOverviewField(task, 'id', item, 'work_id');
  copyOverviewField(task, 'title', item);
  task.projectId = project;
  copyOverviewField(task, 'definitionState', item, 'definition_state');
  const health = item?.execution_health;
  if (health && typeof health.state === 'string' && typeof health.needs_attention === 'boolean'
    && typeof health.wait_review_due === 'boolean') {
    task.executionHealth = {
      state: health.state, reason: health.reason, needs_attention: health.needs_attention, wait_review_due: health.wait_review_due,
      wait_since_unix_ms: Number.isSafeInteger(health.wait_since_unix_ms) ? health.wait_since_unix_ms : null,
    };
    task.workstreamId = workstreamId;
    copyOverviewField(task, 'contractHash', item, 'contract_hash');
  }
  const summary = workListSummary(item);
  if (!summary) return task;

  const owner = summary.owner;
  if (hasField(owner, 'value')) {
    if (owner.value != null && typeof owner.value === 'object') {
      copyOverviewField(task, 'ownerPersonId', owner.value, 'person_id');
      const name = typeof owner.value.display_name === 'string' ? owner.value.display_name.trim() : '';
      if (isBoundedId(task.id) && name && name !== task.ownerPersonId && !namedMembers?.has(task.ownerPersonId)) {
        task.ownerLabel = { id: task.ownerPersonId, displayName: name };
      }
    } else if (owner.value === null && owner.reason === 'unassigned') {
      task.ownerPersonId = null;
    }
  }
  const report = asObject(summary.report);
  const phase = asObject(summary.phase);
  if (hasField(report, 'value') && (report.reason == null || report.value === null)) {
    if (report.value === null) {
      task.report = null;
    } else if (report.value != null && typeof report.value === 'object') {
      task.report = {};
      if (report.value.contract_matches_current === true) {
        copyOverviewField(task, 'phase', phase, 'value');
        copyOverviewField(task, 'reporterName', asObject(report.value.origin), 'actor_name');
        if (report.value.stale === true) task.report.stale = true;
        if (typeof phase.value === 'string') task.report.completed = phase.value === 'delivered';
        const next = summary.next_action?.value;
        if (typeof next === 'string' && next.trim()) task.report.nextAction = next;
      }
      // work.list stamps the report field at receipt. Runtime and execution
      // are stamped when queried and cannot replace this clock.
      if (Number.isSafeInteger(report.as_of_unix_ms) && report.as_of_unix_ms >= 0) {
        task.report.reportedAtUnixMs = report.as_of_unix_ms;
      }
    }
  }
  const runtime = asObject(summary.runtime);
  if (hasField(runtime, 'value')) {
    task.runtimeState = runtime.value;
    if (typeof runtime.value === 'string') {
      task.started = !['planned', 'draft', 'cancelled', 'ready', 'pending', 'unclaimed'].includes(runtime.value);
    } else if (runtime.value === null && runtime.reason === 'no_runtime') task.started = false;
  }
  const execution = asObject(summary.execution);
  if (hasField(execution, 'value')) {
    if (execution.value === null && execution.reason === 'no_session') task.agentActive = false;
    else if (execution.reason == null && execution.value != null && typeof execution.value === 'object') {
      const executor = listedExecutor(summary);
      if (executor) task.agentName = executor;
      // Older services report session activity without identifying an executor.
      const legacy = !hasField(execution.value, 'session_matches_executor') && !executor;
      if (legacy || execution.value.session_matches_executor === true) {
        copyOverviewField(task, 'lastCheckpointAtUnixMs', execution.value, 'last_checkpoint_at_unix_ms');
        if (execution.value.session_state === 'active') task.agentActive = true;
        else if (execution.value.session_state === 'ended') task.agentActive = false;
      }
    }
  }
  const outcome = asObject(summary.outcome);
  if (outcome?.reason == null && hasField(outcome, 'value') && outcome.value != null && typeof outcome.value === 'object'
    && hasField(outcome.value, 'integration')) {
    const integration = outcome.value.integration;
    if (integration === null) task.integrated = null;
    else if (integration != null && typeof integration === 'object' && integration.current_binding === true
      && typeof integration.state === 'string') {
      task.integrated = integration.state === 'confirmed';
      // A reported blocker can replace the blocker summary, but not this decision.
      if (integration.state === 'rejected') task.integrationRejected = true;
    }
  }
  const completion = asObject(summary.completion);
  if (hasField(completion, 'value') && completion.value != null && typeof completion.value === 'object') {
    const receipt = completion.value;
    if (receipt.independence_kind === 'simulated_member_independent') {
      // Preserve the recorded outcome without exposing the receipt or granting verification.
      if (runtime.value === 'completed' && runtime.reason == null && completion.reason == null
        && receipt.independently_verified === true && receipt.personal_verified !== true
        && isBoundedId(receipt.receipt_id) && receipt.receipt_id.trim()
        && Number.isSafeInteger(receipt.accepted_at_unix_ms) && receipt.accepted_at_unix_ms >= 0
        && Number.isSafeInteger(completion.as_of_unix_ms) && receipt.accepted_at_unix_ms <= completion.as_of_unix_ms) {
        task.simulatedCompletion = true;
      }
    } else if (receipt.independently_verified === true) {
      task.completionVerified = true;
      if (Number.isSafeInteger(completion.value.accepted_at_unix_ms) && completion.value.accepted_at_unix_ms >= 0) {
        task.verifiedAtUnixMs = completion.value.accepted_at_unix_ms;
      }
    } else if (completion.value.personal_verified === true) {
      task.personalVerified = true;
      if (Number.isSafeInteger(completion.value.accepted_at_unix_ms) && completion.value.accepted_at_unix_ms >= 0) {
        task.verifiedAtUnixMs = completion.value.accepted_at_unix_ms;
      }
    }
  }
  const externalWait = asObject(summary.external_wait);
  if (hasField(externalWait, 'value')) {
    if ((runtime.reason == null && runtime.value === 'completed')
      || (externalWait.value === null && externalWait.reason === 'none')) {
      task.externalWait = null;
    } else if (externalWait.reason == null && externalWait.value != null
      && typeof externalWait.value === 'object' && externalWait.value.stale !== true) {
      const waitObj = {};
      copyOverviewField(waitObj, 'party', externalWait.value);
      copyOverviewField(waitObj, 'what', externalWait.value);
      copyOverviewField(waitObj, 'sinceUnixMs', externalWait.value, 'since_unix_ms');
      task.externalWait = waitObj;
    }
  }
  const acceptanceCount = asObject(summary.acceptance_count);
  if (hasField(acceptanceCount, 'value') && Number.isSafeInteger(acceptanceCount.value) && acceptanceCount.value >= 0) {
    // Criterion counts establish scope only. Evidence requires a snapshot.
    task.acceptanceCount = acceptanceCount.value;
    if (acceptanceCount.value === 0) task.acceptance = [];
  }
  return task;
}

function overviewDependencyFromList(item) {
  const dependency = { id: JSON.stringify([item.work_id, item.provider_work_id]) };
  copyOverviewField(dependency, 'what', item, 'provider_title');
  copyOverviewField(dependency, 'consumerTaskId', item, 'work_id');
  copyOverviewField(dependency, 'providerTaskId', item, 'provider_work_id');
  if (typeof item?.validity === 'string') dependency.satisfied = item.validity === 'valid';
  return dependency;
}

function overviewDecisionFromList(item) {
  const decision = {};
  copyOverviewField(decision, 'id', item, 'decision_id');
  copyOverviewField(decision, 'taskId', item, 'work_id');
  copyOverviewField(decision, 'state', item);
  copyOverviewField(decision, 'current', item, 'baseline_matches_current');
  copyOverviewField(decision, 'question', item);
  copyOverviewField(decision, 'impact', item);
  copyOverviewField(decision, 'allowedResponderIds', item, 'allowed_responder_person_ids');
  copyOverviewField(decision, 'createdAtUnixMs', item, 'created_at_unix_ms');
  return decision;
}

function overviewReviewFromList(item, taskId) {
  const round = { taskId };
  copyOverviewField(round, 'id', item, 'round_id');
  copyOverviewField(round, 'roundIndex', item, 'round_index');
  // Restricted placeholders retain their position, not invented null facts.
  if (item?.readable !== true) return round;
  copyOverviewField(round, 'state', item);
  round.current = item.contract_matches_current === true && item.current_candidate !== false;
  // A workspace report has no selected repository version. Preserve the
  // approved bundle only when the read explicitly confirms its binding.
  if (round.current && item.current_candidate === true && item.state === 'approved' && item.decision === 'approve') {
    round.approvedBinding = { contractHash: item.contract_hash, bundleHash: item.bundle_hash };
  }
  copyOverviewField(round, 'reviewerRole', item, 'reviewer_role');
  if (item.reviewer_role === 'independent_reviewer') round.independent = true;
  else if (item.reviewer_role === 'author_reviewer') round.independent = false;
  else if (item.reviewer_role === null) round.independent = null;
  copyOverviewField(round, 'reviewerPersonId', item, 'reviewer_person_id');
  copyOverviewField(round, 'reviewerActorId', item, 'reviewer_actor_id');
  copyOverviewField(round, 'openedAtUnixMs', item, 'opened_at_unix_ms');
  copyOverviewField(round, 'decidedAtUnixMs', item, 'decided_at_unix_ms');
  return round;
}

function overviewReviewKnownEmpty(item) {
  const runtime = item?.summary?.runtime;
  return runtime?.value === null && runtime.reason === 'no_runtime';
}

function overviewReviewReadPriority(item) {
  const summary = item?.summary;
  const phase = summary?.phase?.value;
  if (phase === 'delivered') return 0;
  const integration = summary?.outcome?.value?.integration;
  if (integration != null || phase === 'ready_for_review') return 1;
  if (summary?.report?.value != null) return 2;
  // A claimed but quiet work is the least informative tail. Only the explicit
  // no_runtime reason skips a read; other missing runtime facts stay queued.
  return 3;
}

function overviewHandoffFromList(item) {
  const handoff = {};
  copyOverviewField(handoff, 'id', item, 'handoff_id');
  copyOverviewField(handoff, 'taskId', item, 'work_id');
  copyOverviewField(handoff, 'kind', item);
  copyOverviewField(handoff, 'status', item);
  copyOverviewField(handoff, 'pending', item);
  copyOverviewField(handoff, 'fromPersonId', item, 'from_person_id');
  copyOverviewField(handoff, 'toPersonId', item, 'to_person_id');
  copyOverviewField(handoff, 'updatedAtUnixMs', item, 'updated_at_unix_ms');
  return handoff;
}

function overviewMemberFromDirectory(item) {
  const member = {};
  copyOverviewField(member, 'personId', item?.member_ref, 'person_id');
  copyOverviewField(member, 'displayName', item, 'display_name');
  // Today's service has departments as its smallest organizational unit; AWR-PPD-052
  // adds smaller groups later. Multiple department memberships stay unknown.
  if (Array.isArray(item?.department_ids) && item.department_ids.length === 1) {
    member.groupId = item.department_ids[0];
  }
  return member;
}

function overviewActivityFromAudit(item) {
  const activity = {};
  copyOverviewField(activity, 'id', item);
  copyOverviewField(activity, 'taskId', item, 'work_id');
  copyOverviewField(activity, 'action', item);
  copyOverviewField(activity, 'actorId', item, 'actor_id');
  copyOverviewField(activity, 'atUnixMs', item, 'created_at_unix_ms');
  return activity;
}

/** Build the canonical ReadSlice and its precise, machine-readable gap list together. */
function overviewReadSlice(items, reads, additionalGaps = []) {
  const gaps = reads.filter((read) => read.error || read.truncated || read.restricted || read.incomplete)
    .map((read) => ({
      op: read.op,
      ...(read.work_id ? { work_id: read.work_id } : {}),
      ...(read.workstream_id ? { workstream_id: read.workstream_id } : {}),
      ...(read.error ? { reason: 'read-failed', error_code: read.error.code } : read.restricted
        ? { reason: 'permission-restricted' } : read.truncated
          ? { reason: 'truncated', next_cursor: read.next_cursor ?? null } : { reason: 'incomplete' }),
    })).concat(additionalGaps);
  const reason = gaps.some((gap) => gap.reason === 'permission-restricted') ? 'permission-restricted'
    : gaps.some((gap) => gap.reason === 'read-failed') ? 'read-failed'
      : gaps.some((gap) => gap.reason === 'truncated') ? 'truncated'
        : gaps.length ? 'incomplete' : null;
  const slice = reason === null ? { coverage: 'complete', items }
    : items.length ? { coverage: 'partial', items, reason }
      : { coverage: 'unread', reason };
  const knownEmpty = reads.filter((read) => read.known_empty_reason).map((read) => ({
    op: read.op, work_id: read.work_id, workstream_id: read.workstream_id, reason: read.known_empty_reason,
  }));
  return { slice, detail: { status: slice.coverage, ...(reason ? { reason } : {}), missing: gaps,
    ...(knownEmpty.length ? { known_empty: knownEmpty } : {}) } };
}

function overviewModelWithCurrency(value, readAtMs) {
  const authoritative = value?.freshness?.authoritative;
  if (!['measured', 'stale'].includes(authoritative?.status)) return value;
  return {
    ...value,
    freshness: {
      ...value.freshness,
      authoritative: {
        ...authoritative,
        ...resolveCurrency({
          atUnixMs: Number.isFinite(authoritative.at_unix_ms) ? authoritative.at_unix_ms : null,
          readAtMs,
          staleAfterMs: OBSERVATION_STALE_AFTER_MS,
        }),
      },
    },
  };
}

async function mapOverviewReads(items, concurrency, read) {
  const results = new Array(items.length);
  let next = 0;
  await Promise.all(Array.from({ length: Math.min(concurrency, items.length) }, async () => {
    while (next < items.length) {
      const index = next;
      next += 1;
      results[index] = await read(items[index], index);
    }
  }));
  return results;
}

/** Auth/permission failures clear restricted content; they never retain it. */
const READ_AUTH_FAILURES = new Set(['Unauthenticated', 'SessionExpired', 'Forbidden']);

function inboxSelector(query) {
  if (!query || Array.isArray(query) || query.protocol_version !== 1 || !INBOX_READ_OPS.has(query.op)) return false;
  const extra = query.op === 'review.inspect' ? 'review_round_id'
    : query.op === 'delivery.integration.inspect' ? 'request_id' : null;
  const keys = ['protocol_version', 'op', 'work_id', 'workstream_id', ...(extra ? [extra] : [])];
  return Object.keys(query).length === keys.length && keys.every(key => key in query)
    && ['work_id', 'workstream_id', ...(extra ? [extra] : [])]
      .every(key => typeof query[key] === 'string' && query[key].length > 0
        && query[key].length <= 128 && !/[\x00-\x1f\x7f]/.test(query[key]));
}

function validInboxPage(reply, cursor, limit = INBOX_PAGE_SIZE) {
  const data = reply?.data;
  return reply?.protocol_version === 1 && reply.scope_id === 'main' && reply.execution_authorized !== true
    && ['source_snapshot_id', 'project_revision', 'coordinator_epoch'].every(k => typeof reply[k] === 'string' && reply[k])
    && /^\d+$/.test(reply.project_revision)
    && typeof data?.identity?.actor_id === 'string' && data.identity.actor_id
    && typeof data.identity.client_id === 'string' && data.identity.client_id
    && data.state_basis === 'current_persistent_facts' && data.deduplicate_by === 'item_key'
    && data.refresh_from_first_page_on_change === true && data.execution_authorized === false
    && Array.isArray(data.items) && data.items.length <= limit
    && (data.next_cursor === null || isBoundedCursor(data.next_cursor) && data.next_cursor !== cursor)
    && data.items.every(item => typeof item?.item_key === 'string' && item.item_key
      && typeof item.contract_hash === 'string' && item.contract_hash
      && typeof item.title === 'string' && [...item.title].length <= 160
      && typeof item.title_truncated === 'boolean' && inboxSelector(item.next_query)
      && item.next_query.work_id === item.work_id && item.next_query.workstream_id === item.workstream_id
      && item.guidance?.action?.op === item.next_query.op
      && inboxSelector(item.guidance.action.query)
      && Object.keys(item.next_query).every(k => item.guidance.action.query[k] === item.next_query[k])
      && (!('event_kind' in item) || isBoundedId(item.event_kind))
      && (item.event_kind === 'reassessment_required') === (item.next_query.op === 'work.admission')
      && typeof item.guidance.code === 'string' && typeof item.guidance.when === 'string'
      && Array.isArray(item.guidance.because) && item.guidance.because.every(v => typeof v === 'string')
      && typeof item.guidance.recheck_on === 'string');
}

const ACCEPTANCE_EVIDENCE_STATUSES = new Set([
  'supported', 'failed', 'waiting', 'no_bound_check', 'not_started',
]);
const ACCEPTANCE_EVIDENCE_REASONS_BY_STATUS = {
  supported: new Set(['bound_checks_passed_and_review_approved']),
  failed: new Set(['bound_check_failed', 'review_returned']),
  waiting: new Set([
    'awaiting_current_candidate',
    'facts_truncated',
    'awaiting_review_approval',
    'awaiting_bound_checks',
  ]),
  no_bound_check: new Set(['no_bound_check']),
  not_started: new Set(['work_not_started', 'work_inactive']),
};
const ACCEPTANCE_CHECK_OUTCOMES = new Set(['passed', 'failed', 'running', 'unknown', 'not_recorded']);

function isPlainObject(value) {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

const FIVE_FACT_IMPLEMENTED_STATUSES = new Set(['satisfied', 'reported_only', 'missing']);
const FIVE_FACT_VERIFIED_STATUSES = new Set(['satisfied', 'failed', 'revoked', 'stale', 'not_executed', 'missing']);
const FIVE_FACT_APPROVED_STATUSES = new Set(['satisfied', 'invalidated', 'simulated_only', 'missing']);
const FIVE_FACT_MERGED_STATUSES = new Set(['satisfied', 'not_applicable', 'pending', 'missing']);
const FIVE_FACT_RELEASED_STATUSES = new Set(['satisfied', 'not_applicable', 'pending', 'rolled_back', 'missing']);
const FIVE_FACT_TRUST_LEVELS = new Set(['adapter_observation', 'operator_recorded']);

function validFiveFacts(value, expectedWorkId = null, expectedContractHash = null) {
  if (!isPlainObject(value)) return false;
  if (value.work_id !== undefined) {
    if (!isBoundedId(value.work_id)) return false;
    if (expectedWorkId !== null && value.work_id !== expectedWorkId) return false;
  }
  if (value.contract_hash !== undefined) {
    if (typeof value.contract_hash !== 'string' || value.contract_hash.length === 0) return false;
    if (expectedContractHash !== null && value.contract_hash !== expectedContractHash) return false;
  }
  if (value.goal_closable !== undefined && typeof value.goal_closable !== 'boolean') return false;
  if (value.simulated_review_completion !== undefined
    && typeof value.simulated_review_completion !== 'boolean') return false;
  if (value.simulated_review_completion) {
    const required = value.required_completion_stages;
    const missing = value.missing_required_stages;
    if (!isBoundedId(value.work_id) || !value.contract_hash || !isBoundedId(value.approved?.round_id)
      || value.goal_closable !== false || value.post_delivery_risk?.has_risk !== false
      || !Array.isArray(missing) || missing.length !== 1 || missing[0] !== 'approved'
      || !Array.isArray(required) || !required.includes('approved')
      || !required.includes('implemented') || !required.includes('verified')
      || value.implemented?.status !== 'satisfied' || value.verified?.status !== 'satisfied'
      || value.approved?.status !== 'simulated_only'
      || value.approved.independence_kind !== 'simulated_member_independent'
      || value.approved.approval_basis !== 'simulated_member_independent_review'
      || value.merged?.status !== (required.includes('merged') ? 'satisfied' : 'not_applicable')
      || required.includes('released_or_delivered')
      || value.released_or_delivered?.status === 'rolled_back') return false;
  }
  const optionalStrings = (items) => items === undefined
    || (Array.isArray(items) && items.every((s) => typeof s === 'string' && s.length > 0));
  if (!optionalStrings(value.required_completion_stages) || !optionalStrings(value.missing_required_stages)
    || !optionalStrings(value.verified?.failed_checks) || !optionalStrings(value.verified?.missing_required_checks)
    || !optionalStrings(value.post_delivery_risk?.invalidated_review_round_ids)) return false;

  const checkStage = (obj, allowedStatuses) => {
    if (obj === undefined) return true;
    if (!isPlainObject(obj) || !allowedStatuses.has(obj.status)) return false;
    if (obj.trust_level !== undefined && obj.trust_level !== null && !FIVE_FACT_TRUST_LEVELS.has(obj.trust_level)) {
      return false;
    }
    if (obj.automatically_verified !== undefined && typeof obj.automatically_verified !== 'boolean') return false;
    if (obj.trust_level === 'operator_recorded' && obj.automatically_verified === true) return false;
    return true;
  };

  if (!checkStage(value.implemented, FIVE_FACT_IMPLEMENTED_STATUSES)) return false;
  if (!checkStage(value.verified, FIVE_FACT_VERIFIED_STATUSES)) return false;
  const runs = value.verified?.runs;
  if (runs !== undefined && (!Array.isArray(runs) || runs.some((run) =>
    !isPlainObject(run) || (run.summary_only !== undefined && typeof run.summary_only !== 'boolean')))) return false;
  if (!checkStage(value.approved, FIVE_FACT_APPROVED_STATUSES)) return false;
  if (!checkStage(value.merged, FIVE_FACT_MERGED_STATUSES)) return false;
  if (!checkStage(value.released_or_delivered, FIVE_FACT_RELEASED_STATUSES)) return false;

  if (value.released_or_delivered?.history !== undefined) {
    if (!Array.isArray(value.released_or_delivered.history)) return false;
    for (const item of value.released_or_delivered.history) {
      if (!isPlainObject(item) || !isBoundedId(item.release_id) || typeof item.release_version !== 'string') {
        return false;
      }
      if (item.trust_level !== undefined && !FIVE_FACT_TRUST_LEVELS.has(item.trust_level)) return false;
      if (typeof item.automatically_verified !== 'boolean') return false;
      if (item.trust_level === 'operator_recorded' && item.automatically_verified === true) return false;
    }
  }
  if (value.post_delivery_risk !== undefined) {
    if (!isPlainObject(value.post_delivery_risk) || typeof value.post_delivery_risk.has_risk !== 'boolean') {
      return false;
    }
  }
  return true;
}

function mapAcceptanceEvidence(value) {
  if (value === undefined) {
    return {
      status: 'not_provided',
      basis: 'upstream_omitted',
      candidate_digest: null,
      candidate_current: false,
      review_state: null,
      review_current_candidate: false,
      items: null,
    };
  }
  if (!isPlainObject(value)) return null;
  if ((value.candidate_digest !== null
      && (typeof value.candidate_digest !== 'string' || value.candidate_digest.length === 0))
    || typeof value.candidate_current !== 'boolean'
    || (value.review_state !== null
      && (typeof value.review_state !== 'string' || value.review_state.length === 0))
    || typeof value.review_current_candidate !== 'boolean') {
    return null;
  }
  if (value.status === 'not_provided') {
    if (value.items !== null
      || value.basis !== 'contract_examples_absent'
      || (value.facts_truncated !== undefined && typeof value.facts_truncated !== 'boolean')) {
      return null;
    }
    return {
      status: 'not_provided',
      basis: value.basis,
      candidate_digest: value.candidate_digest,
      candidate_current: value.candidate_current,
      review_state: value.review_state,
      review_current_candidate: value.review_current_candidate,
      items: null,
    };
  }
  if (value.status !== 'provided'
    || value.basis !== 'contract_examples_and_current_candidate'
    || typeof value.facts_truncated !== 'boolean'
    || !Array.isArray(value.items)) {
    return null;
  }
  const items = [];
  for (const raw of value.items) {
    if (!isPlainObject(raw)
      || typeof raw.criterion !== 'string' || raw.criterion.length === 0
      || !ACCEPTANCE_EVIDENCE_STATUSES.has(raw.status)
      || typeof raw.reason !== 'string'
      || !ACCEPTANCE_EVIDENCE_REASONS_BY_STATUS[raw.status].has(raw.reason)
      || !Array.isArray(raw.bound_checks)
      || !raw.bound_checks.every((c) => typeof c === 'string' && c.length > 0)
      || !Array.isArray(raw.checks)
      || !Number.isSafeInteger(raw.examples_count) || raw.examples_count < 0
      || !Number.isSafeInteger(raw.positive_examples) || raw.positive_examples < 0
      || !Number.isSafeInteger(raw.negative_examples) || raw.negative_examples < 0
      || raw.positive_examples + raw.negative_examples !== raw.examples_count) {
      return null;
    }
    const checks = [];
    for (const rawCheck of raw.checks) {
      if (!isPlainObject(rawCheck)
        || typeof rawCheck.check !== 'string' || rawCheck.check.length === 0
        || !ACCEPTANCE_CHECK_OUTCOMES.has(rawCheck.outcome)
        || (rawCheck.run_id !== null
          && (typeof rawCheck.run_id !== 'string' || rawCheck.run_id.length === 0))) {
        return null;
      }
      checks.push({ check: rawCheck.check, outcome: rawCheck.outcome, run_id: rawCheck.run_id });
    }
    items.push({
      criterion: raw.criterion,
      status: raw.status,
      reason: raw.reason,
      bound_checks: raw.bound_checks.slice(),
      checks,
      examples_count: raw.examples_count,
      positive_examples: raw.positive_examples,
      negative_examples: raw.negative_examples,
    });
  }
  return {
    status: 'provided',
    basis: value.basis,
    candidate_digest: value.candidate_digest,
    candidate_current: value.candidate_current,
    review_state: value.review_state,
    review_current_candidate: value.review_current_candidate,
    facts_truncated: value.facts_truncated,
    items,
  };
}

function asObject(body) {
  if (body == null) return {};
  if (typeof body === 'object') return body;
  try { return JSON.parse(body || '{}'); } catch { return null; }
}

function asPlainObject(value) {
  const parsed = asObject(value);
  return parsed && typeof parsed === 'object' && !Array.isArray(parsed) ? parsed : null;
}

const RAW_BEARER_PATTERN = /awr1\.[A-Za-z0-9_-]{1,128}\.[0-9a-fA-F]{64}/;
const FORBIDDEN_ACCESS_KEYS = new Set([
  'actor_id', 'actor', 'client_id', 'client', 'tenant_id', 'tenant', 'project_id',
  'secret', 'bearer', 'token', 'raw_credential', 'password', 'authorization',
]);
const ACCESS_ALLOWED_KEYS = {
  inspect: new Set(['protocol_version', 'subject_actor_id', 'subject_client_id', 'cursor', 'limit']),
  preview: new Set(['protocol_version', 'plan']),
  apply: new Set(['protocol_version', 'request_id', 'expected_state', 'expected_plan', 'plan']),
  outcome: new Set(['protocol_version', 'request_id']),
};

function containsForbiddenAccessMaterial(value, depth = 0) {
  if (depth > 16) return true;
  if (typeof value === 'string') return RAW_BEARER_PATTERN.test(value);
  if (Array.isArray(value)) {
    return value.some((item) => containsForbiddenAccessMaterial(item, depth + 1));
  }
  if (!value || typeof value !== 'object') return false;
  for (const [key, entry] of Object.entries(value)) {
    if (FORBIDDEN_ACCESS_KEYS.has(key)) return true;
    if (containsForbiddenAccessMaterial(entry, depth + 1)) return true;
  }
  return false;
}

function redactAccessPlan(plan) {
  if (!plan || typeof plan !== 'object' || Array.isArray(plan)) return plan;
  const copy = structuredClone(plan);
  if (copy.credential && typeof copy.credential === 'object' && !Array.isArray(copy.credential)) {
    delete copy.credential.secret_hash;
  }
  return copy;
}

function sha256Hex(value) {
  return crypto.createHash('sha256').update(String(value), 'utf8').digest('hex');
}

function parseAccessRequest(body, operation) {
  const allowedKeys = ACCESS_ALLOWED_KEYS[operation];
  if (!allowedKeys) {
    return { error: { code: 'InvalidInput', message: 'Invalid access operation' } };
  }
  const input = asPlainObject(body);
  if (!input || typeof input.project !== 'string') {
    return { error: { code: 'InvalidInput', message: 'Project key required' } };
  }
  const project = input.project.trim();
  if (!isBoundedId(project) || project.includes('/') || project.includes('\\') || project === '.' || project === '..') {
    return { error: { code: 'InvalidInput', message: 'Invalid project key' } };
  }
  let payload;
  if (Object.hasOwn(input, 'payload')) {
    if (Object.keys(input).some((key) => key !== 'project' && key !== 'payload')) {
      return { error: { code: 'InvalidInput', message: 'Unexpected fields alongside access payload' } };
    }
    payload = asPlainObject(input.payload);
  } else {
    const rest = { ...input };
    delete rest.project;
    payload = rest;
  }
  if (!payload) {
    return { error: { code: 'InvalidInput', message: 'Access payload must be a JSON object' } };
  }
  if (containsForbiddenAccessMaterial(payload)) {
    return {
      error: {
        code: 'InvalidInput',
        message: 'Raw bearer credentials or forged authority fields are forbidden in access requests',
      },
    };
  }
  if (Object.keys(payload).some((key) => !allowedKeys.has(key))) {
    return { error: { code: 'InvalidInput', message: `Unsupported fields for access/${operation}` } };
  }
  if (payload.protocol_version !== 1) {
    return { error: { code: 'InvalidInput', message: 'Unsupported access protocol version' } };
  }
  if (operation === 'inspect') {
    const hasActor = payload.subject_actor_id != null;
    const hasClient = payload.subject_client_id != null;
    if (hasActor !== hasClient) {
      return { error: { code: 'InvalidInput', message: 'Supply both subject_actor_id and subject_client_id or neither' } };
    }
    if (hasActor) {
      if (!isBoundedId(payload.subject_actor_id) || !isBoundedId(payload.subject_client_id)
        || payload.cursor != null || payload.limit != null) {
        return { error: { code: 'InvalidInput', message: 'Invalid subject inspect selectors' } };
      }
    } else {
      if (payload.cursor != null && !isBoundedId(payload.cursor)) {
        return { error: { code: 'InvalidInput', message: 'Invalid inspect cursor' } };
      }
      if (payload.limit != null && (!Number.isInteger(payload.limit) || payload.limit < 1 || payload.limit > 100)) {
        return { error: { code: 'InvalidInput', message: 'Inspect limit must be between 1 and 100' } };
      }
    }
  } else if (operation === 'preview') {
    if (!asPlainObject(payload.plan)) {
      return { error: { code: 'InvalidInput', message: 'Access preview requires a plan object' } };
    }
  } else if (operation === 'apply') {
    if (!asPlainObject(payload.plan)
      || !isBoundedId(payload.request_id)
      || typeof payload.expected_state !== 'string' || !/^[0-9a-f]{64}$/.test(payload.expected_state)
      || typeof payload.expected_plan !== 'string' || !/^[0-9a-f]{64}$/.test(payload.expected_plan)) {
      return { error: { code: 'InvalidInput', message: 'Access apply requires plan, request_id, expected_state, and expected_plan' } };
    }
  } else if (operation === 'outcome') {
    if (!isBoundedId(payload.request_id)) {
      return { error: { code: 'InvalidInput', message: 'Access outcome requires request_id' } };
    }
  }
  return { project, payload };
}

/**
 * Rewrite upstream Set-Cookie Path=/v1/web → Path=/api/team at the proxy
 * boundary (including Max-Age=0 clears). Upstream Path would not be sent to
 * Observer /api/team/projects, logout, or revoke.
 */
function rewriteOwnedCookiePath(cookie) {
  const raw = String(cookie);
  if (/;\s*Path=\/v1\/web(?=;|$)/i.test(raw)) {
    return raw.replace(/;\s*Path=\/v1\/web(?=;|$)/gi, `; Path=${OWNED_COOKIE_PATH}`);
  }
  // Upstream omitted Path or used another value — still pin to owned routes.
  if (/;\s*Path=/i.test(raw)) {
    return raw.replace(/;\s*Path=[^;]*/i, `; Path=${OWNED_COOKIE_PATH}`);
  }
  return `${raw}; Path=${OWNED_COOKIE_PATH}`;
}

function applyProxiedCookies(res, setCookie) {
  if (!res || !setCookie || !setCookie.length) return;
  const rewritten = setCookie.map(rewriteOwnedCookiePath);
  res.setHeader('set-cookie', rewritten.length === 1 ? rewritten[0] : rewritten);
}

function loadTeamBindingConfig(bindingPath, tokenFileOverride) {
  if (!bindingPath) return null;
  const raw = JSON.parse(fs.readFileSync(bindingPath, 'utf8'));
  if (!raw || raw.authority_mode !== 'team_server' || !raw.mcp_url || !raw.project_key || !raw.credential_file) {
    throw new Error(`Invalid team-binding.json at ${bindingPath}`);
  }
  const projectRoot = raw.project_root || path.resolve(path.dirname(bindingPath), '..');
  const credSource = tokenFileOverride || raw.credential_file;
  const credPath = path.isAbsolute(credSource)
    ? credSource
    : path.resolve(projectRoot, credSource);
  const token = fs.readFileSync(credPath, 'utf8').replace(/[\r\n]+$/, '');
  if (!token) {
    throw new Error(`Empty credential file at ${credPath}`);
  }
  const baseUrl = new URL(raw.mcp_url).origin;
  return {
    projectKey: String(raw.project_key),
    projectId: raw.project_id ? String(raw.project_id) : null,
    actorId: raw.actor_id ? String(raw.actor_id) : null,
    clientId: raw.client_id ? String(raw.client_id) : null,
    baseUrl,
    token,
  };
}

function createTeamBridge(opts) {
  const teamBinding = loadTeamBindingConfig(opts.teamBinding, opts.teamTokenFile);
  const effectiveTeamUrl = opts.teamUrl || (teamBinding ? teamBinding.baseUrl : null);
  const live = Boolean(effectiveTeamUrl);
  const observeGithub = createGithubObserver(opts.githubFetch);
  // One page may wait readTimeoutMs; the whole overview composition answers
  // within overviewDeadlineMs, declaring whatever is left unread as failed.
  const readTimeoutMs = Number.isInteger(opts.readTimeoutMs) && opts.readTimeoutMs > 0
    ? opts.readTimeoutMs : (teamBinding ? Math.max(READ_TIMEOUT_MS, 15000) : READ_TIMEOUT_MS);
  const overviewDeadlineMs = Number.isInteger(opts.overviewDeadlineMs) && opts.overviewDeadlineMs > 0
    ? opts.overviewDeadlineMs : (teamBinding ? Math.max(OVERVIEW_DEADLINE_MS, 45000) : OVERVIEW_DEADLINE_MS);
  // Internal clock for deadline arithmetic only (tests inject a fake one so a
  // timer that fires a millisecond early cannot race the deadline check).
  const now = typeof opts.now === 'function' ? opts.now : Date.now;
  let publicUrl = null;
  if (live) {
    const url = new URL(opts.teamPublicUrl || effectiveTeamUrl);
    if (!['http:', 'https:'].includes(url.protocol) || url.username || url.password ||
        url.search || url.hash || !/^[/a-zA-Z0-9._-]*$/.test(url.pathname)) {
      throw new Error('Team public URL must be an HTTP(S) base URL without credentials, query or fragment');
    }
    publicUrl = url.href.replace(/\/$/, '');
  }

  // Fixtures are demo-only: never when --team-url or --team-binding is set. An explicitly supplied
  // legacy fixture directory keeps the original WS-044 fixture path; the default
  // demo serves the public synthetic organization through the live read path.
  const demoMode = !live && opts.demo !== false;
  const demoOrganization = demoMode && !opts.teamFixtureDir
    ? createDemoOrganization({
      variant: opts.demoVariant || process.env.AWR_OBSERVER_DEMO_VARIANT || 'full',
      ...(opts.demoTimestampShiftMs === undefined ? {} : { timestampShiftMs: opts.demoTimestampShiftMs }),
    })
    : null;
  const TEAM = {
    url: effectiveTeamUrl,
    teamBinding,
    live,
    demoMode,
    demoOrganization,
    port: opts.port,
    fixtureDir:
      opts.teamFixtureDir ||
      path.resolve(__dirname, '../../../tests/fixtures/workstreams/team-web-loop'),
    sessions: new Map(),
  };

  function readFixture(name) {
    const file = path.join(TEAM.fixtureDir, name);
    return JSON.parse(fs.readFileSync(file, 'utf8'));
  }

  function demoSessionCookie(id) {
    return `awr_web_session=${id}; HttpOnly; Path=${OWNED_COOKIE_PATH}; SameSite=Strict`;
  }

  function parseTeamCookie(req) {
    const raw = req.headers.cookie || '';
    for (const part of raw.split(';')) {
      const p = part.trim();
      if (p.startsWith('awr_web_session=')) {
        const id = p.slice('awr_web_session='.length).trim();
        if (/^[A-Za-z0-9_-]{1,200}$/.test(id)) return id;
      }
    }
    return null;
  }

  function overviewSessionId(req) {
    // A local agent binding has no browser session or expiry. Do not reuse
    // browser-cache entries across these independently authorized requests.
    return TEAM.teamBinding ? null : parseTeamCookie(req);
  }

  const bindingCapabilities = new WeakMap();

  async function readBoundProject(opPath, body, signal) {
    const b = TEAM.teamBinding;
    const target = b.baseUrl + '/v1/projects/' + encodeURIComponent(b.projectKey) + '/' + opPath;
    const read = opPath === 'query' || opPath === 'directory/read';
    const options = {
      method: 'POST',
      redirect: 'error',
      headers: {
        authorization: `Bearer ${b.token}`,
        'content-type': 'application/json',
        accept: 'application/json',
      },
      body: JSON.stringify(body ?? {}),
      signal: signal ?? AbortSignal.timeout(readTimeoutMs),
    };
    let response;
    for (let attempt = 0; ; attempt += 1) {
      try {
        response = await upstreamClient.request(target, options);
        if (!read || response.status < 502 || attempt > 0) break;
      } catch (error) {
        if (!read || options.signal.aborted || attempt > 0 || error instanceof upstreamClient.RejectedResponse) throw error;
      }
      await delay(250, undefined, { signal: options.signal });
    }
    let json;
    try {
      json = await response.json();
    } catch {
      return { status: response.ok ? 502 : response.status, json: { code: 'BadGateway' }, setCookie: [] };
    }
    if (response.ok && opPath === 'directory/read' && !json?.data) json = { ok: true, data: json };
    const projectId = json?.data?.project_id ?? json?.project_id;
    if (response.ok && projectId != null && projectId !== b.projectKey && projectId !== b.projectId) {
      return { status: 502, json: { code: 'BadGateway', message: 'Unexpected project in Team response' }, setCookie: [] };
    }
    return { status: response.status, json, setCookie: [] };
  }

  function boundCapabilities(req, signal) {
    // Share only inside the current HTTP request, never across polls.
    if (!bindingCapabilities.has(req)) {
      bindingCapabilities.set(req, readBoundProject('query', { protocol_version: 1, op: 'capabilities' }, signal)
        .then((answer) => {
          const b = TEAM.teamBinding;
          if (answer.status >= 400) return answer;
          const identity = answer.json?.identity;
          if (!validReadResponse(answer.json, 'capabilities') || !isBoundedId(identity?.actor_id)
            || !isBoundedId(identity?.client_id) || (b.actorId && identity.actor_id !== b.actorId)
            || (b.clientId && identity.client_id !== b.clientId)) {
            return { status: 403, json: { code: 'Forbidden', message: 'Team binding identity could not be verified' }, setCookie: [] };
          }
          return answer;
        }));
    }
    return bindingCapabilities.get(req);
  }

  function teamAuth(req) {
    const id = parseTeamCookie(req);
    if (!id) return null;
    const session = TEAM.sessions.get(id);
    if (!session || session.revoked || session.expires_at_ms <= Date.now()) return null;
    return session;
  }

  async function proxyTeam(reqPath, req, body, methodOverride, signal) {
    if (!TEAM.url) {
      if (!TEAM.demoOrganization) return null;
      if (reqPath === '/v1/web/session') {
        return { status: 200, json: TEAM.demoOrganization.session(), setCookie: [] };
      }
      const match = /^\/v1\/web\/projects\/([^/]+)\/(query|directory\/read|connections\/list|connections\/revoke)$/.exec(reqPath);
      if (!match) return { status: 404, json: { code: 'NotFound', message: 'not found' }, setCookie: [] };
      let project;
      try {
        project = decodeURIComponent(match[1]);
        if (match[2] === 'query') return TEAM.demoOrganization.upstream(project, body);
        if (match[2] === 'directory/read') return TEAM.demoOrganization.directory(project);
        if (match[2] === 'connections/list') return TEAM.demoOrganization.connections(project, body || {});
        return TEAM.demoOrganization.revokeConnection(project, body || {});
      } catch (error) {
        if (Number.isInteger(error?.status) && typeof error?.code === 'string') {
          return { status: error.status, json: { code: error.code, message: error.message }, setCookie: [] };
        }
        return { status: 400, json: { code: 'InvalidInput', message: 'invalid demo read' }, setCookie: [] };
      }
    }
    if (TEAM.teamBinding) {
      const b = TEAM.teamBinding;
      const match = /^\/v1\/web\/projects\/([^/]+)\/(query|directory\/read|access\/(?:inspect|preview|apply|outcome))$/.exec(reqPath);
      if (match && decodeURIComponent(match[1]) !== b.projectKey) {
        return { status: 403, json: { code: 'Forbidden' }, setCookie: [] };
      }
      if (!match && reqPath !== '/v1/web/session' && reqPath !== '/v1/web/projects') {
        return { status: 501, json: { code: 'Unsupported', message: 'A browser session is required' }, setCookie: [] };
      }
      const capabilities = await boundCapabilities(req, signal);
      if (capabilities.status >= 400) return capabilities;
      if (reqPath === '/v1/web/session') {
        return { status: 200, json: { ok: true }, setCookie: [] };
      }
      if (reqPath === '/v1/web/projects') {
        const project = { key: b.projectKey, project_id: b.projectId, role: capabilities.json.identity.role };
        return { status: 200, json: { ok: true, projects: [project] }, setCookie: [] };
      }
      const opPath = match[2];
      if (opPath === 'query' && body?.op === 'capabilities') return capabilities;
      return readBoundProject(opPath, body, signal);
    }
    const method = methodOverride || req.method || 'GET';
    const headers = {
      'content-type': 'application/json',
      'x-awr-web': '1',
      origin: `http://127.0.0.1:${TEAM.port}`,
    };
    if (req.headers && req.headers.cookie) headers.cookie = req.headers.cookie;
    const payload =
      body == null || method === 'GET' || method === 'HEAD'
        ? undefined
        : typeof body === 'string'
          ? body
          : JSON.stringify(body);
    const res = await upstreamClient.request(String(TEAM.url).replace(/\/$/, '') + reqPath, {
      method,
      headers,
      body: payload,
      signal: signal ?? AbortSignal.timeout(WEB_OPERATION_TIMEOUT_MS),
    });
    const text = await res.text();
    let json;
    try {
      json = JSON.parse(text);
    } catch {
      json = { ok: false, error: { code: 'BadGateway', message: text.slice(0, 200) } };
    }
    const setCookie =
      typeof res.headers.getSetCookie === 'function' ? res.headers.getSetCookie() : [];
    return { status: res.status, json, setCookie };
  }

  const OVERVIEW_CACHE_TTL_MS = 60000;
  const OVERVIEW_MODEL_DISCONNECTED_TTL_MS = Number.isInteger(opts.overviewModelDisconnectedTtlMs)
    && opts.overviewModelDisconnectedTtlMs > 0
    ? opts.overviewModelDisconnectedTtlMs : 10000;
  const overviewCache = new Map();
  const projectIdByKey = new Map();
  const overviewModelFlights = new Map();
  const activeObservationReads = new Set();
  const activeSseStreams = new Map();
  const sseSignaledRevisions = new Map();
  const lastTrustedBySessionProject = new Map();

  function sseKey(sessionId, project) {
    return `${sessionId}:${project}`;
  }

  function hasActiveSse(sessionId, project) {
    if (!sessionId || !project) return false;
    return (activeSseStreams.get(sseKey(sessionId, project)) ?? 0) > 0;
  }

  function registerActiveSse(req, project) {
    const sessionId = overviewSessionId(req);
    if (!sessionId || !project) return () => {};
    const key = sseKey(sessionId, project);
    activeSseStreams.set(key, (activeSseStreams.get(key) ?? 0) + 1);
    let released = false;
    return () => {
      if (released) return;
      released = true;
      const next = (activeSseStreams.get(key) ?? 1) - 1;
      if (next <= 0) activeSseStreams.delete(key);
      else activeSseStreams.set(key, next);
    };
  }

  function getSseSignaledRevision(req, project) {
    const sessionId = overviewSessionId(req);
    if (!sessionId || !project) return null;
    return sseSignaledRevisions.get(sseKey(sessionId, project)) ?? null;
  }

  function parseMinRevisionHeader(req) {
    const raw = req?.headers?.['x-awr-min-revision'];
    if (Array.isArray(raw)) return null;
    return parseNumericRevision(raw);
  }

  function extractTrustMetadata(freshness) {
    const authoritative = freshness?.authoritative;
    const serverRevision = parseNumericRevision(authoritative?.project_revision);
    const trustedAt = ['measured', 'stale'].includes(authoritative?.status)
      ? (Number.isFinite(authoritative?.at_unix_ms)
        ? authoritative.at_unix_ms
        : (Number.isFinite(freshness?.page_read?.at_unix_ms) ? freshness.page_read.at_unix_ms : null))
      : null;
    return {
      last_trusted_at_unix_ms: trustedAt,
      server_revision: serverRevision,
    };
  }

  function readLastTrusted(req, project) {
    const sessionId = overviewSessionId(req);
    if (!sessionId || project == null) {
      return { last_trusted_at_unix_ms: null, server_revision: null };
    }
    const stored = lastTrustedBySessionProject.get(sseKey(sessionId, project));
    return stored
      ? { last_trusted_at_unix_ms: stored.last_trusted_at_unix_ms, server_revision: stored.server_revision }
      : { last_trusted_at_unix_ms: null, server_revision: null };
  }

  function recordTrustMetadata(req, project, freshness) {
    if (!TEAM.live) return {};
    const extracted = extractTrustMetadata(freshness);
    const sessionId = overviewSessionId(req);
    if (extracted.last_trusted_at_unix_ms !== null || extracted.server_revision !== null) {
      if (sessionId && project != null) {
        const previous = lastTrustedBySessionProject.get(sseKey(sessionId, project));
        const nextTrustedAt = extracted.last_trusted_at_unix_ms ?? previous?.last_trusted_at_unix_ms ?? null;
        const nextRevision = maxNumericRevision(previous?.server_revision, extracted.server_revision);
        lastTrustedBySessionProject.set(sseKey(sessionId, project), {
          last_trusted_at_unix_ms: nextTrustedAt,
          server_revision: nextRevision,
        });
      }
      return extracted;
    }
    return readLastTrusted(req, project);
  }

  function trustMetadataForFailure(req, project, code) {
    if (!TEAM.live) return {};
    if (READ_AUTH_FAILURES.has(code)) {
      return { last_trusted_at_unix_ms: null, server_revision: null };
    }
    return readLastTrusted(req, project);
  }

  function rememberProjectIds(projects) {
    if (!Array.isArray(projects)) return;
    for (const entry of projects) {
      if (entry && typeof entry.key === 'string' && entry.key && typeof entry.project_id === 'string' && entry.project_id) {
        projectIdByKey.set(entry.key, entry.project_id);
      }
    }
  }

  async function resolveExpectedProjectId(projectKey, req) {
    if (!projectKey) return null;
    if (projectIdByKey.has(projectKey)) return projectIdByKey.get(projectKey);
    if (!TEAM.live) return null;
    try {
      const proxied = await proxyTeam('/v1/web/projects', req, null, 'GET');
      if (proxied && proxied.status === 200 && Array.isArray(proxied.json?.projects)) {
        rememberProjectIds(proxied.json.projects);
        return projectIdByKey.get(projectKey) ?? null;
      }
    } catch {
      // Best-effort lookup; attribution still fails closed if unmatched.
    }
    return null;
  }
  const overviewSessionExpiries = new WeakMap();
  const overviewCacheGenerations = new Map();
  // The local binding has no cookie cache, but its in-flight reads also
  // become invalid when the bridge observes a revocation.
  let bindingGeneration = 0;

  function overviewCacheGeneration(req) {
    if (TEAM.teamBinding) return bindingGeneration;
    const sessionId = overviewSessionId(req);
    return sessionId ? overviewCacheGenerations.get(sessionId) ?? 0 : null;
  }

  function overviewEntryExpired(entry, ttlMs = OVERVIEW_CACHE_TTL_MS) {
    return now() - entry.readAt >= ttlMs || now() < entry.readAt
      || (entry.expiresAtMs != null && entry.expiresAtMs <= now());
  }

  function overviewTtlFor(sessionId, kind, project) {
    if (kind === 'overview-model' && !hasActiveSse(sessionId, project)) {
      return OVERVIEW_MODEL_DISCONNECTED_TTL_MS;
    }
    return OVERVIEW_CACHE_TTL_MS;
  }

  function cachedOverviewValue(req, kind, project, { minRevision = null } = {}) {
    const sessionId = overviewSessionId(req);
    if (!sessionId) return null;
    const key = `${sessionId}:${kind}:${project}`;
    const entry = overviewCache.get(key);
    if (!entry) return null;
    const ttlMs = overviewTtlFor(sessionId, kind, project);
    if (overviewEntryExpired(entry, ttlMs)) {
      overviewCache.delete(key);
      return null;
    }
    if (minRevision && kind === 'overview-model') {
      const cachedRev = entry.value?.freshness?.authoritative?.project_revision ?? null;
      if (revisionOlderThan(cachedRev, minRevision)) {
        overviewCache.delete(key);
        return null;
      }
    }
    return { value: structuredClone(entry.value), readAt: entry.readAt };
  }

  function storeOverviewValue(req, kind, project, value, expectedGeneration = null) {
    const sessionId = overviewSessionId(req);
    if (!sessionId || expectedGeneration !== null && overviewCacheGeneration(req) !== expectedGeneration) return false;
    const expiresAtMs = overviewSessionExpiries.get(req) ?? null;
    // Sweep on every write so sessions that never return cannot accumulate.
    for (const [key, entry] of overviewCache.entries()) {
      const firstSep = key.indexOf(':');
      const secondSep = firstSep === -1 ? -1 : key.indexOf(':', firstSep + 1);
      const entrySession = firstSep === -1 ? '' : key.slice(0, firstSep);
      const entryKind = secondSep === -1 ? '' : key.slice(firstSep + 1, secondSep);
      const entryProject = secondSep === -1 ? '' : key.slice(secondSep + 1);
      if (overviewEntryExpired(entry, overviewTtlFor(entrySession, entryKind, entryProject))) {
        overviewCache.delete(key);
      }
    }
    overviewCache.set(`${sessionId}:${kind}:${project}`, {
      value: structuredClone(value), readAt: now(), expiresAtMs,
    });
    return true;
  }

  function cacheOverviewModel(req, project, value, expectedGeneration) {
    const sessionId = overviewSessionId(req);
    if (!sessionId) return { comparison: 'not-cached', value };
    const signaled = getSseSignaledRevision(req, project);
    const incomingRevision = value?.freshness?.authoritative?.project_revision ?? null;
    if (signaled && revisionOlderThan(incomingRevision, signaled)) {
      return { comparison: 'stale-not-cached', value };
    }
    const key = `${sessionId}:overview-model:${project}`;
    const held = overviewCache.get(key);
    if (held && !overviewEntryExpired(held, overviewTtlFor(sessionId, 'overview-model', project))) {
      const comparison = compareAuthoritative(
        held.value?.freshness?.authoritative, value?.freshness?.authoritative);
      if (comparison === 'keep') return { comparison, value: structuredClone(held.value) };
      if (comparison === 'incomparable') return { comparison, value: null };
    }
    const incomingAuth = value?.freshness?.authoritative;
    const incomingMeasured = Boolean(
      incomingAuth
      && (incomingAuth.status === 'measured' || incomingAuth.status === 'stale')
      && typeof incomingAuth.project_revision === 'string' && incomingAuth.project_revision.length > 0
      && typeof incomingAuth.source_snapshot_id === 'string' && incomingAuth.source_snapshot_id.length > 0
      && typeof incomingAuth.coordinator_epoch === 'string' && incomingAuth.coordinator_epoch.length > 0
    );
    if (!incomingMeasured) {
      return { comparison: 'not-cached', value };
    }
    return storeOverviewValue(req, 'overview-model', project, value, expectedGeneration)
      ? { comparison: 'stored', value }
      : { comparison: 'revoked', value: null };
  }

  function invalidateProjectOverviewCache(req, project, signaledRevision = null) {
    const sessionId = overviewSessionId(req);
    if (!sessionId) return;
    const rev = parseNumericRevision(signaledRevision);
    if (rev && project) {
      const key = sseKey(sessionId, project);
      sseSignaledRevisions.set(key, maxNumericRevision(sseSignaledRevisions.get(key), rev));
    }
    for (const cacheKey of [...overviewCache.keys()]) {
      if (!cacheKey.startsWith(`${sessionId}:`)) continue;
      if (!project || cacheKey.endsWith(`:${project}`)) overviewCache.delete(cacheKey);
    }
    if (project) {
      overviewModelFlights.delete(`${sessionId}:overview-model:${project}`);
    }
  }

  // An optional permission can change without a project revision change.
  // Include forced refreshes and direct directory reads, which do not share a flight.
  function trackObservationRead(req, project) {
    const read = { sessionId: overviewSessionId(req), project, restricted: new Map() };
    activeObservationReads.add(read);
    return read;
  }

  function restrictObservationPart(req, project, part, op) {
    const sessionId = overviewSessionId(req);
    if (sessionId) {
      overviewCache.delete(`${sessionId}:overview-model:${project}`);
      lastTrustedBySessionProject.delete(sseKey(sessionId, project));
    }
    for (const read of activeObservationReads) {
      if (read.sessionId === sessionId && read.project === project) read.restricted.set(part, op);
    }
  }

  function directoryAccessFailure(req, project, upstream) {
    if (!isProxiedAuthFailure(upstream)) return null;
    const code = upstream.json?.code ?? upstream.json?.error?.code;
    if (upstream.status === 403 && code === 'Forbidden') {
      restrictObservationPart(req, project, 'members', 'directory.read');
      return { restricted: true };
    }
    // Only an explicit directory denial is optional. Never treat an expired
    // session or an ambiguous authentication failure as a narrower roster.
    const fallback = upstream.status === 401 ? 'Unauthenticated' : 'Forbidden';
    return { error: { code: READ_AUTH_FAILURES.has(code) ? code : fallback, message: 'Directory access denied' } };
  }

  function clearOverviewCache(req, { clearTrust = true } = {}) {
    if (TEAM.teamBinding && clearTrust) bindingGeneration += 1;
    const sessionId = overviewSessionId(req);
    if (!sessionId) return;
    overviewCacheGenerations.set(sessionId, (overviewCacheGenerations.get(sessionId) ?? 0) + 1);
    for (const key of overviewCache.keys()) {
      if (key.startsWith(`${sessionId}:`)) overviewCache.delete(key);
    }
    for (const key of sseSignaledRevisions.keys()) {
      if (key.startsWith(`${sessionId}:`)) sseSignaledRevisions.delete(key);
    }
    if (clearTrust) {
      for (const key of lastTrustedBySessionProject.keys()) {
        if (key.startsWith(`${sessionId}:`)) lastTrustedBySessionProject.delete(key);
      }
    }
  }

  function isProxiedAuthFailure(proxied) {
    if (!proxied) return false;
    if (proxied.status === 401 || proxied.status === 403) return true;
    const code = proxied.json?.code || proxied.json?.error?.code;
    return READ_AUTH_FAILURES.has(code);
  }

  async function readOverviewSession(req, signal) {
    // Session checks are small but revocation-sensitive: always revalidate.
    const session = await proxyTeam('/v1/web/session', req, null, 'GET', signal);
    if (!session || session.status >= 400) {
      clearOverviewCache(req, { clearTrust: isProxiedAuthFailure(session) });
      return session;
    }
    const expiresAtMs = session.json && session.json.expires_at_ms;
    // Keep only this request's expiry metadata, never the session response.
    // Every value stored later in the composition inherits that hard limit.
    overviewSessionExpiries.set(req, Number.isFinite(expiresAtMs) ? expiresAtMs : null);
    return { ...session, readAt: now() };
  }

  async function readOverviewCapabilities(project, req, signal, { cache = true } = {}) {
    const cached = cache && cachedOverviewValue(req, 'capabilities', project);
    if (cached) return { status: 200, json: cached.value, setCookie: [], readAt: cached.readAt };
    const capabilities = await proxyTeam(`/v1/web/projects/${encodeURIComponent(project)}/query`, req,
      { protocol_version: 1, op: 'capabilities' }, 'POST', signal);
    if (!capabilities || capabilities.status >= 400) {
      clearOverviewCache(req, { clearTrust: isProxiedAuthFailure(capabilities) });
      return capabilities;
    }
    if (cache) storeOverviewValue(req, 'capabilities', project, capabilities.json);
    return { ...capabilities, readAt: now() };
  }

  function liveError(proxied) {
    const body = proxied && proxied.json;
    if (body && body.code) {
      return { ok: false, error: { code: body.code, message: body.message || body.code } };
    }
    if (body && body.error) {
      return { ok: false, error: body.error };
    }
    return {
      ok: false,
      error: {
        code: proxied && proxied.status === 401 ? 'Unauthenticated' : proxied && proxied.status === 403 ? 'Forbidden' : 'UpstreamError',
        message: (body && body.message) || 'upstream request failed',
      },
    };
  }

  function mapWorksFromQuery(data) {
    const items = (data && data.items) || (data && data.works) || [];
    if (!Array.isArray(items)) return [];
    return items.map((item) => {
      const summary = workListSummary(item);
      if (item?.key) {
        if (!summary) return item;
        const { historical_responsibility, ...row } = item;
        return {
          ...row, owner_person: summary.owner?.value?.display_name ?? null, agent: listedExecutor(summary),
          ...(summary.owner?.reason === 'not_recorded' && historical_responsibility?.provenance === 'historical'
            ? { historical_responsibility } : {}),
          ...(item.summary ? { summary } : {}),
          observation_summary: { ...(item.observation_summary ?? summary), owner: summary.owner },
        };
      }
      const key = (item && (item.external_key || item.work_id || item.id)) || 'unknown';
      const outcome = summary?.outcome?.value;
      const blocker = summary?.blocker?.value;
      return {
        key: String(key),
        title: (item && (item.title || item.name)) || String(key),
        owner_person: summary ? summary.owner?.value?.display_name ?? null : (item && item.owner_person) || null,
        ...(summary?.owner?.reason === 'not_recorded' && item.historical_responsibility?.provenance === 'historical'
          ? { historical_responsibility: { provenance: 'historical', name: item.historical_responsibility.name } } : {}),
        agent: summary ? listedExecutor(summary) : (item && item.agent) || null,
        outcome: summary ? outcome?.summary ?? null : (item && item.outcome) || null,
        status: summary ? summary.runtime?.value ?? 'unknown' : (item && (item.status || item.state)) || 'unknown',
        blocker: summary ? blocker?.text ?? null : (item && item.blocker) || null,
        next_step: summary ? summary.next_action?.value ?? null : (item && item.next_step) || null,
        ...(summary ? { observation_summary: summary } : {}),
        depends_on: (item && item.depends_on) || [],
        hidden_deps: (item && item.hidden_deps) || [],
        capabilities: (item && item.capabilities) || {},
        contract_hash: item && item.contract_hash,
        detail_loaded: false,
      };
    });
  }

  /**
   * Follow one scoped list query to the end of its pages, bounded per page
   * and by the composition deadline. The result declares its own coverage:
   * the server-reported total when one exists, a truncation marker with the
   * resume cursor when the page cap is hit (never silently counted as all),
   * and the pages' shared as-of triple — null when the pages carry no
   * envelope or mix revisions, so a mixed or unmeasured composition can
   * never claim one authoritative version. A failure keeps the confirmed
   * pages: the caller declares the part failed with the error code, what was
   * read, its as-of and the cursor that resumes the failed page.
   */
  async function queryAllPagesUncached(project, query, req, res, {
    pageTimeoutMs = 4000, deadlineAt = null, readBudget = null, validatePage = null, maxPages = 100,
  } = {}) {
    const items = [];
    const seen = new Set();
    let cursor;
    let total = null;
    let asOf;
    let listRevision;
    const seenIds = new Set();
    const itemKey = {
      'approvals.list': 'approval_id', 'decisions.list': 'decision_id', 'handoff.list': 'handoff_id',
      'review.queue': 'round_id', 'review.rounds': 'round_id', 'review.rounds.list': 'round_id',
      'work.list': 'work_id', 'workstreams.list': 'id',
    }[query.op];
    let observedAt = null;
    let observedMissing = false;
    let readScope = null;
    let scopeMixed = false;
    let mixed = false;
    const observationTime = () => observedMissing ? null : observedAt;
    const resultScope = () => scopeMixed ? 'mixed' : readScope;
    const failed = (code, message) => ({
      error: { code, message },
      items,
      total,
      truncated: false,
      next_cursor: cursor || null,
      as_of: mixed ? null : asOf || null,
      observed_at_unix_ms: observationTime(),
      scope: resultScope(),
    });
    const truncated = () => ({
      items, total, truncated: true, next_cursor: cursor || null, as_of: mixed ? null : asOf || null,
      observed_at_unix_ms: observationTime(), scope: resultScope(),
    });
    for (let page = 0; page < maxPages; page += 1) {
      if (readBudget && readBudget.remaining <= 0) return truncated();
      if (readBudget) readBudget.remaining -= 1;
      const remaining = deadlineAt == null ? pageTimeoutMs : Math.min(pageTimeoutMs, deadlineAt - now());
      if (remaining <= 0) {
        return failed('ReadTimeout', 'Scoped list read exceeded the composition deadline; retry this read');
      }
      const signal = AbortSignal.timeout(remaining);
      const pageQuery = { protocol_version: 1, ...query, limit: 100, ...(cursor ? { cursor } : {}) };
      let upstream;
      try {
        upstream = await proxyTeam(
          `/v1/web/projects/${encodeURIComponent(project)}/query`, req,
          pageQuery, 'POST', signal
        );
      } catch (error) {
        return signal.aborted
          ? failed('ReadTimeout', 'Scoped list read timed out; retry this read')
          : failed('BadGateway', 'Scoped list service is unreachable');
      }
      if (!upstream) return failed('BadGateway', 'live proxy unavailable');
      applyProxiedCookies(res, upstream.setCookie);
      if (upstream.status >= 400) {
        const failure = liveError(upstream);
        return failed(failure.error.code, failure.error.message);
      }
      const data = upstream.json && (upstream.json.data || upstream.json);
      if (!data || !Array.isArray(data.items)) {
        return failed('BadGateway', 'invalid Team query page');
      }
      if (validatePage) {
        const validationError = validatePage(pageQuery, upstream.json);
        if (validationError) return failed(validationError.code, validationError.message);
      }
      const triple = ['project_revision', 'source_snapshot_id', 'coordinator_epoch']
        .every((k) => upstream.json && typeof upstream.json[k] === 'string' && upstream.json[k])
        ? {
          project_revision: upstream.json.project_revision,
          source_snapshot_id: upstream.json.source_snapshot_id,
          coordinator_epoch: upstream.json.coordinator_epoch,
        }
        : null;
      const measuredAt = Number.isFinite(data.as_of?.at_unix_ms) ? data.as_of.at_unix_ms
        : Number.isFinite(data.queried_at_unix_ms) ? data.queried_at_unix_ms : null;
      if (measuredAt === null) observedMissing = true;
      else observedAt = observedAt === null ? measuredAt : Math.min(observedAt, measuredAt);
      if (page === 0) readScope = typeof data.scope === 'string' ? data.scope : null;
      else if (readScope !== (typeof data.scope === 'string' ? data.scope : null)) scopeMixed = true;
      if (page === 0) asOf = triple;
      else if (JSON.stringify(triple) !== JSON.stringify(asOf)) mixed = true;
      if (validatePage && itemKey) {
        const stamp = data.as_of?.approvals_revision ?? data.as_of?.rounds_revision
          ?? data.as_of?.handoffs_revision ?? data.as_of?.queue_revision;
        if (page === 0) listRevision = stamp;
        if (mixed || stamp !== listRevision || (total !== null && total !== data.total)) {
          return failed('SourceChanged', 'Collection changed during the read');
        }
        for (const item of data.items) {
          const id = item?.[itemKey];
          if (typeof id !== 'string' || !id || seenIds.has(id)) {
            return failed('BadGateway', 'Repeated or missing identity in Team collection');
          }
          seenIds.add(id);
        }
      }
      if (Number.isInteger(data.total) && data.total >= 0) total = data.total;
      items.push(...data.items);
      const next = data.next_cursor;
      if (next == null) {
        if (validatePage && total !== null && items.length > total) {
          return failed('BadGateway', 'Team query page exceeds its declared total');
        }
        return {
          items, total, truncated: total !== null && items.length < total,
          next_cursor: null, as_of: mixed ? null : asOf || null, observed_at_unix_ms: observationTime(),
          scope: resultScope(),
        };
      }
      if (!isBoundedCursor(next) || seen.has(next)) {
        return failed('BadGateway', 'invalid Team query cursor');
      }
      seen.add(next);
      cursor = next;
    }
    return truncated();
  }

  async function queryAllPages(project, query, req, res, options = {}) {
    if (query.op === 'workstreams.list' && !options.bypassCache) {
      const cached = cachedOverviewValue(req, 'workstreams', project);
      if (cached) return { ...cached.value, readAt: cached.readAt };
    }
    const result = await queryAllPagesUncached(project, query, req, res, options);
    if (query.op === 'workstreams.list' && !result.error) {
      storeOverviewValue(req, 'workstreams', project, result);
    }
    return { ...result, readAt: now() };
  }

  async function inboxRead(project, query, req, res, maxBytes) {
    const signal = AbortSignal.timeout(readTimeoutMs);
    try {
      const upstream = await proxyTeam(`/v1/web/projects/${encodeURIComponent(project)}/query`, req, query, 'POST', signal);
      applyProxiedCookies(res, upstream?.setCookie);
      if (!upstream || upstream.status >= 400 || upstream.json?.ok === false || upstream.json?.code || upstream.json?.error)
        return liveError(upstream);
      if (Buffer.byteLength(JSON.stringify(upstream.json), 'utf8') > maxBytes)
        return { ok: false, error: { code: 'ResponseTooLarge', message: 'Coordination read exceeded its response limit' } };
      return { ok: true, result: upstream.json };
    } catch (error) {
      if (error instanceof upstreamClient.ResponseTooLarge)
        return { ok: false, error: { code: 'ResponseTooLarge', message: 'Coordination read exceeded its response limit' } };
      return { ok: false, error: { code: signal.aborted ? 'ReadTimeout' : 'BadGateway',
        message: signal.aborted ? 'Coordination read timed out; retry this read' : 'Coordination service is unreachable' } };
    }
  }

  function validateOverviewModelPage(query, result) {
    if (!validReadResponse(result, query.op)) {
      return { code: 'BadGateway', message: 'Invalid Team overview read response' };
    }
    return readAttributionError(query, result, { strictWorkstream: false });
  }

  /** Compose canonical read facts only; status, waiting and impact stay in the core derivation. */
  async function composeOverviewModel(project, req, res, session) {
    const deadlineAt = now() + overviewDeadlineMs;
    const readBudget = { remaining: OVERVIEW_MODEL_READ_BUDGET };
    const options = {
      pageTimeoutMs: readTimeoutMs, deadlineAt, readBudget, validatePage: validateOverviewModelPage,
    };
    const readList = async (query, scope = {}) => {
      // Keep room for work and review reads. An unfinished audit page is
      // marked partial and retains its continuation like every other list.
      const result = await queryAllPagesUncached(project, query, req, res,
        query.op === 'audit.development' ? { ...options, maxPages: 4 } : options);
      return { ...result, op: query.op, ...scope, readAt: now() };
    };
    const readDirectory = async (expectedProjectId = null) => {
      if (readBudget.remaining <= 0) {
        return { op: 'directory.read', items: [], truncated: true, next_cursor: null, as_of: null, readAt: now() };
      }
      readBudget.remaining -= 1;
      const remaining = Math.min(readTimeoutMs, deadlineAt - now());
      if (remaining <= 0) {
        return { op: 'directory.read', items: [], error: { code: 'ReadTimeout', message: 'Member directory read exceeded the composition deadline' },
          truncated: false, next_cursor: null, as_of: null, readAt: now() };
      }
      const signal = AbortSignal.timeout(remaining);
      let upstream;
      try {
        upstream = await proxyTeam(`/v1/web/projects/${encodeURIComponent(project)}/directory/read`, req,
          { protocol_version: 1 }, 'POST', signal);
      } catch {
        return { op: 'directory.read', items: [], error: { code: signal.aborted ? 'ReadTimeout' : 'BadGateway',
          message: signal.aborted ? 'Member directory read timed out' : 'Member directory service is unreachable' },
          truncated: false, next_cursor: null, as_of: null, readAt: now() };
      }
      applyProxiedCookies(res, upstream?.setCookie);
      const denied = directoryAccessFailure(req, project, upstream);
      if (denied) return { op: 'directory.read', items: [], ...denied, readAt: now() };
      if (!upstream || upstream.status >= 400) {
        return { op: 'directory.read', items: [], error: liveError(upstream).error,
          truncated: false, next_cursor: null, as_of: null, readAt: now() };
      }
      const data = upstream.json?.data;
      const projectMatches = data?.project_id === project
        || (typeof expectedProjectId === 'string' && expectedProjectId.length > 0 && data?.project_id === expectedProjectId);
      if (!projectMatches || !projectDirectory(data)) {
        return { op: 'directory.read', items: [], error: { code: 'BadGateway', message: 'Invalid member directory response' },
          truncated: false, next_cursor: null, as_of: null, readAt: now() };
      }
      return { op: 'directory.read', items: data.members, truncated: false, next_cursor: null, as_of: null, readAt: now() };
    };

    readBudget.remaining -= 1;
    let capabilities;
    try {
      capabilities = await readOverviewCapabilities(project, req,
        AbortSignal.timeout(Math.max(1, Math.min(readTimeoutMs, deadlineAt - now()))), { cache: false });
    } catch {
      return { authError: { code: 'ReadTimeout', message: 'Capabilities read exceeded the composition deadline' } };
    }
    if (!capabilities || capabilities.status >= 400) {
      return { authError: liveError(capabilities).error };
    }
    const identity = capabilities.json && (capabilities.json.data || capabilities.json).identity;
    const viewerMe = overviewViewerMe(identity, project);

    const streams = await readList({ op: 'workstreams.list' });
    if (streams.error && READ_AUTH_FAILURES.has(streams.error.code)) return { authError: streams.error };
    const workReads = [];
    const listedTasks = [];
    for (const stream of streams.items) {
      const page = await readList({ op: 'work.list', workstream_id: stream.id, limit: 100 }, { workstream_id: stream.id });
      if (page.error && READ_AUTH_FAILURES.has(page.error.code)) return { authError: page.error };
      workReads.push(page);
      listedTasks.push(...page.items.map((item) => ({ item, workstreamId: stream.id })));
    }

    const resolvedProjectId = TEAM.teamBinding?.projectId
      || (capabilities.json && (capabilities.json.data?.project_id || capabilities.json.project_id))
      || streams.items.find((stream) => typeof stream?.project_id === 'string' && stream.project_id)?.project_id
      || null;

    const supportedQueries = new Set(
      Array.isArray(capabilities.json?.queries)
        ? capabilities.json.queries
        : Array.isArray(capabilities.json?.data?.queries)
          ? capabilities.json.data.queries
          : [],
    );
    const useProjectReviewRounds = !demoOrganization && supportedQueries.has('review.rounds.list');
    const useProjectApprovals = !demoOrganization && supportedQueries.has('approvals.list');

    const [decisions, dependencies, handoffs, activity, members, pendingReviews, projectReviewRounds, projectApprovals] = await Promise.all([
      readList({ op: 'decisions.list', decision_state: 'all', limit: 100, max_context_bytes: 262144 }),
      readList({ op: 'dependencies.list', limit: 100, max_context_bytes: 262144 }),
      readList({ op: 'handoff.list', handoff_state: 'all', limit: 100, max_context_bytes: 262144 }),
      readList({ op: 'audit.development', limit: 100 }),
      readDirectory(resolvedProjectId),
      demoOrganization ? null : readList({ op: 'review.queue', limit: 100, max_context_bytes: 262144 }),
      useProjectReviewRounds ? readList({ op: 'review.rounds.list', limit: 100, max_context_bytes: 262144 }) : null,
      useProjectApprovals ? readList({ op: 'approvals.list', limit: 100, max_context_bytes: 262144 }) : null,
    ]);
    const activityRead = {
      ...activity,
      restricted: activity.scope === 'self',
      incomplete: activity.scope !== 'project' && activity.scope !== 'self',
    };
    if (activityRead.restricted) restrictObservationPart(req, project, 'activity', activityRead.op);
    const globalReads = [decisions, dependencies, handoffs, activityRead, members,
      ...(pendingReviews ? [pendingReviews] : []),
      ...(projectApprovals ? [projectApprovals] : [])];
    const globalAuth = globalReads.find((read) => read.error && READ_AUTH_FAILURES.has(read.error.code));
    if (globalAuth) return { authError: globalAuth.error };

    const activeListedTasks = listedTasks.filter(({ item }) => !isHistoricalWork(item));
    const historicalListedTasks = listedTasks.filter(({ item }) => isHistoricalWork(item));
    const historicalWorkIds = new Set(
      historicalListedTasks
        .map(({ item }) => item.work_id),
    );
    const historicalBaselineCount = historicalWorkIds.size;
    const historicalWorks = historicalListedTasks
      .map(({ item, workstreamId }) => overviewHistoricalWorkFromList(item, workstreamId))
      .filter((entry) => entry.id.length > 0);

    let reviewReads;
    if (projectReviewRounds) {
      reviewReads = [{
        ...projectReviewRounds,
        restricted: projectReviewRounds.items.some((round) => round?.readable === false),
      }];
    } else {
      const reviewQueue = activeListedTasks.map((entry, index) => ({ ...entry, index }))
        .sort((left, right) => overviewReviewReadPriority(left.item) - overviewReviewReadPriority(right.item)
          || left.index - right.index);
      const reviewConcurrency = TEAM.teamBinding ? 4 : OVERVIEW_MODEL_READ_CONCURRENCY;
      reviewReads = await mapOverviewReads(reviewQueue, reviewConcurrency, async ({ item, workstreamId }) => {
        if (!isBoundedId(item?.work_id)) {
          return { op: 'review.rounds', workstream_id: workstreamId, items: [], incomplete: true,
            truncated: false, next_cursor: null, as_of: null, readAt: now() };
        }
        if (overviewReviewKnownEmpty(item)) {
          return { op: 'review.rounds', work_id: item.work_id, workstream_id: workstreamId,
            items: [], total: 0, truncated: false, next_cursor: null, as_of: null, observed_at_unix_ms: null,
            known_empty_reason: 'no_runtime', readAt: now() };
        }
        const result = await readList({ op: 'review.rounds', work_id: item.work_id, workstream_id: workstreamId,
          max_context_bytes: 262144 }, { work_id: item.work_id, workstream_id: workstreamId });
        return { ...result, restricted: result.items.some((round) => round?.readable === false) };
      });
    }
    const reviewAuth = reviewReads.find((read) => read.error && READ_AUTH_FAILURES.has(read.error.code));
    if (reviewAuth) return { authError: reviewAuth.error };

    // A name disclosed for a single task only fills a gap in its own row.
    const directory = members.items.map(overviewMemberFromDirectory);
    const namedMembers = new Set(directory
      .filter(({ displayName, personId }) => typeof displayName === 'string' && displayName.trim() && displayName !== personId)
      .map(({ personId }) => personId));
    const taskPart = overviewReadSlice(
      activeListedTasks.map(({ item, workstreamId }) => overviewTaskFromList(item, project, workstreamId, namedMembers)),
      [streams, ...workReads]);
    const reviewGaps = taskPart.slice.coverage === 'complete' ? [] : [{ op: 'review.rounds', reason: 'incomplete' }];
    const pendingById = new Map((pendingReviews?.items ?? []).map((item) => [item.round_id, item]));
    const reviewFacts = reviewReads.flatMap((read) => read.items
      .filter((item) => historicalBaselineCount === 0 || !historicalWorkIds.has(item.work_id ?? read.work_id))
      .map((item) => {
        const round = overviewReviewFromList(item, item.work_id ?? read.work_id);
        if (demoOrganization) return round;
        const pending = pendingById.get(item.round_id);
        if (round.state === 'open' && pending && pending.work_id === round.taskId && pending.round_index === round.roundIndex
          && pending.contract_matches_current === round.current && pendingReviews.as_of && read.as_of
          && JSON.stringify(pendingReviews.as_of) === JSON.stringify(read.as_of)) {
          round.openedAtUnixMs = pending.opened_at_unix_ms;
          const target = pending.requested_reviewer;
          // A role request is shared, even if only one name is currently visible.
          round.reviewerPersonId = target.kind === 'member' ? target.person_id : null;
        } else if (round.state === 'open') {
          delete round.reviewerPersonId;
        }
        return round;
      }));

    const activeDeps = historicalBaselineCount === 0
      ? dependencies.items
      : dependencies.items.filter((dep) => !historicalWorkIds.has(dep?.work_id) && !historicalWorkIds.has(dep?.provider_work_id));
    const activeDecisions = historicalBaselineCount === 0
      ? decisions.items
      : decisions.items.filter((dec) => !historicalWorkIds.has(dec?.work_id));
    const activeHandoffs = historicalBaselineCount === 0
      ? handoffs.items
      : handoffs.items.filter((ho) => !historicalWorkIds.has(ho?.work_id));
    const activeActivity = historicalBaselineCount === 0
      ? activityRead.items
      : activityRead.items.filter((evt) => evt?.work_id == null || !historicalWorkIds.has(evt.work_id));

    const parts = {
      tasks: taskPart,
      dependencies: overviewReadSlice(activeDeps.map(overviewDependencyFromList), [dependencies]),
      decisions: overviewReadSlice(activeDecisions.map(overviewDecisionFromList), [decisions]),
      reviewRounds: overviewReadSlice(
        reviewFacts,
        [...reviewReads, ...(pendingReviews ? [pendingReviews] : [])],
        reviewGaps,
      ),
      handoffs: overviewReadSlice(activeHandoffs.map(overviewHandoffFromList), [handoffs]),
      members: overviewReadSlice(directory, [members]),
      activity: overviewReadSlice(activeActivity.map(overviewActivityFromAudit), [activityRead]),
      approvals: demoOrganization?.variant === 'full'
        ? overviewReadSlice(demoOrganization.data.approvals
          .filter((approval) => approval.projectId === project).map((approval) => ({ ...approval })), [])
        : projectApprovals
          ? overviewReadSlice(
            projectApprovals.items.map((item) => ({
              id: item.approval_id,
              kind: item.kind,
              recipientPersonId: item.recipient_person_id,
              projectId: project,
              title: item.title,
              sinceUnixMs: item.since_unix_ms,
            })),
            [projectApprovals],
          )
          : {
            slice: { coverage: 'unread', reason: 'not-read' },
            detail: { status: 'unread', reason: 'not-read', missing: [],
              note: 'No existing upstream read lists plan approvals or candidate lessons' },
          },
    };
    const allReads = [streams, ...workReads, ...globalReads, ...reviewReads];
    const firstFailure = allReads.find((read) => read.error)?.error;
    // The intentionally source-less approvals plane and bounded un-enveloped
    // live audit history window must not poison snapshot-bound authoritative
    // measurements or out-of-order comparisons when all state planes agree.
    const isBoundedLiveActivity = activityRead.as_of == null
      && !activityRead.error && !activityRead.restricted && !activityRead.incomplete;
    const complete = Object.entries(parts)
      .filter(([part]) => (part !== 'approvals' || projectApprovals)
        && !(part === 'activity' && isBoundedLiveActivity))
      .every(([, part]) => part.slice.coverage === 'complete');
    const measuredReads = allReads.filter((read) => !read.known_empty_reason
      && !['workstreams.list', 'directory.read'].includes(read.op)
      && !(read.op === 'audit.development' && read.as_of == null));
    const triples = measuredReads.map((read) => read.as_of);
    const common = complete && triples.length > 0 && triples.every((triple) => triple)
      && new Set(triples.map((triple) => JSON.stringify(triple))).size === 1 ? triples[0] : null;
    const readAt = Math.min(session.readAt ?? now(), capabilities.readAt ?? now(),
      ...allReads.map((read) => read.readAt ?? now()));
    const measuredTimes = measuredReads
      .map((read) => read.observed_at_unix_ms)
      .filter((time) => Number.isFinite(time));
    const commonAt = common && measuredTimes.length > 0 ? Math.min(...measuredTimes) : null;
    // Demo clock decoupling (the #709 review decision): the demo's as-of timestamps ride
    // the whole-week fixture clock, which can trail this answer by half a week; the
    // freshness measurement must instead report the moment this server actually
    // answered, so the freshness badge reads measured on any day the demo runs. The
    // derivation clock (options.nowUnixMs) keeps the fixture time; the live path never
    // takes this branch.
    const authoritativeAt = demoOrganization ? readAt : commonAt;
    const authoritative = firstFailure ? { status: 'failed', error_code: firstFailure.code }
      : common ? {
        ...resolveCurrency({ atUnixMs: authoritativeAt, readAtMs: readAt, staleAfterMs: OBSERVATION_STALE_AFTER_MS }),
        ...common, ...(authoritativeAt !== null ? { at_unix_ms: authoritativeAt } : {}),
      } : { status: 'not_measured', ...(complete && triples.some((triple) => triple) ? { comparison: 'incomparable' } : {}) };
    return {
      value: {
        ok: true,
        project,
        read_at_unix_ms: readAt,
        ...(historicalBaselineCount > 0 ? {
          historical_baseline_count: historicalBaselineCount,
          historicalWorks,
        } : {}),
        input: {
          tasks: parts.tasks.slice,
          dependencies: parts.dependencies.slice,
          decisions: parts.decisions.slice,
          reviewRounds: parts.reviewRounds.slice,
          handoffs: parts.handoffs.slice,
          members: parts.members.slice,
          activity: parts.activity.slice,
          approvals: parts.approvals.slice,
          options: {
            nowUnixMs: demoOrganization?.data.now_unix_ms ?? readAt,
            stalledAfterDays: OVERVIEW_MODEL_STALLED_AFTER_DAYS,
            ...(viewerMe ? { views: { me: viewerMe } } : {}),
          },
        },
        coverage: Object.fromEntries(Object.entries(parts).map(([part, value]) => [part, value.detail])),
        freshness: {
          report_received: { status: 'not_measured' },
          authoritative,
          page_read: { status: 'measured', at_unix_ms: readAt },
        },
      },
    };
  }

  function overviewModelReadFailure(code, message) {
    return { ok: false, error: { code, message }, freshness: compositionFailedFreshness(code, now()) };
  }

  /** Demo-only `canonical` variant: the same envelope the composed path produces, around the
   * fully-known canonical input scoped to one project. The reads that would supply these
   * facts live do not exist yet, so this variant serves them from the demo organization for
   * pixel comparison with the prototype; the live path never takes this branch. */
  function canonicalDemoOverviewValue(project, session) {
    const demo = TEAM.demoOrganization;
    const whole = canonicalOverviewInput(demo.data);
    const organization = project === '';
    const scopedTasks = organization ? whole.tasks.items
      : whole.tasks.items.filter((task) => task.projectId === project);
    const taskInProject = new Set(scopedTasks.map((task) => task.id));
    const planes = {
      tasks: scopedTasks,
      dependencies: whole.dependencies.items.filter((item) => taskInProject.has(item.consumerTaskId)),
      decisions: whole.decisions.items.filter((item) => taskInProject.has(item.taskId)),
      reviewRounds: whole.reviewRounds.items.filter((item) => taskInProject.has(item.taskId)),
      handoffs: whole.handoffs.items.filter((item) => taskInProject.has(item.taskId)),
      // The synthetic canonical organization has stable person IDs across its three projects.
      // Project replies retain the whole roster for cross-group waits and wide-view personas.
      members: whole.members.items,
      activity: whole.activity.items.filter((item) => taskInProject.has(item.taskId)),
      approvals: organization ? whole.approvals.items
        : whole.approvals.items.filter((item) => item.projectId === project),
    };
    const periods = whole.options.views;
    const viewerProject = organization ? periods.me.projectId : project;
    const capabilities = demo.data.projects.some((entry) => entry.project_id === viewerProject)
      ? demo.query(viewerProject, { protocol_version: 1, op: 'capabilities' })
      : null;
    const viewerMe = overviewViewerMe(capabilities?.identity, viewerProject);
    // The demo clock decoupling (the #709 review decision) applies here too: read times
    // and every freshness measurement report the moment this server answered, while the
    // derivation clock below stays on the whole-week fixture time.
    const readAt = session.readAt ?? now();
    const complete = (items) => ({ coverage: 'complete', items });
    return {
      ok: true,
      project,
      read_at_unix_ms: readAt,
      // The recorded period updates are a demo-only shape until AWR-PPD-012's update
      // reads exist; the page model reads this slice beside the composed planes.
      periodUpdates: organization ? complete([]) : canonicalPeriodUpdates(demo.data, project),
      input: {
        ...Object.fromEntries(Object.entries(planes).map(([plane, items]) => [plane, complete(items)])),
        options: {
          nowUnixMs: demo.data.now_unix_ms,
          // The canonical threshold, not the live composition's 3 days: the fixture's
          // stalled task reported 1.9 days before its "now", so the wider threshold would
          // relabel it running and the derived statuses would drift off the prototype's.
          stalledAfterDays: whole.options.stalledAfterDays,
          views: {
            ...(viewerMe ? { me: viewerMe } : {}),
            currentWeek: periods.currentWeek,
            previousWeek: periods.previousWeek,
            currentMonth: periods.currentMonth,
            previousMonth: periods.previousMonth,
          },
        },
      },
      coverage: Object.fromEntries(Object.keys(planes).map((plane) => [plane, { status: 'complete', missing: [] }])),
      freshness: {
        report_received: { status: 'not_measured' },
        authoritative: {
          ...resolveCurrency({ atUnixMs: readAt, readAtMs: readAt, staleAfterMs: OBSERVATION_STALE_AFTER_MS }),
          ...demoOverviewAsOf(organization ? 'organization' : project),
          at_unix_ms: readAt,
        },
        page_read: { status: 'measured', at_unix_ms: readAt },
      },
    };
  }

  /** Demo-only `canonical` variant: the same envelope the composed path produces, around the
   * fully-known canonical input scoped to one project or to the synthetic organization. Only
   * canonical directory keys are readable. ProjectsPage skips the takeover entry's overview read,
   * but the existing shell inbox indicators read every directory key; that shell read receives a
   * scoped empty known model instead of a spurious authorization failure. Live never takes this branch. */
  function canonicalDemoComposed(project, session) {
    const demo = TEAM.demoOrganization;
    const directoryKeys = new Set(canonicalProjectList(demo.data).map((entry) => entry.key));
    if (project !== '' && !directoryKeys.has(project)) {
      return { authError: { code: 'Forbidden', message: 'access denied' } };
    }
    return { value: canonicalDemoOverviewValue(project, session) };
  }

  async function executeOverviewModelComposition(project, req, res, session) {
    const generation = overviewCacheGeneration(req);
    const read = trackObservationRead(req, project);
    let composed;
    try {
      composed = TEAM.demoOrganization?.variant === 'canonical'
        ? canonicalDemoComposed(project, session)
        : await composeOverviewModel(project, req, res, session);
    } finally {
      activeObservationReads.delete(read);
    }
    if (composed.authError) {
      clearOverviewCache(req);
      return {
        ...overviewModelReadFailure(composed.authError.code, composed.authError.message),
        last_trusted_at_unix_ms: null,
        server_revision: null,
      };
    }
    // A concurrent read observed a narrower scope after this one started.
    for (const [part, op] of read.restricted) {
      if (composed.value.input[part].reason === 'permission-restricted') continue;
      const restricted = overviewReadSlice([], [{ op, restricted: true }]);
      composed.value.input[part] = restricted.slice;
      composed.value.coverage[part] = restricted.detail;
      composed.value.freshness.authoritative = { status: 'not_measured' };
    }
    const cachedResult = cacheOverviewModel(req, project, composed.value, generation);
    if (generation !== null && overviewCacheGeneration(req) !== generation || cachedResult.comparison === 'revoked') {
      return {
        ...overviewModelReadFailure('Unauthenticated', 'Observation access changed during the read'),
        last_trusted_at_unix_ms: null,
        server_revision: null,
      };
    }
    if (cachedResult.comparison === 'incomparable') {
      const trust = readLastTrusted(req, project);
      return {
        ...composed.value,
        ordering: 'incomparable',
        freshness: { ...composed.value.freshness, authoritative: { status: 'not_measured', comparison: 'incomparable' } },
        ...trust,
      };
    }
    const valued = overviewModelWithCurrency(cachedResult.value, now());
    return { ...valued, ...recordTrustMetadata(req, project, valued.freshness) };
  }

  /** One in-flight composition per cookie session and project, pinned to its cache generation. */
  async function sharedOverviewModelComposition(project, req, res, session, { forceFresh = false } = {}) {
    const sessionId = overviewSessionId(req);
    if (!sessionId || forceFresh) return executeOverviewModelComposition(project, req, res, session);
    const key = `${sessionId}:overview-model:${project}`;
    const generation = overviewCacheGeneration(req);
    const existing = overviewModelFlights.get(key);
    if (existing) {
      return existing.generation === generation ? existing.promise
        : {
          ...overviewModelReadFailure('Unauthenticated', 'Observation access changed during the read'),
          last_trusted_at_unix_ms: null,
          server_revision: null,
        };
    }
    const entry = { generation, promise: null };
    entry.promise = executeOverviewModelComposition(project, req, res, session);
    overviewModelFlights.set(key, entry);
    const cleanup = () => {
      if (overviewModelFlights.get(key) === entry) overviewModelFlights.delete(key);
    };
    entry.promise.then(cleanup, cleanup);
    return entry.promise;
  }

  async function goalReadRoute(op, url, req, res) {
    const allowed = new Set(['project', 'workstream_id', 'cursor', 'limit', 'max_context_bytes',
      ...(op === 'goal.inspect' ? ['goal_id'] : [])]);
    if ([...url.searchParams.keys()].some((key) => !allowed.has(key) || url.searchParams.getAll(key).length !== 1)) {
      return { ok: false, error: { code: 'InvalidInput', message: 'One bounded goal read required' },
        freshness: unmeasuredFreshness(Date.now()) };
    }
    const query = { protocol_version: 1, op };
    for (const key of ['workstream_id', 'goal_id', 'cursor']) {
      if (url.searchParams.has(key)) query[key] = url.searchParams.get(key);
    }
    for (const key of ['limit', 'max_context_bytes']) {
      if (url.searchParams.has(key)) {
        const value = url.searchParams.get(key);
        query[key] = /^[1-9]\d*$/.test(value) ? Number(value) : null;
      }
    }
    return routes['POST /api/team/read'](url, { project: url.searchParams.get('project'), query }, req, res);
  }

  function demoAccessWorkstreams(project) {
    if (TEAM.demoOrganization) {
      try {
        const reply = TEAM.demoOrganization.upstream(project, {
          protocol_version: 1,
          op: 'workstreams.list',
          limit: 50,
        });
        const items = reply?.status === 200 && Array.isArray(reply?.json?.items) ? reply.json.items : [];
        if (items.length > 0) {
          return items.map((item) => ({
            id: String(item.id || item.workstream_id),
            external_key: String(item.external_key || item.key || item.id || item.workstream_id),
            title: String(item.title || item.name || item.external_key || item.id || item.workstream_id),
            authority_version: String(item.authority_version || '1'),
            write: true,
          }));
        }
      } catch (_) {
        // Fall back to synthetic demo workstream metadata when the project is unknown in demo fixtures.
      }
    }
    return [
      {
        id: '01DEMO00000000000000000001',
        external_key: 'main',
        title: 'Main workstream',
        authority_version: '1',
        write: true,
      },
    ];
  }

  function demoAccessResponse(operation, project, payload) {
    const canonical = TEAM.demoOrganization?.variant === 'canonical' ? TEAM.demoOrganization : null;
    if (canonical && !canonical.canManageMembers(project)) {
      return { ok: false, error: { code: 'Forbidden', message: 'access denied' } };
    }
    if (operation === 'inspect') {
      if (payload.subject_actor_id && payload.subject_client_id) {
        const state = {
          project_id: project,
          actor_id: payload.subject_actor_id,
          client_id: payload.subject_client_id,
          actor: null,
          membership: null,
          grants: [],
          credentials: [],
        };
        return {
          ok: true,
          demo: true,
          persisted: false,
          data: {
            demo: true,
            persisted: false,
            state_digest: sha256Hex(JSON.stringify({ demo_state: state })),
            state,
            credential_delivery: 'demo_simulation_not_issued',
            raw_secrets_in_response: false,
            notice: 'Demo mode simulation only — no member or credential is persisted to PostgreSQL.',
          },
        };
      }
      let members;
      try {
        members = canonical ? canonical.managedMembers(project, payload) : {
          items: [], next_cursor: null, workstreams: demoAccessWorkstreams(project), actor_id: 'demo-admin',
        };
      } catch (error) {
        if (!(error instanceof DemoReadError)) throw error;
        return { ok: false, error: { code: error.code, message: error.message } };
      }
      return {
        ok: true,
        demo: true,
        persisted: false,
        data: {
          demo: true,
          persisted: false,
          ...members,
          raw_secrets_in_response: false,
          notice: 'Demo mode simulation only — no member or credential is persisted to PostgreSQL.',
        },
      };
    }
    if (operation === 'preview') {
      const subjectId = typeof payload.plan.subject?.id === 'string' ? payload.plan.subject.id : '';
      const clientId = typeof payload.plan.subject_client_id === 'string' ? payload.plan.subject_client_id : '';
      const stateDigest = sha256Hex(JSON.stringify({ demo_state: project, subject: subjectId, client: clientId }));
      const planDigest = sha256Hex(JSON.stringify(payload.plan));
      return {
        ok: true,
        demo: true,
        persisted: false,
        data: {
          applied: false,
          demo: true,
          persisted: false,
          state_digest: stateDigest,
          plan_digest: planDigest,
          current: { actor: null, membership: null, grants: [], credentials: [] },
          desired: redactAccessPlan(payload.plan),
          grant_semantics: 'replace_selected_actor_client_project_grants',
          membership_scope: 'all_clients_of_actor_in_project',
          credential_revocation_scope: 'explicit_project_credentials_only',
          raw_secrets_in_response: false,
          notice: 'Demo mode simulation only — preview is synthetic and does not write to PostgreSQL.',
        },
      };
    }
    if (operation === 'apply') {
      const subjectId = typeof payload.plan.subject?.id === 'string' ? payload.plan.subject.id : '';
      const clientId = typeof payload.plan.subject_client_id === 'string' ? payload.plan.subject_client_id : '';
      const expectedState = sha256Hex(JSON.stringify({ demo_state: project, subject: subjectId, client: clientId }));
      const expectedPlan = sha256Hex(JSON.stringify(payload.plan));
      if (payload.expected_state !== expectedState || payload.expected_plan !== expectedPlan) {
        return {
          ok: false,
          error: {
            code: 'PreconditionsChanged',
            message: 'Preview digests do not match the current demo plan; regenerate preview.',
          },
        };
      }
      return {
        ok: true,
        demo: true,
        persisted: false,
        data: {
          replayed: false,
          demo: true,
          persisted: false,
          receipt: {
            protocol: 'awr-project-admin-access-demo-v1',
            request_id: payload.request_id,
            subject_actor_id: subjectId,
            subject_client_id: clientId,
            before_digest: expectedState,
            after_digest: sha256Hex(`demo-after:${expectedPlan}:${payload.request_id}`),
            plan_digest: expectedPlan,
            desired: redactAccessPlan(payload.plan),
            state_basis: 'demo_simulation_only',
            execution_authorized: false,
            credential_delivery: 'demo_simulation_not_issued',
            raw_secrets_in_response: false,
          },
          raw_secrets_in_response: false,
          notice: 'Demo mode simulation only — no real token was issued and nothing was persisted to PostgreSQL.',
        },
      };
    }
    return {
      ok: true,
      demo: true,
      persisted: false,
      data: {
        outcome: 'unknown',
        demo: true,
        persisted: false,
        notice: 'Demo mode does not persist access receipts to PostgreSQL.',
      },
    };
  }

  async function handleAccessRoute(operation, body, req, res) {
    const parsed = parseAccessRequest(body, operation);
    if (parsed.error) return { ok: false, error: parsed.error };
    const { project, payload } = parsed;
    if (TEAM.live) {
      let upstream;
      try {
        upstream = await proxyTeam(
          `/v1/web/projects/${encodeURIComponent(project)}/access/${operation}`,
          req,
          payload,
          'POST',
        );
      } catch (_) {
        return { ok: false, error: { code: 'BadGateway', message: 'live proxy unavailable' } };
      }
      if (!upstream) {
        return { ok: false, error: { code: 'BadGateway', message: 'live proxy unavailable' } };
      }
      applyProxiedCookies(res, upstream.setCookie);
      if (upstream.status >= 400) return liveError(upstream);
      if (operation === 'apply') {
        clearOverviewCache(req);
      }
      return { ok: true, data: upstream.json };
    }
    if (!TEAM.demoMode) {
      return { ok: false, error: { code: 'DemoDisabled', message: 'fixtures require demo mode' } };
    }
    return demoAccessResponse(operation, project, payload);
  }

  const routes = {
    'GET /api/team/portfolio': async (url, _body, req, res) => {
      if (!TEAM.live && !TEAM.demoOrganization) {
        return { ok: false, error: { code: 'Unsupported', message: 'Live Team observation required' },
          freshness: unmeasuredFreshness(now()) };
      }
      const keys = [...url.searchParams.keys()];
      if (keys.some((key) => !['limit', 'cursor'].includes(key) || url.searchParams.getAll(key).length !== 1)) {
        return { ok: false, error: { code: 'InvalidInput', message: 'Only one bounded limit and cursor are allowed' },
          freshness: unmeasuredFreshness(now()) };
      }
      const query = { protocol_version: 1 };
      if (url.searchParams.has('limit')) {
        const raw = url.searchParams.get('limit');
        if (!/^[1-9]\d*$/.test(raw)) {
          return { ok: false, error: { code: 'InvalidInput', message: 'Invalid project page limit' },
            freshness: unmeasuredFreshness(now()) };
        }
        const limit = Number(raw);
        if (!Number.isSafeInteger(limit) || limit > 200) {
          return { ok: false, error: { code: 'InvalidInput', message: 'Invalid project page limit' },
            freshness: unmeasuredFreshness(now()) };
        }
        query.limit = limit;
      }
      if (url.searchParams.has('cursor')) {
        const cursor = url.searchParams.get('cursor');
        if (!cursor || cursor.length > 4096 || /[\x00-\x1f\x7f]/.test(cursor)) {
          return { ok: false, error: { code: 'InvalidInput', message: 'Invalid project page cursor' },
            freshness: unmeasuredFreshness(now()) };
        }
        query.cursor = cursor;
      }

      if (!TEAM.live && TEAM.demoOrganization) {
        let result;
        try {
          result = TEAM.demoOrganization.portfolioOverview(query);
        } catch (error) {
          const code = error?.code || 'Unavailable';
          return { ok: false, error: { code, message: String(error?.message || 'Demo portfolio read failed') },
            freshness: compositionFailedFreshness(code, now()) };
        }
        const data = result.data;
        const projects = data.projects;
        const readAt = now();
        const asOf = Number.isFinite(data.as_of?.at_unix_ms) ? data.as_of.at_unix_ms : null;
        const notRead = projects.filter((project) => project?.read?.status === 'not_read').length;
        return {
          ok: true,
          result,
          read_at_unix_ms: readAt,
          coverage: {
            status: data.truncated || notRead ? 'partial' : 'complete',
            returned_projects: projects.length,
            total_projects: data.total_projects,
            not_read_projects: notRead,
            truncated: data.truncated,
            next_cursor: data.next_cursor,
          },
          freshness: {
            report_received: { status: 'not_measured' },
            authoritative: asOf === null ? { status: 'not_measured' } : {
              ...resolveCurrency({ atUnixMs: asOf, readAtMs: readAt, staleAfterMs: OBSERVATION_STALE_AFTER_MS }),
              at_unix_ms: asOf,
            },
            page_read: { status: 'measured', at_unix_ms: readAt },
          },
          ...(TEAM.demoOrganization.variant === 'canonical'
            ? { department_facts: canonicalDepartmentFacts(TEAM.demoOrganization.data) } : {}),
        };
      }

      // Session checks and this composition are revocation-sensitive: always
      // revalidate, and never retain the member-scoped result in a bridge cache.
      const signal = AbortSignal.timeout(readTimeoutMs);
      let session;
      try {
        session = await readOverviewSession(req, signal);
      } catch {
        const code = signal.aborted ? 'ReadTimeout' : 'BadGateway';
        return { ok: false, error: { code, message: 'Session validation failed' },
          freshness: compositionFailedFreshness(code, now()) };
      }
      if (!session) {
        return { ok: false, error: { code: 'BadGateway', message: 'live proxy unavailable' },
          freshness: compositionFailedFreshness('BadGateway', now()) };
      }
      applyProxiedCookies(res, session.setCookie);
      if (session.status >= 400) {
        const failure = liveError(session);
        return { ...failure, freshness: compositionFailedFreshness(failure.error.code, now()) };
      }

      let upstream;
      try {
        upstream = await proxyTeam('/v1/web/portfolio/overview', req, query, 'POST', signal);
      } catch {
        const code = signal.aborted ? 'ReadTimeout' : 'BadGateway';
        return { ok: false, error: { code, message: 'Portfolio read failed' },
          freshness: compositionFailedFreshness(code, now()) };
      }
      if (!upstream) {
        return { ok: false, error: { code: 'BadGateway', message: 'live proxy unavailable' },
          freshness: compositionFailedFreshness('BadGateway', now()) };
      }
      applyProxiedCookies(res, upstream.setCookie);
      if (upstream.status >= 400) {
        const failure = liveError(upstream);
        if (READ_AUTH_FAILURES.has(failure.error.code)) clearOverviewCache(req);
        return { ...failure, freshness: compositionFailedFreshness(failure.error.code, now()) };
      }

      const result = upstream.json;
      const data = result?.data;
      const projects = data?.projects;
      if (result?.protocol_version !== 1 || result?.op !== 'portfolio.overview'
        || result?.selection_basis !== 'member' || data?.execution_authorized !== false
        || !Array.isArray(projects) || !Number.isSafeInteger(data?.total_projects)
        || data.total_projects < projects.length || typeof data?.truncated !== 'boolean'
        || !(data.next_cursor === null || typeof data.next_cursor === 'string' && data.next_cursor)) {
        return { ok: false, error: { code: 'BadGateway', message: 'Invalid portfolio read response' },
          freshness: compositionFailedFreshness('BadGateway', now()) };
      }
      const readAt = now();
      const asOf = Number.isFinite(data.as_of?.at_unix_ms) ? data.as_of.at_unix_ms : null;
      const notRead = projects.filter((project) => project?.read?.status === 'not_read').length;
      return {
        ok: true,
        result,
        read_at_unix_ms: readAt,
        coverage: {
          status: data.truncated || notRead ? 'partial' : 'complete',
          returned_projects: projects.length,
          total_projects: data.total_projects,
          not_read_projects: notRead,
          truncated: data.truncated,
          next_cursor: data.next_cursor,
        },
        freshness: {
          report_received: { status: 'not_measured' },
          authoritative: asOf === null ? { status: 'not_measured' } : {
            ...resolveCurrency({ atUnixMs: asOf, readAtMs: readAt, staleAfterMs: OBSERVATION_STALE_AFTER_MS }),
            at_unix_ms: asOf,
          },
          page_read: { status: 'measured', at_unix_ms: readAt },
        },
      };
    },

    'GET /api/team/overview-model': async (url, _body, req, res) => {
      if (!TEAM.live && !TEAM.demoOrganization) {
        return { ok: false, error: { code: 'Unsupported', message: 'Live Team observation required' },
          freshness: unmeasuredFreshness(now()), last_trusted_at_unix_ms: null, server_revision: null };
      }
      const project = url.searchParams.get('project');
      const freshParam = url.searchParams.get('fresh');
      const includeHistoricalParam = url.searchParams.get('includeHistorical');
      const allowedKeys = new Set(['project', 'fresh', 'includeHistorical']);
      const freshValid = freshParam === null || ['1', 'true', '0', 'false'].includes(freshParam);
      const includeHistoricalValid = includeHistoricalParam === null || ['1', 'true', '0', 'false'].includes(includeHistoricalParam);
      const canonicalOrganization = project === '' && TEAM.demoOrganization?.variant === 'canonical';
      if ((project === null || project === '' && !canonicalOrganization) || (project?.length ?? 0) > 128
        || [...url.searchParams.keys()].some((key) => !allowedKeys.has(key))
        || url.searchParams.getAll('project').length !== 1
        || url.searchParams.getAll('fresh').length > 1
        || url.searchParams.getAll('includeHistorical').length > 1
        || !freshValid
        || !includeHistoricalValid) {
        return { ok: false, error: { code: 'InvalidInput', message: 'One bounded project required' },
          freshness: unmeasuredFreshness(now()), last_trusted_at_unix_ms: null, server_revision: null };
      }
      const forceFresh = freshParam === '1' || freshParam === 'true';
      const includeHistorical = includeHistoricalParam === '1' || includeHistoricalParam === 'true';
      const minRevision = maxNumericRevision(
        parseMinRevisionHeader(req),
        getSseSignaledRevision(req, project),
      );
      const signal = AbortSignal.timeout(readTimeoutMs);
      let session;
      try {
        session = await readOverviewSession(req, signal);
      } catch {
        const code = signal.aborted ? 'ReadTimeout' : 'BadGateway';
        return { ok: false, error: { code, message: 'Session validation failed' },
          freshness: compositionFailedFreshness(code, now()), ...trustMetadataForFailure(req, project, code) };
      }
      if (!session) {
        return { ok: false, error: { code: 'BadGateway', message: 'live proxy unavailable' },
          freshness: compositionFailedFreshness('BadGateway', now()), ...trustMetadataForFailure(req, project, 'BadGateway') };
      }
      applyProxiedCookies(res, session.setCookie);
      if (session.status >= 400) {
        const failure = liveError(session);
        return { ...failure, freshness: compositionFailedFreshness(failure.error.code, now()),
          ...trustMetadataForFailure(req, project, failure.error.code) };
      }
      const cached = forceFresh ? null : cachedOverviewValue(req, 'overview-model', project, { minRevision });
      if (cached) {
        const valued = overviewModelWithCurrency(cached.value, now());
        const result = { ...valued, ...recordTrustMetadata(req, project, valued.freshness) };
        return includeHistorical
          ? { ...result, historicalWorks: Array.isArray(result.historicalWorks) ? result.historicalWorks : [] }
          : result;
      }
      const composed = await sharedOverviewModelComposition(project, req, res, session, { forceFresh });
      return includeHistorical && composed?.ok
        ? { ...composed, historicalWorks: Array.isArray(composed.historicalWorks) ? composed.historicalWorks : [] }
        : composed;
    },

    'GET /api/team/shell': async () => {
      // The shell's own fact read: which records this deployment's pages read, the
      // organization's display name, the display time zone the canonical demo pins, plus
      // the perspective facts the canonical demo directory establishes. Live deployments
      // and every other demo variant answer perspective and displayTimeZone null; no
      // perspective rule lives here.
      if (TEAM.live) {
        return { ok: true, source: 'live', perspective: null, organizationName: null, displayTimeZone: null };
      }
      if (!TEAM.demoMode) {
        return { ok: false, error: { code: 'DemoDisabled', message: 'fixtures require demo mode' } };
      }
      return {
        ok: true,
        source: 'demo',
        organizationName: TEAM.demoOrganization
          ? TEAM.demoOrganization.data.organization?.name ?? null : null,
        perspective: TEAM.demoOrganization && TEAM.demoOrganization.variant === 'canonical'
          ? canonicalPerspectiveFacts(TEAM.demoOrganization.data) : null,
        // Demo-only display fact: the canonical fixture's clock times are the prototype's
        // wall-clock times in UTC, so that variant pins the display zone every page formats
        // in. Live deployments and every other variant keep the viewer's own zone (null).
        displayTimeZone: TEAM.demoOrganization?.variant === 'canonical' ? 'UTC' : null,
      };
    },

    'GET /api/team/projects': async (url, _body, req, res) => {
      if (TEAM.live) {
        const session = await readOverviewSession(req);
        if (!session || session.status >= 400) return liveError(session);
        applyProxiedCookies(res, session.setCookie);
        const proxied = await proxyTeam('/v1/web/projects', req, null, 'GET');
        if (!proxied) {
          return { ok: false, error: { code: 'BadGateway', message: 'live proxy unavailable' } };
        }
        applyProxiedCookies(res, proxied.setCookie);
        if (proxied.status >= 400) return liveError(proxied);
        rememberProjectIds(proxied.json?.projects);
        return TEAM.teamBinding ? { ...proxied.json, browser_access: false } : { ...proxied.json, session: session.json };
      }
      if (!TEAM.demoMode) {
        return { ok: false, error: { code: 'DemoDisabled', message: 'fixtures require demo mode' } };
      }
      if (TEAM.demoOrganization) {
        const session = teamAuth(req) || TEAM.demoOrganization.session();
        return {
          ok: true,
          // The canonical directory adds the facts the project list needs for its
          // prototype comparison: recorded leads and groups plus the taken-over sample
          // project. Every other variant keeps the plain three-entry shape.
          projects: TEAM.demoOrganization.variant === 'canonical'
            ? canonicalProjectList(TEAM.demoOrganization.data)
            : TEAM.demoOrganization.projects().map((project) => ({
              key: project.key,
              title: project.title,
              role: TEAM.demoOrganization.data.viewer.role,
            })),
          session,
          view: 'team',
        };
      }
      const view = url.searchParams.get('view') === 'personal' ? 'personal-view.json' : 'team-view.json';
      const data = readFixture(view);
      const session =
        teamAuth(req) || { session_id: 'demo-anonymous', expires_at_ms: Date.now() + 3600000 };
      return { ok: true, projects: data.projects, session, view: data.view };
    },

    'POST /api/team/projects/create': async (_url, body, req, res) => {
      const parsed = asObject(body);
      const allowedKeys = new Set(['key', 'title', 'workstream_title']);
      if (!parsed || Object.keys(parsed).some((field) => !allowedKeys.has(field))) {
        return { ok: false, error: { code: 'InvalidInput', message: 'Valid project fields required' } };
      }
      const key = typeof parsed.key === 'string' ? parsed.key.trim() : '';
      const title = typeof parsed.title === 'string' ? parsed.title.trim() : '';
      const workstreamTitle = typeof parsed.workstream_title === 'string' ? parsed.workstream_title.trim() : '';
      if (!/^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$/.test(key)) {
        return { ok: false, error: { code: 'InvalidInput', message: 'Invalid project key' } };
      }
      if (!title || Buffer.byteLength(title, 'utf8') > 120 || /[\x00-\x1f\x7f]/.test(title)) {
        return { ok: false, error: { code: 'InvalidInput', message: 'Invalid project title' } };
      }
      if (workstreamTitle && (Buffer.byteLength(workstreamTitle, 'utf8') > 120 || /[\x00-\x1f\x7f]/.test(workstreamTitle))) {
        return { ok: false, error: { code: 'InvalidInput', message: 'Invalid workstream title' } };
      }
      if (!TEAM.live || TEAM.teamBinding) {
        return { ok: false, error: { code: 'Unsupported', message: 'Live Team web session required to create projects' } };
      }
      const payload = {
        protocol_version: 1,
        key,
        title,
        ...(workstreamTitle ? { workstream_title: workstreamTitle } : {}),
      };
      const proxied = await proxyTeam('/v1/web/projects', req, payload, 'POST');
      if (!proxied) {
        return { ok: false, error: { code: 'BadGateway', message: 'live proxy unavailable' } };
      }
      applyProxiedCookies(res, proxied.setCookie);
      if (proxied.status >= 400) return liveError(proxied);
      clearOverviewCache(req);
      return { ok: true, ...proxied.json };
    },

    'POST /api/team/projects/delete': async (_url, body, req, res) => {
      const parsed = asObject(body);
      const allowedKeys = new Set(['key', 'confirm_key', 'reason']);
      if (!parsed || Object.keys(parsed).some((field) => !allowedKeys.has(field))) {
        return { ok: false, error: { code: 'InvalidInput', message: 'Valid project deletion fields required' } };
      }
      const key = typeof parsed.key === 'string' ? parsed.key.trim() : '';
      const confirmKey = typeof parsed.confirm_key === 'string' ? parsed.confirm_key.trim() : '';
      const reason = typeof parsed.reason === 'string' ? parsed.reason.trim() : '';
      if (!/^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$/.test(key)) {
        return { ok: false, error: { code: 'InvalidInput', message: 'Invalid project key' } };
      }
      if (!confirmKey || confirmKey !== key) {
        return { ok: false, error: { code: 'ConfirmKeyMismatch', message: 'Confirmation project key does not match' } };
      }
      if (reason && (Buffer.byteLength(reason, 'utf8') > 240 || /[\x00-\x1f\x7f]/.test(reason))) {
        return { ok: false, error: { code: 'InvalidInput', message: 'Invalid deletion reason' } };
      }
      if (!TEAM.live || TEAM.teamBinding) {
        return { ok: false, error: { code: 'Unsupported', message: 'Live Team web session required to delete projects' } };
      }
      const payload = {
        protocol_version: 1,
        confirm_key: confirmKey,
        ...(reason ? { reason } : {}),
      };
      const proxied = await proxyTeam(
        `/v1/web/projects/${encodeURIComponent(key)}/delete`,
        req,
        payload,
        'POST',
      );
      if (!proxied) {
        return { ok: false, error: { code: 'BadGateway', message: 'live proxy unavailable' } };
      }
      applyProxiedCookies(res, proxied.setCookie);
      if (proxied.status >= 400) return liveError(proxied);
      projectIdByKey.delete(key);
      clearOverviewCache(req);
      return { ok: true, ...proxied.json };
    },

    'POST /api/team/projects/import/preview': async (_url, body, req, res) => {
      const parsed = asObject(body);
      const allowedKeys = new Set(['folder_hint', 'files']);
      if (!parsed || Object.keys(parsed).some((field) => !allowedKeys.has(field))) {
        return { ok: false, error: { code: 'InvalidInput', message: 'Valid import preview fields required' } };
      }
      if (!Array.isArray(parsed.files) || parsed.files.length === 0 || parsed.files.length > 64) {
        return { ok: false, error: { code: 'InvalidInput', message: 'Select 1 to 64 project files to import' } };
      }
      const files = [];
      for (const entry of parsed.files) {
        const item = asObject(entry);
        if (!item || typeof item.path !== 'string' || typeof item.text !== 'string') {
          return { ok: false, error: { code: 'InvalidInput', message: 'Each file must include path and text' } };
        }
        files.push({ path: item.path, text: item.text });
      }
      const folderHint = typeof parsed.folder_hint === 'string' ? parsed.folder_hint.trim() : '';
      if (folderHint && (Buffer.byteLength(folderHint, 'utf8') > 120 || /[\x00-\x1f\x7f]/.test(folderHint))) {
        return { ok: false, error: { code: 'InvalidInput', message: 'Invalid folder hint' } };
      }
      if (!TEAM.live || TEAM.teamBinding) {
        return { ok: false, error: { code: 'Unsupported', message: 'Live Team web session required to import projects' } };
      }
      const payload = {
        protocol_version: 1,
        files,
        ...(folderHint ? { folder_hint: folderHint } : {}),
      };
      const proxied = await proxyTeam('/v1/web/projects/import/preview', req, payload, 'POST');
      if (!proxied) {
        return { ok: false, error: { code: 'BadGateway', message: 'live proxy unavailable' } };
      }
      applyProxiedCookies(res, proxied.setCookie);
      if (proxied.status >= 400) return liveError(proxied);
      return { ok: true, ...proxied.json };
    },

    'POST /api/team/projects/import/apply': async (_url, body, req, res) => {
      const parsed = asObject(body);
      const allowedKeys = new Set([
        'key',
        'title',
        'workstream_title',
        'request_id',
        'source_project_key',
        'provenance_sha256',
        'workstreams',
        'goals',
        'works',
      ]);
      if (!parsed || Object.keys(parsed).some((field) => !allowedKeys.has(field))) {
        return { ok: false, error: { code: 'InvalidInput', message: 'Valid project import fields required' } };
      }
      const key = typeof parsed.key === 'string' ? parsed.key.trim() : '';
      const title = typeof parsed.title === 'string' ? parsed.title.trim() : '';
      const workstreamTitle = typeof parsed.workstream_title === 'string' ? parsed.workstream_title.trim() : '';
      const requestId = typeof parsed.request_id === 'string' ? parsed.request_id.trim() : '';
      const sourceProjectKey = typeof parsed.source_project_key === 'string' ? parsed.source_project_key.trim() : '';
      const provenanceSha256 = typeof parsed.provenance_sha256 === 'string' ? parsed.provenance_sha256.trim() : '';
      if (!/^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$/.test(key)) {
        return { ok: false, error: { code: 'InvalidInput', message: 'Invalid project key' } };
      }
      if (!title || Buffer.byteLength(title, 'utf8') > 120 || /[\x00-\x1f\x7f]/.test(title)) {
        return { ok: false, error: { code: 'InvalidInput', message: 'Invalid project title' } };
      }
      if (workstreamTitle && (Buffer.byteLength(workstreamTitle, 'utf8') > 120 || /[\x00-\x1f\x7f]/.test(workstreamTitle))) {
        return { ok: false, error: { code: 'InvalidInput', message: 'Invalid workstream title' } };
      }
      if (!requestId || !/^[A-Za-z0-9._-]{1,128}$/.test(requestId)) {
        return { ok: false, error: { code: 'InvalidInput', message: 'Invalid request identifier' } };
      }
      if (!Array.isArray(parsed.works) || parsed.works.length === 0 || parsed.works.length > 2000) {
        return { ok: false, error: { code: 'InvalidInput', message: 'Import requires 1 to 2000 work items' } };
      }
      const goals = Array.isArray(parsed.goals) ? parsed.goals : [];
      if (goals.length > 500) {
        return { ok: false, error: { code: 'InvalidInput', message: 'Import exceeds 500 goals limit' } };
      }
      if (!TEAM.live || TEAM.teamBinding) {
        return { ok: false, error: { code: 'Unsupported', message: 'Live Team web session required to import projects' } };
      }
      const workstreams = Array.isArray(parsed.workstreams) ? parsed.workstreams : [];
      if (workstreams.length > 24) {
        return { ok: false, error: { code: 'InvalidInput', message: 'Import exceeds 24 workstreams limit' } };
      }
      const payload = {
        protocol_version: 1,
        key,
        title,
        ...(workstreamTitle ? { workstream_title: workstreamTitle } : {}),
        request_id: requestId,
        ...(sourceProjectKey ? { source_project_key: sourceProjectKey } : {}),
        ...(provenanceSha256 ? { provenance_sha256: provenanceSha256 } : {}),
        ...(workstreams.length > 0 ? { workstreams } : {}),
        goals,
        works: parsed.works,
      };
      const proxied = await proxyTeam('/v1/web/projects/import/apply', req, payload, 'POST');
      if (!proxied) {
        return { ok: false, error: { code: 'BadGateway', message: 'live proxy unavailable' } };
      }
      applyProxiedCookies(res, proxied.setCookie);
      if (proxied.status >= 400) return liveError(proxied);
      clearOverviewCache(req);
      return { ok: true, ...proxied.json };
    },

    'POST /api/team/projects/import/sync': async (_url, body, req, res) => {
      const parsed = asObject(body);
      const allowedKeys = new Set([
        'key',
        'workstream_key',
        'request_id',
        'source_project_key',
        'provenance_sha256',
        'workstreams',
        'goals',
        'works',
      ]);
      if (!parsed || Object.keys(parsed).some((field) => !allowedKeys.has(field))) {
        return { ok: false, error: { code: 'InvalidInput', message: 'Valid project sync fields required' } };
      }
      const key = typeof parsed.key === 'string' ? parsed.key.trim() : '';
      const workstreamKey = typeof parsed.workstream_key === 'string' ? parsed.workstream_key.trim() : '';
      const requestId = typeof parsed.request_id === 'string' ? parsed.request_id.trim() : '';
      const sourceProjectKey = typeof parsed.source_project_key === 'string' ? parsed.source_project_key.trim() : '';
      const provenanceSha256 = typeof parsed.provenance_sha256 === 'string' ? parsed.provenance_sha256.trim() : '';
      if (!/^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$/.test(key)) {
        return { ok: false, error: { code: 'InvalidInput', message: 'Invalid project key' } };
      }
      if (workstreamKey && !/^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$/.test(workstreamKey)) {
        return { ok: false, error: { code: 'InvalidInput', message: 'Invalid workstream key' } };
      }
      if (!requestId || !/^[A-Za-z0-9._-]{1,128}$/.test(requestId)) {
        return { ok: false, error: { code: 'InvalidInput', message: 'Invalid request identifier' } };
      }
      if (!Array.isArray(parsed.works) || parsed.works.length === 0 || parsed.works.length > 2000) {
        return { ok: false, error: { code: 'InvalidInput', message: 'Sync requires 1 to 2000 work items' } };
      }
      const goals = Array.isArray(parsed.goals) ? parsed.goals : [];
      if (goals.length > 500) {
        return { ok: false, error: { code: 'InvalidInput', message: 'Sync exceeds 500 goals limit' } };
      }
      if (!TEAM.live || TEAM.teamBinding) {
        return { ok: false, error: { code: 'Unsupported', message: 'Live Team web session required to sync projects' } };
      }
      const workstreams = Array.isArray(parsed.workstreams) ? parsed.workstreams : [];
      if (workstreams.length > 24) {
        return { ok: false, error: { code: 'InvalidInput', message: 'Sync exceeds 24 workstreams limit' } };
      }
      const payload = {
        protocol_version: 1,
        request_id: requestId,
        ...(workstreamKey ? { workstream_key: workstreamKey } : {}),
        ...(sourceProjectKey ? { source_project_key: sourceProjectKey } : {}),
        ...(provenanceSha256 ? { provenance_sha256: provenanceSha256 } : {}),
        ...(workstreams.length > 0 ? { workstreams } : {}),
        goals,
        works: parsed.works,
      };
      const proxied = await proxyTeam(
        `/v1/web/projects/${encodeURIComponent(key)}/import/sync`,
        req,
        payload,
        'POST',
      );
      if (!proxied) {
        return { ok: false, error: { code: 'BadGateway', message: 'live proxy unavailable' } };
      }
      applyProxiedCookies(res, proxied.setCookie);
      if (proxied.status >= 400) return liveError(proxied);
      clearOverviewCache(req);
      return { ok: true, ...proxied.json };
    },

    'GET /api/team/overview': async (url, _body, req, res) => {
      if (TEAM.live || TEAM.demoOrganization) {
        const project = url.searchParams.get('project');
        const freshParam = url.searchParams.get('fresh');
        const includeHistoricalParam = url.searchParams.get('includeHistorical');
        const forceFresh = freshParam === '1' || freshParam === 'true' || Boolean(parseMinRevisionHeader(req));
        const includeHistorical = includeHistoricalParam === '1' || includeHistoricalParam === 'true';
        if (!project) {
          return { ok: false, error: { code: 'InvalidInput', message: 'project required' },
            freshness: unmeasuredFreshness(Date.now()), last_trusted_at_unix_ms: null, server_revision: null };
        }
        const session = await readOverviewSession(req);
        if (!session) {
          return { ok: false, error: { code: 'BadGateway', message: 'live proxy unavailable' },
            freshness: compositionFailedFreshness('BadGateway', Date.now()), ...trustMetadataForFailure(req, project, 'BadGateway') };
        }
        applyProxiedCookies(res, session.setCookie);
        if (session.status >= 400) {
          const failure = liveError(session);
          return { ...failure, freshness: compositionFailedFreshness(failure.error.code, Date.now()),
            ...trustMetadataForFailure(req, project, failure.error.code) };
        }

        // A member with multiple grants must select a workstream for work.list.
        // Discover only authorized streams and retain that scope on every page.
        // One deadline bounds the whole composition: whatever is left unread
        // when it expires is declared failed, never silently dropped.
        const deadlineAt = now() + overviewDeadlineMs;
        const streams = await queryAllPages(project, { op: 'workstreams.list' }, req, res,
          { pageTimeoutMs: readTimeoutMs, deadlineAt, bypassCache: forceFresh });
        const scopeReadAt = streams.readAt ?? now();
        if (streams.error && (READ_AUTH_FAILURES.has(streams.error.code) || streams.items.length === 0)) {
          // Identity or permission revocation clears restricted content at
          // once; with nothing confirmed there is nothing to retain either.
          return { ok: false, error: streams.error,
            freshness: compositionFailedFreshness(streams.error.code, Date.now()),
            ...trustMetadataForFailure(req, project, streams.error.code) };
        }
        // A failed scope read keeps its confirmed streams, declared failed
        // with the resume cursor below; it never counts as the whole scope.
        const scopeCoverage = {
          status: streams.error ? 'failed' : 'succeeded',
          ...(streams.error ? { error_code: streams.error.code } : {}),
          enumerated: streams.items.length,
          truncated: streams.truncated || Boolean(streams.error),
          next_cursor: streams.truncated || streams.error ? streams.next_cursor : null,
          read_at_unix_ms: scopeReadAt,
        };
        const works = [];
        const historicalWorks = [];
        const parts = [];
        for (const stream of streams.items) {
          if (!stream || typeof stream.id !== 'string' || !stream.id) {
            return { ok: false, error: { code: 'BadGateway', message: 'invalid Team workstream' },
              freshness: compositionFailedFreshness('BadGateway', Date.now()) };
          }
          const page = await queryAllPages(
            project, { op: 'work.list', workstream_id: stream.id }, req, res,
            { pageTimeoutMs: readTimeoutMs, deadlineAt }
          );
          const activeItems = page.items.filter((item) => !isHistoricalWork(item));
          const historicalItems = page.items.filter((item) => isHistoricalWork(item));
          const historicalCount = historicalItems.length;
          const activeTotal = Number.isInteger(page.total) ? Math.max(0, page.total - historicalCount) : page.total;
          if (historicalItems.length > 0) {
            historicalWorks.push(...mapWorksFromQuery({ ...page, items: historicalItems }).map((work, idx) => ({
              ...work,
              definition_state: historicalItems[idx]?.definition_state ?? null,
              workstream_id: stream.id,
            })));
          }
          if (page.error) {
            // Identity or permission revocation clears restricted content at
            // once; nothing already read is retained or returned.
            if (READ_AUTH_FAILURES.has(page.error.code)) {
              return { ok: false, error: page.error,
                freshness: compositionFailedFreshness(page.error.code, Date.now()) };
            }
            // A non-auth partial failure keeps the confirmed pages: the part
            // says failed with the error code, what was read, its as-of and
            // the cursor that resumes the failed page.
            parts.push({
              workstream_id: stream.id, status: 'failed', error_code: page.error.code,
              works_enumerated: activeItems.length, works_total: activeTotal,
              truncated: false, next_cursor: page.next_cursor, as_of: page.as_of,
              read_at_unix_ms: page.readAt ?? now(),
            });
            works.push(...mapWorksFromQuery({ ...page, items: activeItems }).map((work) => ({
              ...work, workstream_id: stream.id,
            })));
            continue;
          }
          parts.push({
            workstream_id: stream.id, status: 'succeeded',
            works_enumerated: activeItems.length, works_total: activeTotal,
            truncated: page.truncated, next_cursor: page.next_cursor, as_of: page.as_of,
            read_at_unix_ms: page.readAt ?? now(),
          });
          works.push(...mapWorksFromQuery({ ...page, items: activeItems }).map((work) => ({
            ...work, workstream_id: stream.id,
          })));
        }
        if (parts.length > 0 && parts.every((part) => part.status === 'failed')) {
          // Nothing confirmed to retain: fail closed with the part's reason.
          return { ok: false, error: { code: parts[0].error_code, message: 'No authorized workstream could be read' },
            freshness: compositionFailedFreshness(parts[0].error_code, Date.now()) };
        }
        let capabilities;
        try {
          capabilities = await readOverviewCapabilities(project, req,
            AbortSignal.timeout(Math.max(1, Math.min(readTimeoutMs, deadlineAt - now()))),
            { cache: !forceFresh });
        } catch (error) {
          return { ok: false, error: { code: 'ReadTimeout', message: 'Capabilities read exceeded the composition deadline' },
            freshness: compositionFailedFreshness('ReadTimeout', Date.now()),
            ...trustMetadataForFailure(req, project, 'ReadTimeout') };
        }
        if (!capabilities || capabilities.status >= 400) {
          const failure = liveError(capabilities);
          return { ...failure, freshness: compositionFailedFreshness(failure.error.code, Date.now()),
            ...trustMetadataForFailure(req, project, failure.error.code) };
        }
        const identity = capabilities.json && (capabilities.json.data || capabilities.json).identity;
        const succeeded = parts.filter((part) => part.status === 'succeeded');
        const failed = parts.filter((part) => part.status === 'failed');
        // A total exists only when every enumerated part reported one and the
        // authorized scope itself was fully enumerated.
        const worksTotal = failed.length === 0 && !scopeCoverage.truncated
          && succeeded.every((part) => Number.isInteger(part.works_total))
          ? succeeded.reduce((sum, part) => sum + part.works_total, 0)
          : null;
        // One common revision only when every measured part agrees on it.
        // Live workstreams.list is a flat catalog without an envelope as_of.
        const triples = [...(streams.as_of ? [streams.as_of] : []), ...succeeded.map((part) => part.as_of)];
        const common = triples.length > 0 && triples.every((triple) => triple)
          && new Set(triples.map((triple) => JSON.stringify(triple))).size === 1
          ? triples[0]
          : null;
        const pageReadAt = Math.min(
          session.readAt ?? now(),
          scopeReadAt,
          capabilities.readAt ?? now(),
          ...parts.map((part) => part.read_at_unix_ms ?? now()),
        );
        const overviewFreshness = {
          report_received: { status: 'not_measured' },
          authoritative: common
            ? { status: 'measured', ...common }
            : { status: 'not_measured' },
          page_read: { status: 'measured', at_unix_ms: pageReadAt },
        };
        const overviewTrust = recordTrustMetadata(req, project, overviewFreshness);
        return {
          ok: true,
          identity: identity || null,
          project,
          works,
          ...(historicalWorks.length > 0 || includeHistorical ? { historicalWorks } : {}),
          workstreams: streams.items.map(({ id, external_key, title }) => ({ id, external_key, title })),
          members: TEAM.demoOrganization ? TEAM.demoOrganization.data.people
            .filter((member) => TEAM.demoOrganization.data.projects.find((item) => item.key === project)
              ?.member_person_ids.includes(member.person_id))
            .map((member) => ({ person_id: member.person_id, display_name: member.display_name,
              role: member.role, agents: member.agents.map((agent) => agent.client_name) })) : [],
          handoffs: TEAM.demoOrganization ? TEAM.demoOrganization.data.handoffs
            .filter((handoff) => handoff.project_id === project) : [],
          reviews: TEAM.demoOrganization ? TEAM.demoOrganization.data.tasks
            .filter((work) => work.project_id === project && work.delivery)
            .flatMap((work) => work.delivery.rounds.map((round) => ({
              round_id: round.round_id, work_key: work.work_id, status: round.state,
            }))) : [],
          coverage: {
            scope: scopeCoverage,
            streams: parts,
            works_enumerated: works.length,
            works_total: worksTotal,
            succeeded: succeeded.length,
            failed: failed.length,
            truncated: streams.truncated || succeeded.some((part) => part.truncated),
          },
          freshness: overviewFreshness,
          ...overviewTrust,
          schema: TEAM.demoOrganization ? 'awr-observer-demo-organization/v1' : 'awr-team-web-loop-live/v1',
          interaction_mode: 'mcp',
          ...(TEAM.live ? { mcp_url: publicUrl + '/v1/projects/' + encodeURIComponent(project) + '/mcp' } : {}),
          view_modes: ['team'],
          ...(!TEAM.teamBinding ? { session: {
            session_id: session.json && session.json.session_id,
            expires_at_ms: session.json && session.json.expires_at_ms,
          } } : {}),
        };
      }
      if (!TEAM.demoMode) {
        return { ok: false, error: { code: 'DemoDisabled', message: 'fixtures require demo mode' } };
      }
      const view = url.searchParams.get('view') === 'personal' ? 'personal-view.json' : 'team-view.json';
      const data = readFixture(view);
      const fixtureStreams = data.workstreams || [];
      return {
        ok: true,
        project: url.searchParams.get('project') || (data.projects[0] && data.projects[0].key),
        works: data.works,
        workstreams: fixtureStreams,
        members: data.members,
        handoffs: data.handoffs || [],
        reviews: data.reviews || [],
        coverage: {
          scope: { status: 'succeeded', enumerated: fixtureStreams.length, truncated: false,
            next_cursor: null, read_at_unix_ms: Date.now() },
          streams: fixtureStreams.map((stream) => ({
            workstream_id: stream.id, status: 'succeeded',
            works_enumerated: data.works.filter((work) => work.workstream_id === stream.id).length,
            works_total: data.works.filter((work) => work.workstream_id === stream.id).length,
            truncated: false, next_cursor: null, as_of: null, read_at_unix_ms: Date.now(),
          })),
          works_enumerated: data.works.length,
          works_total: data.works.length,
          succeeded: fixtureStreams.length,
          failed: 0,
          truncated: false,
        },
        freshness: {
          report_received: { status: 'not_measured' },
          authoritative: { status: 'not_measured' },
          page_read: { status: 'measured', at_unix_ms: Date.now() },
        },
        schema: data.schema,
      };
    },

    'GET /api/team/graph': async (url, _body, req, res) => {
      const project = url.searchParams.get('project');
      if (!project || project.length > 128 || [...url.searchParams.keys()].some((key) => key !== 'project')) {
        return { ok: false, error: { code: 'InvalidInput', message: 'One bounded project required' } };
      }
      if (!TEAM.live && !TEAM.demoOrganization) {
        if (!TEAM.demoMode) return { ok: false, error: { code: 'DemoDisabled', message: 'fixtures require demo mode' } };
        const data = readFixture('team-view.json');
        if (!data.projects.some((item) => item.key === project)) {
          return { ok: false, error: { code: 'NotFound', message: 'Project unavailable' } };
        }
        return {
          ok: true, project, demo: true, workstreams: data.workstreams || [],
          as_of: null, read_at_unix_ms: now(),
          items: data.works.map((work) => ({
            work_id: work.key, external_key: work.key, title: work.title,
            workstream_id: work.workstream_id, state: work.status || 'unknown',
            required_dependencies: (work.depends_on || []).filter((dep) => dep.visible !== false).map((dep) => dep.key),
            dependencies_complete: !(work.hidden_deps || []).length,
            owner: work.owner_person || work.agent || null, last_event_at: null, claims: [],
          })),
        };
      }
      const session = await readOverviewSession(req);
      applyProxiedCookies(res, session && session.setCookie);
      if (!session || session.status >= 400) return liveError(session);
      const deadlineAt = now() + overviewDeadlineMs;
      const streams = await queryAllPagesUncached(project, { op: 'workstreams.list' }, req, res,
        { pageTimeoutMs: readTimeoutMs, deadlineAt });
      if (streams.error) return { ok: false, error: streams.error };
      if (streams.truncated || streams.items.length !== streams.total) {
        return { ok: false, error: { code: 'ResponseTooLarge', message: 'Graph scope is incomplete' } };
      }
      const items = [];
      let asOf = null;
      for (const stream of streams.items) {
        const page = await queryAllPages(project, { op: 'work.graph', workstream_id: stream.id }, req, res,
          { pageTimeoutMs: readTimeoutMs, deadlineAt });
        if (page.error) return { ok: false, error: page.error };
        if (page.truncated || page.items.length !== page.total) {
          return { ok: false, error: { code: 'ResponseTooLarge', message: 'Graph work enumeration is incomplete' } };
        }
        if (!page.as_of || asOf && JSON.stringify(asOf) !== JSON.stringify(page.as_of)) {
          return { ok: false, error: { code: 'SourceChanged', message: 'Project changed while reading the graph; refresh' } };
        }
        asOf = page.as_of;
        for (const item of page.items) {
          if (item.structured_waits !== undefined && !validStructuredWaits(item.structured_waits)) {
            return { ok: false, error: { code: 'BadGateway', message: 'Invalid structured wait observation in graph' } };
          }
        }
        items.push(...page.items.map((item) => ({
          ...item,
          workstream_id: stream.id,
          structured_waits: mapStructuredWaits(item.structured_waits),
        })));
      }
      // Scope discovery has a bare list contract. Recheck its complete identity
      // after composing revision-bound work pages to catch grants or scope changes.
      const finalScope = await queryAllPagesUncached(project, { op: 'workstreams.list' }, req, res,
        { pageTimeoutMs: readTimeoutMs, deadlineAt });
      if (finalScope.error) return { ok: false, error: finalScope.error };
      const scopeIdentity = (list) => JSON.stringify(list.map(({ id, authority_version }) => [id, authority_version])
        .sort(([a], [b]) => a < b ? -1 : a > b ? 1 : 0));
      if (finalScope.truncated || finalScope.items.length !== finalScope.total
        || scopeIdentity(streams.items) !== scopeIdentity(finalScope.items)) {
        return { ok: false, error: { code: 'SourceChanged', message: 'Project scope changed while reading the graph; refresh' } };
      }
      return {
        ok: true, project, items, as_of: asOf, read_at_unix_ms: now(),
        workstreams: streams.items.map(({ id, external_key, title }) => ({ id, external_key, title })),
      };
    },

    'GET /api/team/inbox': async (url, _body, req, res) => {
      if (!TEAM.live && !TEAM.demoOrganization) return { ok: false, error: { code: 'Unsupported', message: 'Live Team coordination required' } };
      const project = url.searchParams.get('project'), cursor = url.searchParams.get('cursor');
      if (!isBoundedId(project) || (cursor != null && !isBoundedCursor(cursor))
        || [...url.searchParams.keys()].some(k => !['project', 'cursor'].includes(k) || url.searchParams.getAll(k).length !== 1))
        return { ok: false, error: { code: 'InvalidInput', message: 'Project and optional bounded inbox cursor required' },
          freshness: unmeasuredFreshness(Date.now()) };
      const reply = await inboxRead(project, { protocol_version: 1, op: 'work.inbox', limit: INBOX_PAGE_SIZE,
        ...(cursor == null ? {} : { cursor }) }, req, res, 65536);
      if (reply.ok && !validInboxPage(reply.result, cursor))
        return { ok: false, error: { code: 'BadGateway', message: 'Invalid current coordination page' },
          freshness: failedFreshness('BadGateway', Date.now()) };
      if (reply.ok) return { ...reply, freshness: readFreshness(reply.result, Date.now()) };
      return { ...reply, freshness: failedFreshness(reply.error.code, Date.now()) };
    },

    'POST /api/team/inbox-detail': async (_url, body, req, res) => {
      if (!TEAM.live && !TEAM.demoOrganization) return { ok: false, error: { code: 'Unsupported', message: 'Live Team coordination required' } };
      const input = asObject(body);
      if (!input || typeof input.project !== 'string' || !input.project || input.project.length > 128
        || !inboxSelector(input.query) || Object.keys(input).some(k => !['project', 'query'].includes(k)))
        return { ok: false, error: { code: 'InvalidInput', message: 'Project and an exact coordination read selector required' },
          freshness: unmeasuredFreshness(Date.now()) };
      // The upstream reauthorizes this read. No command, acknowledgement or provider lookup is issued.
      const reply = await inboxRead(input.project, input.query, req, res, 262144);
      if (reply.ok) {
        // One shared attribution semantics with the generic read route
        // (AWR-OBS-002); the coordination detail always pins its workstream.
        const attribution = readAttributionError(input.query, reply.result, { strictWorkstream: true });
        if (attribution) return { ok: false, error: attribution, freshness: failedFreshness(attribution.code, Date.now()) };
        return { ...reply, query: input.query, freshness: readFreshness(reply.result, Date.now()) };
      }
      return { ...reply, freshness: failedFreshness(reply.error.code, Date.now()) };
    },

    'GET /api/team/goals': async (url, _body, req, res) => {
      return goalReadRoute('goals.list', url, req, res);
    },
    'GET /api/team/goal': async (url, _body, req, res) => {
      return goalReadRoute('goal.inspect', url, req, res);
    },

    'GET /api/team/plans': async (url, _body, req, res) => {
      const allowed = new Set(['project', 'workstream_id', 'cursor', 'limit', 'max_context_bytes']);
      if ([...url.searchParams.keys()].some((key) => !allowed.has(key) || url.searchParams.getAll(key).length !== 1)) {
        return { ok: false, error: { code: 'InvalidInput', message: 'One bounded planning read required' },
          freshness: unmeasuredFreshness(Date.now()) };
      }
      const query = { protocol_version: 1, op: 'planning.candidates' };
      for (const key of ['workstream_id', 'cursor']) {
        if (url.searchParams.has(key)) query[key] = url.searchParams.get(key);
      }
      for (const key of ['limit', 'max_context_bytes']) {
        if (url.searchParams.has(key)) {
          const value = url.searchParams.get(key);
          query[key] = /^[1-9]\d*$/.test(value) ? Number(value) : null;
        }
      }
      return routes['POST /api/team/read'](url, { project: url.searchParams.get('project'), query }, req, res);
    },

    'GET /api/team/sources': async (url, _body, req, res) => {
      const allowed = new Set(['project', 'work_id', 'workstream_id', 'cursor', 'limit', 'max_context_bytes']);
      if ([...url.searchParams.keys()].some((key) => !allowed.has(key) || url.searchParams.getAll(key).length !== 1)) {
        return { ok: false, error: { code: 'InvalidInput', message: 'One bounded source read required' },
          freshness: unmeasuredFreshness(Date.now()) };
      }
      const query = { protocol_version: 1, op: 'sources.inspect' };
      for (const key of ['work_id', 'workstream_id', 'cursor']) {
        if (url.searchParams.has(key)) query[key] = url.searchParams.get(key);
      }
      for (const key of ['limit', 'max_context_bytes']) {
        if (url.searchParams.has(key)) {
          const value = url.searchParams.get(key);
          query[key] = /^[1-9]\d*$/.test(value) ? Number(value) : null;
        }
      }
      return routes['POST /api/team/read'](url, { project: url.searchParams.get('project'), query }, req, res);
    },

    'GET /api/team/document-history': async (url, _body, req, res) => {
      const allowed = new Set(['project', 'source_path', 'work_id', 'max_context_bytes']);
      if ([...url.searchParams.keys()].some((key) => !allowed.has(key) || url.searchParams.getAll(key).length !== 1)) {
        return { ok: false, error: { code: 'InvalidInput', message: 'One bounded document history read required' },
          freshness: unmeasuredFreshness(Date.now()) };
      }
      const query = { protocol_version: 1, op: 'document.history' };
      for (const key of ['source_path', 'work_id']) {
        if (url.searchParams.has(key)) query[key] = url.searchParams.get(key);
      }
      if (url.searchParams.has('max_context_bytes')) {
        const value = url.searchParams.get('max_context_bytes');
        query.max_context_bytes = /^[1-9]\d*$/.test(value) ? Number(value) : null;
      }
      return routes['POST /api/team/read'](url, { project: url.searchParams.get('project'), query }, req, res);
    },

    'GET /api/team/review-queue': async (url, _body, req, res) => {
      const allowed = new Set(['project', 'work_id', 'workstream_id', 'recipient_person_id', 'cursor', 'limit', 'max_context_bytes']);
      if ([...url.searchParams.keys()].some((key) => !allowed.has(key) || url.searchParams.getAll(key).length !== 1)) {
        return { ok: false, error: { code: 'InvalidInput', message: 'One bounded review queue read required' } };
      }
      const query = { protocol_version: 1, op: 'review.queue' };
      for (const key of ['work_id', 'workstream_id', 'recipient_person_id', 'cursor']) {
        if (url.searchParams.has(key)) query[key] = url.searchParams.get(key);
      }
      for (const key of ['limit', 'max_context_bytes']) {
        if (url.searchParams.has(key)) query[key] = /^[1-9]\d*$/.test(url.searchParams.get(key)) ? Number(url.searchParams.get(key)) : null;
      }
      return routes['POST /api/team/read'](url, { project: url.searchParams.get('project'), query }, req, res);
    },

    'GET /api/team/reviewers': async (url, _body, req, res) => {
      const allowed = new Set(['project', 'cursor', 'limit', 'max_context_bytes']);
      if ([...url.searchParams.keys()].some((key) => !allowed.has(key) || url.searchParams.getAll(key).length !== 1)) {
        return { ok: false, error: { code: 'InvalidInput', message: 'One bounded reviewer read required' } };
      }
      const query = { protocol_version: 1, op: 'team.reviewers' };
      if (url.searchParams.has('cursor')) query.cursor = url.searchParams.get('cursor');
      for (const key of ['limit', 'max_context_bytes']) {
        if (url.searchParams.has(key)) query[key] = /^[1-9]\d*$/.test(url.searchParams.get(key)) ? Number(url.searchParams.get(key)) : null;
      }
      return routes['POST /api/team/read'](url, { project: url.searchParams.get('project'), query }, req, res);
    },

    'GET /api/team/reviews': async (url, _body, req, res) => {
      const allowed = new Set(['project', 'work_id', 'session_id', 'workstream_id', 'cursor', 'limit', 'max_context_bytes']);
      if ([...url.searchParams.keys()].some((key) => !allowed.has(key) || url.searchParams.getAll(key).length !== 1)) {
        return { ok: false, error: { code: 'InvalidInput', message: 'One bounded review history read required' },
          freshness: unmeasuredFreshness(Date.now()) };
      }
      const query = { protocol_version: 1, op: 'review.rounds' };
      for (const key of ['work_id', 'session_id', 'workstream_id', 'cursor']) {
        if (url.searchParams.has(key)) query[key] = url.searchParams.get(key);
      }
      for (const key of ['limit', 'max_context_bytes']) {
        if (url.searchParams.has(key)) {
          const value = url.searchParams.get(key);
          query[key] = /^[1-9]\d*$/.test(value) ? Number(value) : null;
        }
      }
      return routes['POST /api/team/read'](url, { project: url.searchParams.get('project'), query }, req, res);
    },

    'GET /api/team/dependencies': async (url, _body, req, res) => {
      const allowed = new Set(['project', 'work_id', 'workstream_id', 'cursor', 'limit', 'max_context_bytes']);
      if ([...url.searchParams.keys()].some((key) => !allowed.has(key) || url.searchParams.getAll(key).length !== 1)) {
        return { ok: false, error: { code: 'InvalidInput', message: 'One bounded dependency read required' },
          freshness: unmeasuredFreshness(Date.now()) };
      }
      const query = { protocol_version: 1, op: 'dependencies.list' };
      for (const key of ['work_id', 'workstream_id', 'cursor']) {
        if (url.searchParams.has(key)) query[key] = url.searchParams.get(key);
      }
      for (const key of ['limit', 'max_context_bytes']) {
        if (url.searchParams.has(key)) {
          const value = url.searchParams.get(key);
          query[key] = /^[1-9]\d*$/.test(value) ? Number(value) : null;
        }
      }
      return routes['POST /api/team/read'](url, { project: url.searchParams.get('project'), query }, req, res);
    },

    'GET /api/team/usage': async (url, _body, req, res) => {
      if (!TEAM.live && !TEAM.demoOrganization) {
        return { ok: false, error: { code: 'Unsupported', message: 'Live Team coordination required' },
          freshness: unmeasuredFreshness(now()) };
      }
      const allowedParams = new Set(['project', 'workstream_id', 'work_id', 'member_actor_id', 'max_context_bytes']);
      const keys = [...url.searchParams.keys()];
      if (keys.some((key) => !allowedParams.has(key) || url.searchParams.getAll(key).length !== 1)) {
        return { ok: false, error: { code: 'InvalidInput', message: 'Invalid usage summary selector' },
          freshness: unmeasuredFreshness(now()) };
      }
      const project = url.searchParams.get('project');
      if (!isBoundedId(project)) {
        return { ok: false, error: { code: 'InvalidInput', message: 'One bounded project required' },
          freshness: unmeasuredFreshness(now()) };
      }
      const query = { protocol_version: 1, op: 'usage.summary' };
      for (const field of ['workstream_id', 'work_id', 'member_actor_id']) {
        if (url.searchParams.has(field)) query[field] = url.searchParams.get(field);
      }
      if (url.searchParams.has('max_context_bytes')) {
        const raw = url.searchParams.get('max_context_bytes');
        if (!/^[1-9]\d*$/.test(raw)) {
          return { ok: false, error: { code: 'InvalidInput', message: 'Selector max_context_bytes is out of bounds' },
            freshness: unmeasuredFreshness(now()) };
        }
        query.max_context_bytes = Number(raw);
      }
      return routes['POST /api/team/read'](url, { project, query }, req, res);
    },

    'GET /api/team/handoffs': async (url, _body, req, res) => {
      const allowed = new Set(['project', 'work_id', 'workstream_id', 'recipient_person_id', 'handoff_state', 'cursor', 'limit', 'max_context_bytes']);
      if ([...url.searchParams.keys()].some((key) => !allowed.has(key) || url.searchParams.getAll(key).length !== 1)) {
        return { ok: false, error: { code: 'InvalidInput', message: 'One bounded handoff read required' },
          freshness: unmeasuredFreshness(Date.now()) };
      }
      const query = { protocol_version: 1, op: 'handoff.list' };
      for (const key of ['work_id', 'workstream_id', 'recipient_person_id', 'handoff_state', 'cursor']) {
        if (url.searchParams.has(key)) query[key] = url.searchParams.get(key);
      }
      for (const key of ['limit', 'max_context_bytes']) {
        if (url.searchParams.has(key)) {
          const value = url.searchParams.get(key);
          query[key] = /^[1-9]\d*$/.test(value) ? Number(value) : null;
        }
      }
      return routes['POST /api/team/read'](url, { project: url.searchParams.get('project'), query }, req, res);
    },

    'GET /api/team/updates': async (url, _body, req, res) => {
      const allowed = new Set(['project', 'cursor', 'limit', 'max_context_bytes']);
      if ([...url.searchParams.keys()].some((key) => !allowed.has(key) || url.searchParams.getAll(key).length !== 1)) {
        return { ok: false, error: { code: 'InvalidInput', message: 'One bounded period updates read required' },
          freshness: unmeasuredFreshness(now()) };
      }
      const project = url.searchParams.get('project');
      if (!isBoundedId(project)) {
        return { ok: false, error: { code: 'InvalidInput', message: 'One bounded period updates read required' },
          freshness: unmeasuredFreshness(now()) };
      }
      const query = { protocol_version: 1, op: 'updates.list' };
      if (url.searchParams.has('cursor')) {
        const cursor = url.searchParams.get('cursor');
        if (!isBoundedCursor(cursor)) {
          return { ok: false, error: { code: 'InvalidInput', message: 'Selector cursor is invalid' },
            freshness: unmeasuredFreshness(now()) };
        }
        query.cursor = cursor;
      }
      for (const key of ['limit', 'max_context_bytes']) {
        if (url.searchParams.has(key)) {
          const value = url.searchParams.get(key);
          query[key] = /^[1-9]\d*$/.test(value) ? Number(value) : null;
        }
      }
      return routes['POST /api/team/read'](url, { project, query }, req, res);
    },

    'GET /api/team/update': async (url, _body, req, res) => {
      const allowed = new Set(['project', 'id']);
      if ([...url.searchParams.keys()].some((key) => !allowed.has(key) || url.searchParams.getAll(key).length !== 1)) {
        return { ok: false, error: { code: 'InvalidInput', message: 'Project and update identity required' },
          freshness: unmeasuredFreshness(now()) };
      }
      const project = url.searchParams.get('project');
      const id = url.searchParams.get('id');
      if (!isBoundedId(project) || !isBoundedId(id)) {
        return { ok: false, error: { code: 'InvalidInput', message: 'Project and update identity required' },
          freshness: unmeasuredFreshness(now()) };
      }
      return routes['POST /api/team/read'](url, {
        project,
        query: { protocol_version: 1, op: 'update.inspect', update_id: id },
      }, req, res);
    },

    'POST /api/team/read': async (_url, body, req, res) => {
      if (!TEAM.live && !TEAM.demoOrganization) return { ok: false, error: { code: 'Unsupported', message: 'Live Team coordination required' } };
      const input = asObject(body);
      if (!input || !isBoundedId(input.project)
        || Object.keys(input).some(k => !['project', 'query'].includes(k)))
        return { ok: false, error: { code: 'InvalidInput', message: 'Project and one bounded read query required' },
          freshness: unmeasuredFreshness(now()) };
      const checked = validateReadQuery(input.query, TEAM.demoOrganization ? DEMO_FUTURE_READ_OPS : null);
      if (checked.error) return { ok: false, error: checked.error, freshness: unmeasuredFreshness(now()) };
      // The upstream reauthorizes this read against the caller's own cookie
      // session; the adapter adds no identity and grants no authority itself.
      const maxBytes = READ_RESPONSE_LIMIT[input.query.op] || READ_RESPONSE_LIMIT.default;
      const reply = await inboxRead(input.project, input.query, req, res, maxBytes);
      if (reply.ok && !validReadResponse(reply.result, input.query.op, !!TEAM.demoOrganization && DEMO_FUTURE_READ_OPS.has(input.query.op)))
        return { ok: false, error: { code: 'BadGateway', message: 'Invalid Team read response' },
          freshness: failedFreshness('BadGateway', now()) };
      // One shared attribution semantics with the coordination detail route
      // (AWR-OBS-002): the response must belong to the requested
      // work/workstream/scope and must never grant execution. capabilities is
      // a flat discovery response and carries no attributable object.
      if (reply.ok && input.query.op !== 'capabilities') {
        const isPeriodUpdate = input.query.op === 'updates.list' || input.query.op === 'update.inspect';
        const returnedProjectId = reply.result?.data?.project_id;
        const expectedProjectId = (isPeriodUpdate && returnedProjectId && returnedProjectId !== input.project)
          ? await resolveExpectedProjectId(input.project, req)
          : null;
        const attribution = readAttributionError(input.query, reply.result, {
          strictWorkstream: false,
          project: input.project,
          expectedProjectId,
          demoFuture: !!TEAM.demoOrganization && DEMO_FUTURE_READ_OPS.has(input.query.op),
        });
        if (attribution) return { ok: false, error: attribution, freshness: failedFreshness(attribution.code, now()) };
      }
      if (reply.ok) {
        const isPeriodUpdate = input.query.op === 'updates.list' || input.query.op === 'update.inspect';
        if (isPeriodUpdate && reply.result?.data && typeof reply.result.data === 'object') {
          // Attribution above already verified data.project_id matches input.project
          // or its server-registered PG ULID; normalize to the route key for strict client validation.
          reply.result.data.project_id = input.project;
        }
        // Use the same report for the detail, attribution and freshness clock.
        const data = reply.result.data;
        if (input.query.op === 'work.snapshot' && data.observation) {
          data.observation = forDisplay(data.observation, data.runtime);
        } else if (input.query.op === 'work.observe') {
          reply.result.data = forDisplay(data);
        }
        const asOfClock = isPeriodUpdate ? (TEAM.demoOrganization ? 'read_at' : 'as_of') : null;
        const freshness = readFreshness(reply.result, now(), { asOfClock });
        const trust = recordTrustMetadata(req, input.project, freshness);
        return { ...reply, query: input.query, freshness, ...trust };
      }
      if (READ_AUTH_FAILURES.has(reply.error?.code)) clearOverviewCache(req);
      return {
        ...reply,
        freshness: failedFreshness(reply.error.code, now()),
        ...trustMetadataForFailure(req, input.project, reply.error?.code),
      };
    },

    'GET /api/team/work': async (url, _body, req, res) => {
      const result = await workDetail(url, req, res);
      // A failed detail read keeps its clocks: the planes that could not be
      // measured say failed with the error code instead of vanishing.
      if (result && result.ok === false && result.error && !result.freshness) {
        return { ...result, freshness: failedFreshness(result.error.code, Date.now()) };
      }
      return result;
    },
  };

  async function workDetail(url, req, res) {
    if (!TEAM.live && !TEAM.demoOrganization) return { ok: false, error: { code: 'Unsupported', message: 'Live Team detail required' } };
    const project = url.searchParams.get('project');
    const work = url.searchParams.get('work');
    const stream = url.searchParams.get('workstream');
    if (![project, work, stream].every(isBoundedId)
      || ['project', 'work', 'workstream', 'contract'].some((key) => url.searchParams.getAll(key).length > 1)
      || (url.searchParams.has('contract') && !isBoundedId(url.searchParams.get('contract')))) {
      return { ok: false, error: { code: 'InvalidInput', message: 'One project, work and workstream required' },
        freshness: unmeasuredFreshness(Date.now()) };
    }
    // Bound the entire detail read, including legacy fallback. This signal
    // is never applied to mutating commands with possibly unknown outcomes.
    const readSignal = AbortSignal.timeout(readTimeoutMs);
    const query = async op => {
      try { return await proxyTeam(`/v1/web/projects/${encodeURIComponent(project)}/query`, req, {
      protocol_version: 1, op, work_id: work, workstream_id: stream,
      ...(op === 'work.snapshot' ? { max_context_bytes: 262144 } : {}),
      }, 'POST', readSignal); } catch (error) {
        if (!readSignal.aborted) throw error;
        return { status: 504, json: { code: 'ReadTimeout', message: 'Scoped work detail timed out; retry this read' } };
      }
    };
    const unsupported = reply => [400, 501].includes(reply?.status)
      && (reply.json?.code === 'Unsupported' || reply.json?.error?.code === 'Unsupported');
    let upstream = await query('work.snapshot');
    applyProxiedCookies(res, upstream?.setCookie);
    const legacy = unsupported(upstream);
    if (legacy) upstream = await query('work.prepare');
    if (!upstream || upstream.status >= 400) return liveError(upstream);
    applyProxiedCookies(res, upstream.setCookie);
    const data = upstream.json && upstream.json.data;
    if (!data || data.work_id !== work || !data.visible_contract || upstream.json.workstream_id !== stream
      || !isBoundedId(data.contract_hash) || data.execution_authorized === true || upstream.json.execution_authorized === true) {
      return { ok: false, error: { code: 'BadGateway', message: 'Invalid scoped Team work detail' } };
    }
    const expected = url.searchParams.get('contract');
    if (expected && expected !== data.contract_hash) {
      return { ok: false, error: { code: 'SourceChanged', message: 'Work contract changed; refresh the overview' } };
    }
    const observed = legacy ? await query('work.observe') : upstream;
    if (!observed) return liveError(observed);
    if (legacy) applyProxiedCookies(res, observed.setCookie);
    let progress = { observation_available: false, observation_error: 'unsupported' };
    let snapshot = { consistency: 'unconfirmed_legacy' };
    if (observed.status >= 400) {
      if (!legacy || !unsupported(observed)) return liveError(observed);
    } else {
      const observation = legacy ? observed.json?.data : data.observation;
      if (!observation || observation.work_id !== work || observed.json.workstream_id !== stream
        || observation.execution_authorized === true || observed.json.execution_authorized === true
        || observation.contract_hash !== data.contract_hash || !Number.isFinite(observation.observed_at_unix_ms)) {
        return { ok: false, error: { code: legacy ? 'SourceChanged' : 'BadGateway', message: 'Invalid scoped observation; refresh the project' } };
      }
      if (!legacy) {
        const meta = data.snapshot, envelope = upstream.json;
        const fields = ['state', 'work_version', 'last_fence', 'recovery_blocked', 'selected_completion_id'];
        const validRuntime = value => value && !Array.isArray(value)
          && typeof value.state === 'string' && value.state
          && typeof value.work_version === 'string' && /^\d+$/.test(value.work_version)
          && typeof value.last_fence === 'string' && /^\d+$/.test(value.last_fence)
          && typeof value.recovery_blocked === 'boolean'
          && (value.selected_completion_id === null || typeof value.selected_completion_id === 'string');
        const runtimeMatches = data.runtime === null && observation.runtime === null
          || validRuntime(data.runtime) && validRuntime(observation.runtime)
            && fields.every(k => data.runtime[k] === observation.runtime[k]);
        if (meta?.version !== 1 || meta.consistency !== 'repeatable_read'
          || typeof meta.project_revision !== 'string' || !/^\d+$/.test(meta.project_revision)
          || meta.project_revision !== envelope.project_revision
          || typeof meta.source_snapshot_id !== 'string' || !meta.source_snapshot_id
          || meta.source_snapshot_id !== envelope.source_snapshot_id
          || typeof meta.coordinator_epoch !== 'string' || !meta.coordinator_epoch
          || meta.coordinator_epoch !== envelope.coordinator_epoch
          || meta.queried_at_unix_ms !== observation.observed_at_unix_ms
          || typeof data.context_complete !== 'boolean' || !runtimeMatches) {
          return { ok: false, error: { code: 'BadGateway', message: 'Invalid atomic Team snapshot' } };
        }
        snapshot = meta;
      }
      if (observation.structured_waits !== undefined && !validStructuredWaits(observation.structured_waits)) {
        return { ok: false, error: { code: 'BadGateway', message: 'Invalid structured wait observation' } };
      }
      if (observation.five_facts !== undefined && !validFiveFacts(observation.five_facts, work, data.contract_hash)) {
        return { ok: false, error: { code: 'BadGateway', message: 'Invalid five-fact projection in Team snapshot' } };
      }
      progress = mapObservation(observation);
      if (observation.five_facts !== undefined) {
        progress.five_facts = observation.five_facts;
      }
      progress.github = observeGithub.background(progress.pr_reference);
    }
    // prepare may omit its optional hint to respect the caller's byte budget.
    // Its required completeness fact still takes priority over observe advice.
    if (data.context_complete === false) {
      progress.guidance = data.guidance?.code === 'restore_context' ? data.guidance
        : { code: 'restore_context', action: { op: 'work.prepare', note: data.next_step || null } };
      progress.next_step = progress.guidance.action?.note || null;
    }
    const acceptance_evidence = mapAcceptanceEvidence(data.acceptance_evidence);
    if (!acceptance_evidence) {
      return { ok: false, error: { code: 'BadGateway', message: 'Invalid acceptance evidence in Team snapshot' } };
    }
    // Three clocks side by side (AWR-OBS-002): the caller's report receipt,
    // the service's own measurement and this page read — never substituted.
    const freshness = readFreshness(
      legacy ? (observed.json && observed.json.data ? observed.json : upstream.json) : upstream.json,
      Date.now());
    return { ok: true, freshness, work: {
      key: work, workstream_id: stream, contract_hash: data.contract_hash,
      detail_loaded: true, status: data.runtime ? data.runtime.state : null,
      runtime_available: Boolean(data.runtime),
      recovery_blocked: Boolean(data.runtime && data.runtime.recovery_blocked),
      acceptance: data.visible_contract.acceptance || [],
      acceptance_evidence,
      goals: data.visible_contract.goals || [],
      depends_on: (data.visible_contract.required_dependencies || []).map((key) => ({ key, visible: true })),
      dependency_export_unavailable: data.dependency_export_unavailable === true,
      context_complete: data.context_complete === true,
      completeness_reasons: data.completeness_reasons || [],
      next_step: data.next_step || null,
      execution_admission: data.execution_admission || 'not_evaluated',
      ...progress,
      snapshot,
    } };
  }

  Object.assign(routes, {
    'POST /api/team/directory': async (_url, body, req, res) => {
      const input = asObject(body);
      if (!input || Object.keys(input).some((key) => key !== 'project')
        || Object.hasOwn(input, 'project') && (typeof input.project !== 'string' || !input.project)) {
        return { ok: false, error: { code: 'InvalidInput' } };
      }
      if (!TEAM.live && !TEAM.demoOrganization) return { ok: false, error: { code: 'Unsupported' } };
      if (!Object.hasOwn(input, 'project')) {
        // Demo-only: there is no live organization-directory operation to proxy to.
        if (TEAM.demoOrganization?.variant !== 'canonical') return { ok: false, error: { code: 'Unsupported' } };
        return { ok: true, data: canonicalOrganizationDirectory(TEAM.demoOrganization.data) };
      }
      const generation = overviewCacheGeneration(req);
      const read = trackObservationRead(req, input.project);
      let upstream;
      try {
        upstream = await proxyTeam(`/v1/web/projects/${encodeURIComponent(input.project)}/directory/read`, req,
          { protocol_version: 1 }, 'POST');
      } finally {
        activeObservationReads.delete(read);
      }
      if (upstream && [404, 405].includes(upstream.status)) return { ok: false, error: { code: 'Unsupported' } };
      const denied = directoryAccessFailure(req, input.project, upstream);
      if (denied) {
        if (denied.error) clearOverviewCache(req);
        return { ok: false, error: denied.error ?? { code: 'Forbidden' } };
      }
      if (!upstream || upstream.status >= 400) return liveError(upstream);
      if (generation !== overviewCacheGeneration(req)) return { ok: false, error: { code: 'Unauthenticated' } };
      if (read.restricted.has('members')) return { ok: false, error: { code: 'Forbidden' } };
      const data = projectDirectory(upstream.json?.data);
      if (!data) return { ok: false, error: { code: 'BadGateway' } };
      applyProxiedCookies(res, upstream.setCookie);
      return { ok: true, data };
    },

    'POST /api/team/access': async (_url, body, req, res) => {
      if (!TEAM.live) return { ok: false, error: { code: 'Unsupported', message: 'Live Team access required' } };
      const input = asObject(body);
      if (!input || typeof input.project !== 'string' || !input.project ||
          !['inspect', 'preview', 'apply', 'outcome'].includes(input.operation) ||
          !input.payload || typeof input.payload !== 'object' || Array.isArray(input.payload)) {
        return { ok: false, error: { code: 'InvalidInput', message: 'Invalid access operation' } };
      }
      if (containsForbiddenAccessMaterial(input.payload)) {
        return { ok: false, error: { code: 'InvalidInput', message: 'Raw bearer credentials or forged authority fields are forbidden' } };
      }
      const upstream = await proxyTeam(`/v1/web/projects/${encodeURIComponent(input.project)}/access/${input.operation}`,
        req, input.payload, 'POST');
      if (!upstream || upstream.status >= 400) return liveError(upstream);
      applyProxiedCookies(res, upstream.setCookie);
      if (input.operation === 'apply') clearOverviewCache(req);
      return { ok: true, data: upstream.json };
    },

    'POST /api/team/access/inspect': async (_url, body, req, res) =>
      handleAccessRoute('inspect', body, req, res),

    'POST /api/team/access/preview': async (_url, body, req, res) =>
      handleAccessRoute('preview', body, req, res),

    'POST /api/team/access/apply': async (_url, body, req, res) =>
      handleAccessRoute('apply', body, req, res),

    'POST /api/team/access/outcome': async (_url, body, req, res) =>
      handleAccessRoute('outcome', body, req, res),

    'GET /api/team/events': async (url, _body, req, res) => {
      const project = url.searchParams.get('project');
      if (!isBoundedId(project)) {
        return { ok: false, error: { code: 'InvalidInput', message: 'Project required' } };
      }
      if (!TEAM.live || TEAM.teamBinding) {
        return { ok: false, error: { code: 'Unsupported', message: 'Live Team web session required for event streaming' } };
      }
      const target = new URL(
        `${String(TEAM.url).replace(/\/$/, '')}/v1/web/projects/${encodeURIComponent(project)}/events`,
      );
      const transport = target.protocol === 'https:' ? https : http;
      const upstreamHeaders = {
        accept: 'text/event-stream',
        'x-awr-web': '1',
        origin: `http://127.0.0.1:${TEAM.port}`,
      };
      if (req.headers && req.headers.cookie) upstreamHeaders.cookie = req.headers.cookie;

      await new Promise((resolve) => {
        let settled = false;
        const finish = () => {
          if (settled) return;
          settled = true;
          resolve();
        };

        const upstreamReq = transport.request(
          target,
          { method: 'GET', headers: upstreamHeaders },
          (upstreamRes) => {
            const status = upstreamRes.statusCode || 502;
            if (status >= 400) {
              const chunks = [];
              let total = 0;
              upstreamRes.on('data', (chunk) => {
                total += chunk.length;
                if (total <= 16384) chunks.push(chunk);
              });
              upstreamRes.on('end', () => {
                let json = null;
                try {
                  json = JSON.parse(Buffer.concat(chunks).toString('utf8'));
                } catch {
                  json = null;
                }
                if (status === 401 || status === 403) clearOverviewCache(req);
                if (!res.headersSent) {
                  res.writeHead(status, {
                    'content-type': 'application/json; charset=utf-8',
                    'cache-control': 'no-store',
                  });
                }
                if (!res.writableEnded) {
                  res.end(JSON.stringify(liveError({ status, json })));
                }
                finish();
              });
              upstreamRes.on('error', () => {
                if (!res.writableEnded) res.end();
                finish();
              });
              return;
            }

            if (!res.headersSent) {
              res.writeHead(200, {
                'content-type': 'text/event-stream; charset=utf-8',
                'cache-control': 'no-store',
                'x-accel-buffering': 'no',
                connection: 'keep-alive',
              });
              if (typeof res.flushHeaders === 'function') res.flushHeaders();
            }

            const releaseSse = registerActiveSse(req, project);
            const parser = createSseFrameParser((frame) => {
              if (frame.event === 'revoked') {
                clearOverviewCache(req);
                if (!res.writableEnded) res.write(`${frame.rawFrame}\n\n`);
                return;
              }
              if (frame.event === 'change') {
                const payload = frame.data && typeof frame.data === 'object' && !Array.isArray(frame.data)
                  ? frame.data : null;
                const eventProject = typeof payload?.project === 'string' && payload.project
                  ? payload.project : project;
                const projectRevision = parseNumericRevision(payload?.project_revision);
                const workId = typeof payload?.work_id === 'string' && payload.work_id
                  ? payload.work_id : null;
                invalidateProjectOverviewCache(req, eventProject, projectRevision);
                if (!res.writableEnded) {
                  if (payload) {
                    const structured = {
                      ...payload,
                      project: eventProject,
                      ...(projectRevision ? { project_revision: projectRevision } : {}),
                      ...(workId ? { work_id: workId } : {}),
                    };
                    res.write(`event: change\ndata: ${JSON.stringify(structured)}\n\n`);
                  } else {
                    res.write(`${frame.rawFrame}\n\n`);
                  }
                }
                return;
              }
              if (!res.writableEnded) res.write(`${frame.rawFrame}\n\n`);
            });

            upstreamRes.on('data', (chunk) => {
              parser.push(chunk);
            });
            upstreamRes.on('end', () => {
              parser.end();
              releaseSse();
              if (!res.writableEnded) res.end();
              finish();
            });
            upstreamRes.on('error', () => {
              releaseSse();
              if (!res.writableEnded) res.end();
              finish();
            });
            req.once('close', releaseSse);
          },
        );

        upstreamReq.on('error', () => {
          if (!res.headersSent) {
            res.writeHead(502, {
              'content-type': 'application/json; charset=utf-8',
              'cache-control': 'no-store',
            });
            res.end(JSON.stringify({ ok: false, error: { code: 'BadGateway', message: 'Live event stream unavailable' } }));
          } else if (!res.writableEnded) {
            res.end();
          }
          finish();
        });

        req.on('close', () => {
          upstreamReq.destroy();
          finish();
        });

        upstreamReq.end();
      });
      return null;
    },

    'GET /api/team/activity': async (url, _body, req, res) => {
      if (!TEAM.live && !TEAM.demoOrganization) return { ok: false, error: { code: 'Unsupported', message: 'Live Team audit required' } };
      const project = url.searchParams.get('project');
      const kind = url.searchParams.get('kind');
      if (!project || !['requests', 'development'].includes(kind)) {
        return { ok: false, error: { code: 'InvalidInput', message: 'Project and activity kind required' } };
      }
      const query = { protocol_version: 1, op: 'audit.' + kind, limit: 50 };
      for (const key of ['cursor', 'member_actor_id', 'work_id']) {
        const value = url.searchParams.get(key);
        if (value) query[key] = value;
      }
      const upstream = await proxyTeam(`/v1/web/projects/${encodeURIComponent(project)}/query`, req, query, 'POST');
      if (!upstream || upstream.status >= 400) return liveError(upstream);
      applyProxiedCookies(res, upstream.setCookie);
      const rawData = upstream.json.data || upstream.json;
      return { ok: true, data: rawData };
    },

    'POST /api/team/connections/list': async (_url, body, req, res) => {
      const parsed = asObject(body);
      if (!parsed || Object.keys(parsed).some((key) => !['project', 'cursor', 'limit'].includes(key))) {
        return { ok: false, error: { code: 'InvalidInput' } };
      }
      const organization = !Object.hasOwn(parsed, 'project');
      if (!organization && (typeof parsed.project !== 'string' || !parsed.project)) {
        return { ok: false, error: { code: 'InvalidInput' } };
      }
      if (!TEAM.live && !TEAM.demoOrganization) return { ok: false, error: { code: 'Unsupported' } };
      if (organization && TEAM.demoOrganization?.variant !== 'canonical') return { ok: false, error: { code: 'Unsupported' } };
      const { project, ...page } = parsed;
      const upstream = organization ? TEAM.demoOrganization.connections(null, page)
        : await proxyTeam(`/v1/web/projects/${encodeURIComponent(project)}/connections/list`, req,
          { protocol_version: 1, ...page }, 'POST');
      if (!upstream || upstream.status >= 400) return liveError(upstream);
      const data = upstream.json?.data;
      const reference = /^(agent|browser|access)_[a-f0-9]{64}$/;
      const limit = Number.isInteger(page.limit) ? page.limit : 50;
      const validItems = Array.isArray(data?.items) && data.items.length <= limit && data.items.every((item) =>
        item && reference.test(item.connection_id) && ['agent', 'browser', 'shared_access'].includes(item.kind)
        && ['active', 'revoked'].includes(item.state) && typeof item.can_revoke === 'boolean'
        && ['connection', 'connection_family', 'shared_project_access', 'shared_account_access'].includes(item.revocation_scope)
        && ['created_at_ms', 'expires_at_ms', 'last_seen_ms', 'revoked_at_ms'].every((field) =>
          item[field] == null || (Number.isSafeInteger(item[field]) && item[field] >= 0)));
      if (!validItems || !(data.next_cursor === null || reference.test(data.next_cursor))) {
        return { ok: false, error: { code: 'BadGateway' } };
      }
      const fields = ['connection_id', 'kind', 'client_name', 'state', 'can_revoke', 'revocation_scope',
        'created_at_ms', 'expires_at_ms', 'last_seen_ms', 'revoked_at_ms', 'is_current'];
      const items = data.items.map((item) => Object.fromEntries(fields.filter((key) => Object.hasOwn(item, key)).map((key) => [key, item[key]])));
      applyProxiedCookies(res, upstream.setCookie);
      return { ok: true, data: { items, next_cursor: data.next_cursor } };
    },

    'POST /api/team/connections/revoke': async (_url, body, req, res) => {
      const parsed = asObject(body);
      if (!parsed || typeof parsed.project !== 'string' || !parsed.project
        || typeof parsed.connection_id !== 'string' || !/^(agent|browser|access)_[a-f0-9]{64}$/.test(parsed.connection_id)
        || Object.keys(parsed).some((key) => !['project', 'connection_id'].includes(key))) {
        return { ok: false, error: { code: 'InvalidInput' } };
      }
      if (!TEAM.live && !TEAM.demoOrganization) return { ok: false, error: { code: 'Unsupported' } };
      clearOverviewCache(req);
      const upstream = await proxyTeam(`/v1/web/projects/${encodeURIComponent(parsed.project)}/connections/revoke`, req,
        { protocol_version: 1, connection_id: parsed.connection_id }, 'POST');
      if (!upstream || upstream.status >= 400) return liveError(upstream);
      const data = upstream.json?.data;
      if (data?.connection_id !== parsed.connection_id || data.state !== 'revoked'
        || (data.ends_current != null && typeof data.ends_current !== 'boolean')) {
        return { ok: false, error: { code: 'BadGateway' } };
      }
      applyProxiedCookies(res, upstream.setCookie);
      return { ok: true, data: { connection_id: data.connection_id, state: data.state, ends_current: data.ends_current === true } };
    },

    'GET /api/team/auth/session': async (_url, _body, req, res) => {
      if (TEAM.live) {
        const unavailable = { ok: false, error: { code: 'SessionCheckUnavailable', message: 'Sign-in could not be checked.' } };
        try {
          const session = await readOverviewSession(req, AbortSignal.timeout(Math.min(readTimeoutMs, 7000)));
          // Only an explicit absence or expiry of a browser session warrants a login prompt.
          // A local binding cannot be repaired by entering a browser credential.
          if (!TEAM.teamBinding && session?.status === 401
            && ['Unauthenticated', 'SessionExpired'].includes(session.json?.code ?? session.json?.error)) {
            return { ok: true, mode: 'live', authenticated: false };
          }
          if (session?.status !== 200 || session.json?.ok === false
            || (TEAM.teamBinding ? session.json?.ok !== true
              : !isBoundedId(session.json?.session_id) || !Number.isFinite(session.json?.expires_at_ms))) {
            clearOverviewCache(req);
            return unavailable;
          }
          applyProxiedCookies(res, session.setCookie);
          return { ok: true, mode: 'live', authenticated: true };
        } catch {
          clearOverviewCache(req);
          return unavailable;
        }
      }
      if (!TEAM.demoMode) {
        return { ok: false, error: { code: 'DemoDisabled', message: 'fixtures require demo mode' } };
      }
      return { ok: true, mode: 'demo', authenticated: true };
    },

    'GET /api/team/auth/providers': async (_url, _body, req, res) => {
      if (!TEAM.live || TEAM.teamBinding) {
        return { ok: true, providers: [] };
      }
      try {
        const proxied = await proxyTeam('/v1/web/auth/providers', req, null, 'GET');
        if (!proxied || proxied.status >= 400 || !Array.isArray(proxied.json?.providers)) {
          return { ok: true, providers: [] };
        }
        applyProxiedCookies(res, proxied.setCookie);
        const providers = [];
        for (const entry of proxied.json.providers) {
          const id = typeof entry?.id === 'string' ? entry.id.trim() : '';
          const kind = entry?.kind;
          const displayName = typeof entry?.display_name === 'string' ? entry.display_name.trim() : '';
          if (
            !/^[a-z0-9][a-z0-9_-]{0,31}$/.test(id)
            || (kind !== 'oidc' && kind !== 'github')
            || !displayName
            || displayName.length > 80
          ) {
            continue;
          }
          providers.push({
            id,
            kind,
            display_name: displayName,
            start_path: `/api/team/auth/sso/start?provider=${encodeURIComponent(id)}`,
          });
        }
        return { ok: true, providers };
      } catch {
        return { ok: true, providers: [] };
      }
    },

    'GET /api/team/auth/sso/start': async (url, _body, _req, res) => {
      const sendRedirect = (location) => {
        const headers = { location, 'cache-control': 'no-store' };
        const cookie = res.getHeader('set-cookie');
        if (cookie) headers['set-cookie'] = cookie;
        res.writeHead(302, headers);
        res.end();
        return null;
      };
      const provider = String(url.searchParams.get('provider') || '').trim();
      if (!TEAM.live || TEAM.teamBinding || !/^[a-z0-9][a-z0-9_-]{0,31}$/.test(provider)) {
        return sendRedirect('/account?sso_error=sso_unavailable');
      }
      const rawReturnTo = String(url.searchParams.get('return_to') || '').trim();
      const safeReturnTo =
        rawReturnTo.startsWith('/')
        && !rawReturnTo.startsWith('//')
        && !rawReturnTo.includes('\\')
        && rawReturnTo.length <= 256
        && !/[\x00-\x1f\x7f]/.test(rawReturnTo)
          ? rawReturnTo
          : '/workbench';
      const upstreamUrl =
        `${String(TEAM.url).replace(/\/$/, '')}/v1/web/auth/sso/${encodeURIComponent(provider)}/start`
        + `?return_to=${encodeURIComponent(safeReturnTo)}`;
      try {
        const upstream = await upstreamClient.request(upstreamUrl, {
          method: 'GET',
          signal: AbortSignal.timeout(WEB_OPERATION_TIMEOUT_MS),
          headers: {
            'x-awr-web': '1',
            origin: `http://127.0.0.1:${TEAM.port}`,
          },
          redirect: 'manual',
        });
        const location = upstream.headers.get('location') || '';
        if (upstream.status >= 300 && upstream.status < 400 && location) {
          let allowed = false;
          if (location.startsWith('/') && !location.startsWith('//') && !location.includes('\\')) {
            allowed = true;
          } else {
            try {
              const parsedLoc = new URL(location);
              const isLoopback = ['127.0.0.1', 'localhost', '::1', '[::1]'].includes(parsedLoc.hostname);
              if (parsedLoc.protocol === 'https:' || (parsedLoc.protocol === 'http:' && isLoopback)) {
                allowed = true;
              }
            } catch {
              allowed = false;
            }
          }
          if (allowed) {
            return sendRedirect(location);
          }
        }
      } catch {
        // Fall through to safe error redirect on upstream transport failure.
      }
      return sendRedirect('/account?sso_error=sso_unavailable');
    },

    'GET /api/team/auth/sso/callback': async (url, _body, req, res) => {
      const sendRedirect = (location) => {
        const headers = { location, 'cache-control': 'no-store' };
        const cookie = res.getHeader('set-cookie');
        if (cookie) headers['set-cookie'] = cookie;
        res.writeHead(302, headers);
        res.end();
        return null;
      };
      const pathMatch = /^\/api\/team\/auth\/sso\/callback\/([a-z0-9][a-z0-9_-]{0,31})$/.exec(url.pathname);
      const provider = pathMatch ? pathMatch[1] : String(url.searchParams.get('provider') || '').trim();
      if (!TEAM.live || TEAM.teamBinding || !/^[a-z0-9][a-z0-9_-]{0,31}$/.test(provider)) {
        return sendRedirect('/account?sso_error=sso_unavailable');
      }
      const upstreamQuery = new URLSearchParams();
      for (const key of ['code', 'state', 'error', 'error_description']) {
        const val = url.searchParams.get(key);
        if (val != null) upstreamQuery.set(key, val);
      }
      const querySuffix = upstreamQuery.toString();
      const upstreamUrl =
        `${String(TEAM.url).replace(/\/$/, '')}/v1/web/auth/sso/${encodeURIComponent(provider)}/callback`
        + (querySuffix ? `?${querySuffix}` : '');
      try {
        const upstream = await upstreamClient.request(upstreamUrl, {
          method: 'GET',
          signal: AbortSignal.timeout(WEB_OPERATION_TIMEOUT_MS),
          headers: {
            'x-awr-web': '1',
            origin: `http://127.0.0.1:${TEAM.port}`,
          },
          redirect: 'manual',
        });
        const setCookie =
          typeof upstream.headers.getSetCookie === 'function' ? upstream.headers.getSetCookie() : [];
        if (setCookie.length > 0) {
          clearOverviewCache(req);
          applyProxiedCookies(res, setCookie);
        }
        const rawLocation = upstream.headers.get('location') || '';
        let safeTarget = setCookie.length > 0 ? '/workbench' : '/account?sso_error=sso_unavailable';
        if (upstream.status >= 300 && upstream.status < 400 && rawLocation) {
          let candidate = '';
          if (rawLocation.startsWith('/') && !rawLocation.startsWith('//')) {
            candidate = rawLocation;
          } else {
            try {
              const parsedLoc = new URL(rawLocation);
              if (parsedLoc.protocol === 'https:' || parsedLoc.protocol === 'http:') {
                candidate = `${parsedLoc.pathname}${parsedLoc.search}`;
              }
            } catch {
              candidate = '';
            }
          }
          if (
            candidate.startsWith('/')
            && !candidate.startsWith('//')
            && !candidate.includes('\\')
            && !/[\x00-\x1f\x7f]/.test(candidate)
            && candidate.length <= 512
          ) {
            safeTarget = candidate;
          }
        }
        return sendRedirect(safeTarget);
      } catch {
        return sendRedirect('/account?sso_error=sso_unavailable');
      }
    },

    'POST /api/team/login': async (_url, body, req, res) => {
      if (TEAM.live) {
        const proxied = await proxyTeam('/v1/web/login', req, body, 'POST');
        if (!proxied) {
          return { ok: false, error: { code: 'BadGateway', message: 'live proxy unavailable' } };
        }
        applyProxiedCookies(res, proxied.setCookie);
        if (proxied.status >= 400) return liveError(proxied);
        return proxied.json;
      }
      if (!TEAM.demoMode) {
        return { ok: false, error: { code: 'DemoDisabled', message: 'fixtures require demo mode' } };
      }
      const parsed = asObject(body);
      if (!parsed) {
        return { ok: false, error: { code: 'InvalidInput', message: 'invalid login' } };
      }
      if (!parsed.bearer || typeof parsed.bearer !== 'string' || parsed.bearer.length < 8) {
        return { ok: false, error: { code: 'Forbidden', message: 'access denied' } };
      }
      const id = 'ws_demo_' + Date.now().toString(36);
      const session = {
        session_id: id,
        bearer_present: true,
        expires_at_ms: Date.now() + 8 * 3600 * 1000,
        revoked: false,
      };
      TEAM.sessions.set(id, session);
      res.setHeader('set-cookie', demoSessionCookie(id));
      return {
        ok: true,
        protocol: 'awr-team-web-entry',
        protocol_version: 1,
        session_id: id,
        expires_at_ms: session.expires_at_ms,
        auth: { kind: 'http_only_cookie', bearer_in_page: false },
      };
    },

    'POST /api/team/logout': async (_url, _body, req, res) => {
      clearOverviewCache(req);
      if (TEAM.live) {
        const proxied = await proxyTeam('/v1/web/logout', req, '{}', 'POST');
        if (!proxied) {
          return { ok: false, error: { code: 'BadGateway', message: 'live proxy unavailable' } };
        }
        applyProxiedCookies(res, proxied.setCookie);
        if (proxied.status >= 400) return liveError(proxied);
        return proxied.json;
      }
      const id = parseTeamCookie(req);
      if (id && TEAM.sessions.has(id)) TEAM.sessions.get(id).revoked = true;
      res.setHeader(
        'set-cookie',
        `awr_web_session=; HttpOnly; Path=${OWNED_COOKIE_PATH}; SameSite=Strict; Max-Age=0`
      );
      return { ok: true, logged_out: true };
    },

    'POST /api/team/session/revoke': async (_url, body, req, res) => {
      clearOverviewCache(req);
      if (TEAM.live) {
        const proxied = await proxyTeam('/v1/web/session/revoke', req, body, 'POST');
        if (!proxied) {
          return { ok: false, error: { code: 'BadGateway', message: 'live proxy unavailable' } };
        }
        applyProxiedCookies(res, proxied.setCookie);
        if (proxied.status >= 400) return liveError(proxied);
        return proxied.json;
      }
      const id = parseTeamCookie(req);
      if (id && TEAM.sessions.has(id)) TEAM.sessions.get(id).revoked = true;
      for (const s of TEAM.sessions.values()) s.revoked = true;
      res.setHeader(
        'set-cookie',
        `awr_web_session=; HttpOnly; Path=${OWNED_COOKIE_PATH}; SameSite=Strict; Max-Age=0`
      );
      return { ok: true, revoked: [{ scope: 'all_mine' }] };
    },
  });

  async function liveTeamPost(project, suffix, payload, req, res) {
    const proxied = await proxyTeam(
      `/v1/web/projects/${encodeURIComponent(project)}/${suffix}`,
      req,
      payload,
      'POST'
    );
    if (!proxied) {
      return { ok: false, error: { code: 'BadGateway', message: 'live proxy unavailable' } };
    }
    applyProxiedCookies(res, proxied.setCookie);
    if (proxied.status >= 400) return liveError(proxied);
    return { ok: true, json: proxied.json || {} };
  }

  Object.assign(routes, {
    'POST /api/team/updates/record': async (_url, body, req, res) => {
      const parsed = asObject(body);
      if (!parsed) {
        return { ok: false, error: { code: 'InvalidInput', message: 'invalid update record request' } };
      }
      const project = typeof parsed.project === 'string' && parsed.project.trim() ? parsed.project.trim() : null;
      const requestId = typeof parsed.request_id === 'string' && parsed.request_id.trim() ? parsed.request_id.trim() : null;
      const periodKind = parsed.period_kind;
      const periodKey = typeof parsed.period_key === 'string' ? parsed.period_key.trim() : '';
      const startsOn = typeof parsed.starts_on === 'string' ? parsed.starts_on.trim() : '';
      const endsOn = typeof parsed.ends_on === 'string' ? parsed.ends_on.trim() : '';
      const status = parsed.status;
      const summary = typeof parsed.summary === 'string' ? parsed.summary.trim() : '';
      if (
        !project
        || !requestId
        || (periodKind !== 'week' && periodKind !== 'month')
        || !periodKey
        || !/^\d{4}-\d{2}-\d{2}$/.test(startsOn)
        || !/^\d{4}-\d{2}-\d{2}$/.test(endsOn)
        || endsOn < startsOn
        || !['ok', 'risk', 'off'].includes(status)
        || !summary
        || [...summary].length > 200
      ) {
        return { ok: false, error: { code: 'InvalidInput', message: 'invalid periodic update fields' } };
      }
      if (TEAM.live) {
        const session = await readOverviewSession(req);
        if (!session) {
          return { ok: false, error: { code: 'BadGateway', message: 'live proxy unavailable' } };
        }
        applyProxiedCookies(res, session.setCookie);
        if (session.status >= 400) return liveError(session);
        const posted = await liveTeamPost(project, 'updates/record', {
          protocol_version: 1,
          request_id: requestId,
          period_kind: periodKind,
          period_key: periodKey,
          starts_on: startsOn,
          ends_on: endsOn,
          status,
          summary,
        }, req, res);
        if (!posted.ok) return posted;
        overviewCache.clear();
        const upstream = posted.json || {};
        return {
          ok: true,
          replayed: Boolean(upstream.replayed),
          receipt: upstream.receipt || null,
          update_id: upstream.receipt?.update_id || null,
          upstream,
        };
      }
      if (!TEAM.demoMode) {
        return { ok: false, error: { code: 'DemoDisabled', message: 'fixtures require demo mode' } };
      }
      return { ok: false, error: { code: 'Unsupported', message: 'The observation demo is read-only' } };
    },

    // Legacy tabs may hold obsolete or ambiguous selections. Reject before
    // preparation: even opening a work session is a mutation.
    'POST /api/team/action': async () => ({
      ok: false,
      error: { code: 'Unsupported', message: 'Use your authorized assistant for work actions.' },
    }),
  });

  return {
    TEAM,
    routes,
    cacheSize: () => overviewCache.size,
    readFixture,
    teamAuth,
    rewriteOwnedCookiePath,
    OWNED_COOKIE_PATH,
    UPSTREAM_COOKIE_PATH,
  };
}

module.exports = {
  createTeamBridge, rewriteOwnedCookiePath, READ_OPS, READ_DEFERRED_OPS, READ_ECHOES, readFreshness,
  readAttributionError, overviewTaskFromList, overviewMemberFromDirectory,
  parseSseFrame, createSseFrameParser,
};
