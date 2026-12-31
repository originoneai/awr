'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const http = require('node:http');
const path = require('node:path');
const { createServer } = require('vite');
const upstreamClient = require('../server/upstream');
const { createTeamBridge, overviewTaskFromList } = require('../server/team-bridge');

const REAL_OVERVIEW = require('../src/test-fixtures/overview/overview-works-run09.json');
const REAL_REPORTS = require('../src/test-fixtures/work-state/progress-reports-run09.json');
const REAL_SNAPSHOTS = require('../src/test-fixtures/work-state/snapshots-run09.json');
const REAL_ACTIVITY = require('../src/test-fixtures/activity/service-audit-development-run09.json');
const QUEUE_SAMPLES = Object.fromEntries(['review.queue', 'team.reviewers'].map((op) => [op, require(`./fixtures/review-queue/${op}.json`)]));
const CAPABILITIES_SAMPLE = require('./fixtures/capabilities-web-read.json');
// The default upstream implements per-work review reads. Tests providing
// project-wide list replies advertise the current server's capabilities.
const LEGACY_CAPABILITIES = {
  ...CAPABILITIES_SAMPLE,
  queries: CAPABILITIES_SAMPLE.queries.filter((op) => !['review.rounds.list', 'approvals.list'].includes(op)),
};
const COOKIE = 'awr_web_session=synthetic-overview-reader';
const AT = Date.now();
const STREAM = REAL_OVERVIEW.workstreams[0].id;
const WORK = REAL_OVERVIEW.works[0].key;
const REPORT = REAL_REPORTS['api-in-review-owned-by-other'];
const SNAPSHOT = REAL_SNAPSHOTS['api-in-review-owned-by-other'];

function field(value, at = AT) {
  return { value, as_of_unix_ms: value == null ? null : at, reason: null };
}

function realWorkListItem() {
  // Verbatim run09 values retained in the public extracts. The archive has no raw
  // work.list envelope (样本里没有); only its operation plumbing is synthetic.
  return {
    work_id: WORK,
    title: REAL_OVERVIEW.works[0].title,
    workstream_id: STREAM,
    summary: {
      version: 1,
      // Owner, outcome, acceptance, integration and external-wait fields are not
      // in the retained real list sample (样本里没有), so they are not invented.
      phase: field(REPORT.phase, REPORT.reported_at_unix_ms),
      runtime: field(SNAPSHOT.runtime.state),
      report: field({ origin: REPORT.origin, contract_matches_current: REPORT.contract_matches_current,
        stale: REPORT.stale }, REPORT.reported_at_unix_ms),
    },
  };
}

function envelope(state, query) {
  return {
    protocol_version: 1,
    scope_id: 'main',
    coordinator_epoch: 'synthetic-epoch',
    source_snapshot_id: 'synthetic-source',
    project_revision: state.revision,
    ...(query.workstream_id ? { workstream_id: query.workstream_id, authority_version: '1' } : {}),
    ...(query.op === 'decisions.list' ? { selection_basis: query.work_id ? 'work' : query.workstream_id ? 'explicit' : 'project' } : {}),
  };
}

function asOf(state, extra = {}) {
  return { at_unix_ms: AT, source_snapshot_id: 'synthetic-source', project_revision: state.revision, ...extra };
}

function emptyList(state, query) {
  const common = { items: [], total: 0, next_cursor: null, truncated: false, execution_authorized: false };
  if (query.op === 'decisions.list') return { ...common, work_id: null, decision_id: null, decision_state: 'all', as_of: asOf(state) };
  if (query.op === 'dependencies.list') return { ...common, work_id: null, count_scope: 'authorized_matches',
    count_limited: true, hidden_count: null, as_of: asOf(state) };
  if (query.op === 'handoff.list') return { ...common, work_id: null, recipient_person_id: null, handoff_state: 'all',
    count_scope: 'authorized_matches', count_limited: true, hidden_count: null, as_of: asOf(state, { handoffs_revision: 'a'.repeat(32) }) };
  if (query.op === 'review.rounds') return { ...common, work_id: query.work_id, as_of: asOf(state, { rounds_revision: 'b'.repeat(32) }) };
  throw new Error(`No empty-list shape for ${query.op}`);
}

function activityReply(state, { cursor = null, total = REAL_ACTIVITY.data.items.length, scope = 'project' } = {}) {
  return {
    ...envelope(state, { op: 'audit.development' }),
    data: {
      items: REAL_ACTIVITY.data.items,
      total,
      next_cursor: cursor,
      truncated: cursor !== null,
      development_source: REAL_ACTIVITY.data.development_source,
      chat_text_collected: false,
      tool_io_collected: false,
      request_retention: REAL_ACTIVITY.data.request_retention,
      scope,
      unknown_means: REAL_ACTIVITY.data.unknown_means,
      execution_authorized: false,
      as_of: asOf(state),
    },
  };
}

function defaultReply(query, state) {
  if (query.op === 'session') return { body: { session_id: 'synthetic-overview-reader', expires_at_ms: Date.now() + 3600000 } };
  if (query.op === 'directory.read') return { body: { data: {
    // No verbatim directory reply exists in the archive (样本里没有).
    project_id: 'portal', configured: false, version: '0', updated_at_ms: null,
    plan: { organization: null, departments: [], project_department_ids: [], members: [] }, members: [],
  } } };
  if (query.op === 'capabilities') {
    const body = { ...LEGACY_CAPABILITIES, identity: { ...LEGACY_CAPABILITIES.identity } };
    delete body.identity.person_id;
    delete body.identity.person_display_name;
    return { body };
  }
  if (query.op === 'workstreams.list') return { body: {
    items: REAL_OVERVIEW.workstreams.map(({ id, external_key, title }) => ({ id, external_key, title })), total: 1, next_cursor: null,
  } };
  if (query.op === 'work.list') return { body: { ...envelope(state, query), data: {
    items: [realWorkListItem()], total: 1, next_cursor: null, truncated: false, execution_authorized: false, as_of: asOf(state),
  } } };
  if (query.op === 'audit.development') return { body: activityReply(state) };
  if (QUEUE_SAMPLES[query.op]) {
    const sample = JSON.parse(JSON.stringify(QUEUE_SAMPLES[query.op]));
    Object.assign(sample, envelope(state, query));
    Object.assign(sample.data, { items: [], total: 0, as_of: asOf(state), ...(query.op === 'review.queue' ? { groups: [] } : {}) });
    return { body: sample };
  }
  if (['decisions.list', 'dependencies.list', 'handoff.list', 'review.rounds'].includes(query.op)) {
    // These four raw list replies are not in the verbatim archive (样本里没有).
    // Empty contract-valid collections test composition without fabricating facts.
    return { body: { ...envelope(state, query), data: emptyList(state, query) } };
  }
  return { status: 500, body: { code: 'UnexpectedRead', message: 'Unexpected synthetic read' } };
}

async function modelFixture(t, respond = () => undefined, options = {}) {
  const state = { revision: '42', sessionRevoked: false, calls: [] };
  const upstream = http.createServer(async (req, res) => {
    const chunks = [];
    for await (const chunk of req) chunks.push(chunk);
    let query;
    if (req.url === '/v1/web/session') query = { op: 'session' };
    else if (req.url === '/v1/web/projects/portal/directory/read' || req.url === '/v1/projects/portal/directory/read') query = { op: 'directory.read' };
    else query = JSON.parse(Buffer.concat(chunks).toString() || '{}');
    query.cookie = req.headers.cookie || null;
    state.calls.push(query);
    if (query.op === 'session' && state.sessionRevoked) {
      res.writeHead(401, { 'content-type': 'application/json' });
      res.end(JSON.stringify({ code: 'SessionExpired', message: 'Synthetic session revoked' }));
      return;
    }
    const custom = await respond(query, state);
    if (custom?.stallUntilDisconnect) return;
    const outcome = custom ?? defaultReply(query, state);
    res.writeHead(outcome.status ?? 200, { 'content-type': 'application/json' });
    res.end(JSON.stringify(outcome.body));
  });
  await new Promise((resolve) => upstream.listen(0, '127.0.0.1', resolve));
  t.after(() => new Promise((resolve) => { upstream.close(resolve); upstream.closeAllConnections(); }));
  const bridge = createTeamBridge({
    teamUrl: `http://127.0.0.1:${upstream.address().port}`, port: 0,
    readTimeoutMs: 1000, overviewDeadlineMs: 5000, ...options,
  });
  const call = (cookie = COOKIE, fresh = false) => bridge.routes['GET /api/team/overview-model'](
    new URL('http://localhost/api/team/overview-model?project=portal' + (fresh ? '&fresh=1' : '')), null,
    { headers: { cookie } },
    { getHeader: () => undefined, setHeader: () => {} },
  );
  // Exercise the local binding path without loading filesystem credentials.
  function bind() {
    bridge.TEAM.teamBinding = {
      baseUrl: bridge.TEAM.url, projectKey: 'portal', projectId: 'portal-id',
      actorId: CAPABILITIES_SAMPLE.identity.actor_id, clientId: CAPABILITIES_SAMPLE.identity.client_id,
      token: 'test-only',
    };
  }
  const directory = () => bridge.routes['POST /api/team/directory'](null, { project: 'portal' },
    { headers: { cookie: COOKIE } }, { setHeader() {} });
  return { bridge, call, directory, state, bind };
}

const delay = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

function bigWorkItem(id, stream, unclaimed) {
  const base = realWorkListItem();
  return { ...base, work_id: id, workstream_id: stream,
    summary: { ...base.summary, runtime: unclaimed ? { value: null, as_of_unix_ms: null, reason: 'no_runtime' } : base.summary.runtime } };
}

function bigProject(streams, perStream, unclaimedShare) {
  const ids = [];
  const items = {};
  for (let s = 0; s < streams; s += 1) {
    const sid = `stream-${s}`;
    items[sid] = [];
    for (let w = 0; w < perStream; w += 1) {
      const unclaimed = w % 2 === 1 && unclaimedShare > 0;
      const id = `w-${s}-${String(w).padStart(3, '0')}`;
      items[sid].push(bigWorkItem(id, sid, unclaimed));
      ids.push(id);
    }
  }
  return { streams: Array.from({ length: streams }, (_, s) => ({ id: `stream-${s}`, external_key: `k${s}`, title: `S${s}` })), items, ids };
}

function respondFor(project, perReadDelayMs = 0) {
  return async (query, state) => {
    if (perReadDelayMs && query.op !== 'session') await delay(perReadDelayMs);
    if (query.op === 'workstreams.list') return { body: { items: project.streams, total: project.streams.length, next_cursor: null } };
    if (query.op === 'work.list') {
      const items = project.items[query.workstream_id] || [];
      return { body: { ...envelope(state, query), data: { items, total: items.length, next_cursor: null, truncated: false, execution_authorized: false, as_of: asOf(state) } } };
    }
    return undefined;
  };
}

const nonSession = (state) => state.calls.filter((query) => query.op !== 'session');
const reviewIds = (state) => state.calls.filter((query) => query.op === 'review.rounds').map((query) => query.work_id);

test('only a current work-wide external wait can be shown as an open blocker', () => {
  const read = (state, stale) => overviewTaskFromList({
    work_id: WORK, summary: {
      version: 1, runtime: field(state),
      report: field({ contract_matches_current: true, stale: true }),
      external_wait: field({ party: 'Supplier', since_unix_ms: AT - 5000, stale }),
    },
  }, 'portal', STREAM);
  assert.equal(read('claimed', false).externalWait.party, 'Supplier');
  assert.equal(read('claimed', true).externalWait, undefined);
  assert.equal(read('completed', false).externalWait, null);
  assert.equal(read('completed', undefined).externalWait, null);
});

test('a delivery report identifies its author independently of the assigned agent and selected session', () => {
  const read = (execution, reportReason = null) => overviewTaskFromList({
    work_id: WORK, summary: {
      version: 1, runtime: field('completed'),
      report: { ...field({ origin: { actor_name: 'Release lead' }, contract_matches_current: true }), reason: reportReason },
      execution,
    },
  }, 'portal', STREAM);
  const assigned = { session_state: 'active', executor_agent_name: 'Build helper', session_matches_executor: true };
  const done = read(field(assigned));
  assert.equal(done.reporterName, 'Release lead');
  assert.equal(done.agentName, 'Build helper');
  assert.equal(done.agentActive, true);
  const other = read(field({ ...assigned, session_matches_executor: false }));
  assert.equal(other.agentName, 'Build helper');
  assert.equal(other.agentActive, undefined);
  const unnamed = read(field({
    executor_agent_name: null, session_matches_executor: false,
    session_state: 'active', last_checkpoint_at_unix_ms: AT,
  }));
  assert.equal(unnamed.agentActive, undefined);
  assert.equal(unnamed.lastCheckpointAtUnixMs, undefined);
  assert.equal(unnamed.agentName, undefined);
  assert.equal(unnamed.reporterName, 'Release lead');
  assert.equal(read(field({ session_state: 'active' })).agentActive, true);
  assert.equal(read(field(assigned), 'permission_restricted').reporterName, undefined);
  assert.equal(read({ value: assigned, reason: 'permission_restricted' }).agentName, undefined);
  for (const session of [undefined, field({ session_state: 'active' }), field(null)]) {
    assert.equal(read(session).reporterName, 'Release lead');
    assert.equal(read(session).agentName, undefined);
  }
});

test('overview-model composes canonical facts from real extracts without inventing absent facts', async (t) => {
  const { call, state } = await modelFixture(t);
  const result = await call();
  assert.equal(result.ok, true, JSON.stringify(result));
  assert.equal(result.input.tasks.coverage, 'complete');
  assert.equal(result.input.tasks.items.length, 1);
  const task = result.input.tasks.items[0];
  assert.equal(task.id, WORK);
  assert.equal(task.title, REAL_OVERVIEW.works[0].title);
  assert.equal(task.report.completed, false);
  assert.equal(task.report.reportedAtUnixMs, REPORT.reported_at_unix_ms);
  assert.equal(task.reporterName, REPORT.origin.actor_name);
  assert.equal(task.agentName, undefined, 'no executor was identified by this server');
  assert.equal(task.started, true);
  for (const fieldName of ['ownerPersonId', 'acceptance', 'integrated', 'externalWait', 'verifiedAtUnixMs', 'agentActive']) {
    assert.equal(Object.hasOwn(task, fieldName), false, `${fieldName} was absent from the real extracts`);
  }
  assert.deepEqual(result.input.reviewRounds, { coverage: 'complete', items: [] });
  assert.equal(result.input.activity.items[0].id, REAL_ACTIVITY.data.items[0].id);
  assert.equal(result.read_at_unix_ms, result.input.options.nowUnixMs);
  assert.equal(result.freshness.page_read.at_unix_ms, result.read_at_unix_ms);
  assert.equal(result.freshness.authoritative.status, 'measured');
  assert.equal(result.freshness.authoritative.project_revision, '42');
  assert.equal(result.freshness.report_received.status, 'not_measured');
  assert.equal(Object.hasOwn(result.input.options, 'views'), false, 'the live path does not invent a person identity');
  assert.deepEqual(result.input.approvals, { coverage: 'unread', reason: 'not-read' });
  assert.equal(result.coverage.approvals.status, 'unread');
  assert.equal(result.coverage.approvals.reason, 'not-read');
  const ops = new Set(state.calls.map((call) => call.op));
  assert.deepEqual(ops, new Set(['session', 'capabilities', 'workstreams.list', 'work.list', 'decisions.list',
    'dependencies.list', 'handoff.list', 'audit.development', 'directory.read', 'review.rounds', 'review.queue']));
  assert.equal(ops.has('work.snapshot'), false);
});

test('overview-model takes views.me only from the capabilities person identity', async (t) => {
  const { call, state } = await modelFixture(t, (query) => query.op === 'capabilities'
    ? { body: LEGACY_CAPABILITIES } : undefined);
  const result = await call();
  assert.equal(result.ok, true, JSON.stringify(result));
  assert.deepEqual(result.input.options.views, {
    me: { personId: CAPABILITIES_SAMPLE.identity.person_id, projectId: 'portal' },
  });
  assert.equal(Object.hasOwn(result.input.options.views.me, 'displayName'), false);
  assert.equal(state.calls.filter((query) => query.op === 'capabilities').length, 1);
});

test('overview-model leaves views.me unknown when capabilities returns null person fields', async (t) => {
  const body = structuredClone(LEGACY_CAPABILITIES);
  body.identity.person_id = null;
  body.identity.person_display_name = null;
  const { call } = await modelFixture(t, (query) => query.op === 'capabilities' ? { body } : undefined);
  const result = await call();
  assert.equal(result.ok, true, JSON.stringify(result));
  assert.equal(Object.hasOwn(result.input.options, 'views'), false);
});

test('overview-model treats the real self-scoped activity reply as restricted, not project-complete', async (t) => {
  const { call } = await modelFixture(t, (query, state) => query.op === 'audit.development'
    ? { body: activityReply(state, { scope: REAL_ACTIVITY.data.scope }) } : undefined);
  const result = await call();
  assert.equal(result.ok, true, JSON.stringify(result));
  assert.equal(REAL_ACTIVITY.data.scope, 'self');
  assert.equal(result.input.activity.coverage, 'partial');
  assert.equal(result.input.activity.reason, 'permission-restricted');
  assert.equal(result.input.activity.items.length, 1);
  assert.deepEqual(result.coverage.activity.missing, [{ op: 'audit.development', reason: 'permission-restricted' }]);
  assert.equal(result.freshness.authoritative.status, 'not_measured');
});

test('overview-model re-evaluates authoritative staleness on a cache hit and expires disconnected cache promptly', async (t) => {
  let clock = AT + 115000;
  const { call, state } = await modelFixture(t, () => undefined, { now: () => clock });
  const first = await call();
  assert.equal(first.freshness.authoritative.status, 'measured');
  assert.equal(first.freshness.authoritative.age_ms, 115000);
  assert.equal(first.server_revision, '42');
  assert.equal(first.last_trusted_at_unix_ms, AT);
  const reads = state.calls.filter((query) => query.op !== 'session').length;
  // Within the bounded 10s disconnected TTL, a cache hit still re-evaluates staleness.
  clock += 6000;
  const cached = await call();
  assert.equal(cached.freshness.authoritative.status, 'stale');
  assert.equal(cached.freshness.authoritative.stale_after_ms, 120000);
  assert.equal(cached.freshness.authoritative.age_ms, 121000);
  assert.equal(cached.read_at_unix_ms, first.read_at_unix_ms);
  assert.equal(state.calls.filter((query) => query.op !== 'session').length, reads);
  // Beyond the 10s disconnected TTL, stale cached data must not hide committed checkpoints for 60s.
  clock += 5000;
  const refreshed = await call();
  assert.ok(refreshed.read_at_unix_ms > first.read_at_unix_ms);
  assert.ok(state.calls.filter((query) => query.op !== 'session').length > reads);
});

test('overview-model keeps confirmed activity when a later page times out', async (t) => {
  // Only the second page should time out. Let the first use the normal
  // fixture budget, then withhold the second response until the client aborts.
  const { call, state } = await modelFixture(t, (query) => {
    if (query.op !== 'audit.development') return undefined;
    if (query.cursor) return { stallUntilDisconnect: true };
    return { body: activityReply({ revision: '42' }, { cursor: 'activity-page-two', total: 2 }) };
  });
  const result = await call();
  assert.deepEqual(state.calls.filter((q) => q.op === 'audit.development').map((q) => q.cursor),
    [undefined, 'activity-page-two']);
  assert.equal(result.ok, true, JSON.stringify(result));
  assert.equal(result.input.tasks.coverage, 'complete');
  assert.equal(result.input.activity.coverage, 'partial');
  assert.equal(result.input.activity.reason, 'read-failed');
  assert.equal(result.input.activity.items.length, 1);
  assert.equal(result.input.activity.items[0].id, REAL_ACTIVITY.data.items[0].id);
  assert.deepEqual(result.coverage.activity.missing, [{ op: 'audit.development', reason: 'read-failed', error_code: 'ReadTimeout' }]);
  assert.equal(result.freshness.authoritative.status, 'failed');
  assert.equal(result.freshness.authoritative.error_code, 'ReadTimeout');
});

test('overview-model marks an unfinished cursor sequence truncated and retains its pages', async (t) => {
  const { call } = await modelFixture(t, (query, state) => {
    if (query.op !== 'audit.development') return undefined;
    const page = query.cursor ? Number(query.cursor.replace('activity-', '')) : 1;
    return { body: activityReply(state, { cursor: `activity-${page + 1}`, total: 1000 }) };
  });
  const result = await call();
  assert.equal(result.ok, true, JSON.stringify(result));
  assert.equal(result.input.activity.coverage, 'partial');
  assert.equal(result.input.activity.reason, 'truncated');
  assert.ok(result.input.activity.items.length > 0);
  assert.ok(result.input.activity.items.length < 1000);
  assert.equal(result.coverage.activity.missing[0].reason, 'truncated');
  assert.equal(typeof result.coverage.activity.missing[0].next_cursor, 'string');
});

test('overview-model shares one in-flight composition between overlapping calls', async (t) => {
  const project = bigProject(1, 3, 0);
  const respond = respondFor(project);
  let release;
  let started;
  const gate = new Promise((resolve) => { release = resolve; });
  const waiting = new Promise((resolve) => { started = resolve; });
  const { call, state } = await modelFixture(t, async (query, upstreamState) => {
    if (query.op === 'work.list') { started(); await gate; }
    return respond(query, upstreamState);
  }, { readTimeoutMs: 1000, overviewDeadlineMs: 5000 });
  const first = call();
  await waiting;
  const second = call();
  await delay(20);
  release();
  const [left, right] = await Promise.all([first, second]);
  assert.equal(left.ok, true, JSON.stringify(left));
  assert.equal(right.ok, true, JSON.stringify(right));
  assert.equal(left.read_at_unix_ms, right.read_at_unix_ms);
  assert.equal(nonSession(state).length, 12);
  assert.equal(state.calls.filter((query) => query.op === 'session').length, 2);
});

test('overview-model fails every caller sharing a composition revoked in flight', async (t) => {
  let release;
  let started;
  const gate = new Promise((resolve) => { release = resolve; });
  const waiting = new Promise((resolve) => { started = resolve; });
  const { bridge, call, state } = await modelFixture(t, async (query) => {
    if (query.op === 'work.list') { started(); await gate; }
    return undefined;
  }, { readTimeoutMs: 1000, overviewDeadlineMs: 5000 });
  const first = call();
  await waiting;
  const second = call();
  await delay(20);
  state.sessionRevoked = true;
  const revocation = await call();
  assert.equal(revocation.error.code, 'SessionExpired');
  release();
  const [left, right] = await Promise.all([first, second]);
  for (const result of [left, right]) {
    assert.equal(result.ok, false);
    assert.equal(result.error.code, 'Unauthenticated');
    assert.equal(result.input, undefined);
  }
  assert.equal(bridge.cacheSize(), 0);
});

test('overview-model never shares a composition between different cookie sessions', async (t) => {
  const sessionA = 'awr_web_session=session-a';
  const sessionB = 'awr_web_session=session-b';
  let release;
  const gate = new Promise((resolve) => { release = resolve; });
  const { call, state } = await modelFixture(t, async (query, upstreamState) => {
    if (query.op !== 'work.list') return undefined;
    await gate;
    const own = query.cookie === sessionA;
    const item = bigWorkItem(own ? 'work-a' : 'work-b', STREAM, false);
    item.title = own ? 'Session A task' : 'Session B task';
    return { body: { ...envelope(upstreamState, query), data: {
      items: [item], total: 1, next_cursor: null, truncated: false, execution_authorized: false, as_of: asOf(upstreamState),
    } } };
  }, { readTimeoutMs: 1000, overviewDeadlineMs: 5000 });
  const first = call(sessionA);
  const second = call(sessionB);
  await delay(20);
  release();
  const [left, right] = await Promise.all([first, second]);
  assert.equal(left.ok, true, JSON.stringify(left));
  assert.equal(right.ok, true, JSON.stringify(right));
  assert.equal(left.input.tasks.items[0].id, 'work-a');
  assert.equal(right.input.tasks.items[0].id, 'work-b');
  assert.equal(left.input.tasks.items[0].title, 'Session A task');
  assert.equal(right.input.tasks.items[0].title, 'Session B task');
  assert.equal(nonSession(state).filter((query) => query.cookie === sessionA).length, 10);
  assert.equal(nonSession(state).filter((query) => query.cookie === sessionB).length, 10);
});

test('overview-model fails closed instead of joining an older-generation flight', async (t) => {
  let release;
  let started;
  const gate = new Promise((resolve) => { release = resolve; });
  const waiting = new Promise((resolve) => { started = resolve; });
  const { call, state } = await modelFixture(t, async (query) => {
    if (query.op === 'work.list') { started(); await gate; }
    return undefined;
  }, { readTimeoutMs: 1000, overviewDeadlineMs: 5000 });
  const oldFlight = call();
  await waiting;
  state.sessionRevoked = true;
  const revoked = await call();
  assert.equal(revoked.error.code, 'SessionExpired');
  state.sessionRevoked = false;
  const incoming = call();
  try {
    // Keep the old read blocked until the new poll has made its own access decision.
    const first = await Promise.race([
      incoming.then(() => 'current'),
      oldFlight.then(() => 'previous'),
    ]);
    assert.equal(first, 'current', 'a new session must not wait on an earlier read');
  } finally {
    release();
  }
  const [incomingResult, oldResult] = await Promise.all([incoming, oldFlight]);
  assert.equal(incomingResult.ok, false);
  assert.equal(incomingResult.error.code, 'Unauthenticated');
  assert.equal(oldResult.ok, false);
  assert.equal(state.calls.filter((query) => query.op === 'work.list').length, 1);
  assert.deepEqual(reviewIds(state), [WORK], 'the blocked read must receive its task before it is discarded');
  const recovered = await call();
  assert.equal(recovered.ok, true, JSON.stringify(recovered));
});

test('overview-model cleans a rejected flight so the next call recomputes successfully', async (t) => {
  const { call, state } = await modelFixture(t, () => undefined, { readTimeoutMs: 1000, overviewDeadlineMs: 5000 });
  const originalClone = globalThis.structuredClone;
  let shouldThrow = true;
  globalThis.structuredClone = (value) => {
    if (shouldThrow) {
      shouldThrow = false;
      throw new Error('synthetic composition rejection');
    }
    return originalClone(value);
  };
  t.after(() => { globalThis.structuredClone = originalClone; });
  await assert.rejects(call(), /synthetic composition rejection/);
  globalThis.structuredClone = originalClone;
  const recovered = await call();
  assert.equal(recovered.ok, true, JSON.stringify(recovered));
  assert.equal(nonSession(state).length, 20, 'both the rejected and recovered calls must compose');
});

test('overview-model skips review reads only for no_runtime, not other null runtime reasons', async (t) => {
  const project = bigProject(1, 2, 0);
  project.items['stream-0'][0].summary.runtime = { value: null, as_of_unix_ms: null, reason: 'no_runtime' };
  project.items['stream-0'][1].summary.runtime = { value: null, as_of_unix_ms: null, reason: 'not_recorded' };
  const { call, state } = await modelFixture(t, respondFor(project));
  const result = await call();
  assert.equal(result.ok, true, JSON.stringify(result));
  assert.deepEqual(reviewIds(state), ['w-0-001']);
  assert.deepEqual(result.coverage.reviewRounds.known_empty.map((entry) => entry.work_id), ['w-0-000']);
  assert.equal(result.input.reviewRounds.coverage, 'complete');
});

test('overview-model spends the 50-work two-stream cap in deterministic list order within a priority', async (t) => {
  // Network arrival order is not the dispatch order for concurrent requests.
  const dispatched = [];
  const request = upstreamClient.request;
  t.mock.method(upstreamClient, 'request', (url, options) => {
    const query = JSON.parse(options?.body ?? '{}');
    if (query.op === 'review.rounds') dispatched.push(query.work_id);
    return request(url, options);
  });
  const project = bigProject(2, 25, 0);
  project.items['stream-1'][24].summary.phase = field('delivered');
  project.items['stream-0'][0].summary.phase = field(null);
  project.items['stream-0'][0].summary.report = field(null);
  const { call, state } = await modelFixture(t, respondFor(project), { readTimeoutMs: 1000, overviewDeadlineMs: 5000 });
  const result = await call();
  assert.equal(result.ok, true, JSON.stringify(result));
  assert.equal(nonSession(state).length, 48);
  const reads = reviewIds(state);
  assert.equal(reads.length, 38);
  assert.equal(dispatched[0], 'w-1-024', 'the delivered result must be dispatched first');
  assert.ok(reads.includes('w-1-024'));
  assert.ok(!reads.includes('w-0-000'), 'the quiet work must yield to informative work');
  assert.equal(result.input.reviewRounds.coverage, 'unread');
  assert.equal(result.input.reviewRounds.reason, 'truncated');
  const missing = result.coverage.reviewRounds.missing.filter((gap) => gap.reason === 'truncated');
  assert.equal(missing.length, 12);
  assert.ok(missing.some((gap) => gap.work_id === 'w-0-000'));
});

test('overview-model gives no-runtime works known empty rounds without spending reads', async (t) => {
  const project = bigProject(1, 60, 1);
  const { call, state } = await modelFixture(t, respondFor(project), { readTimeoutMs: 1000, overviewDeadlineMs: 5000 });
  const result = await call();
  assert.equal(result.ok, true, JSON.stringify(result));
  assert.equal(nonSession(state).length, 39);
  const reads = reviewIds(state);
  assert.equal(reads.length, 30);
  assert.ok(reads.every((id) => Number(id.split('-')[2]) % 2 === 0));
  assert.equal(result.input.reviewRounds.coverage, 'complete');
  assert.deepEqual(result.input.reviewRounds.items, []);
  assert.deepEqual(result.coverage.reviewRounds.missing, []);
  assert.equal(result.coverage.reviewRounds.known_empty.length, 30);
  assert.ok(result.coverage.reviewRounds.known_empty.every((entry) => entry.reason === 'no_runtime'
    && Number(entry.work_id.split('-')[2]) % 2 === 1));
  assert.equal(result.freshness.authoritative.status, 'measured');
});

test('overview-model caps a 100-work three-stream composition at 48 non-session reads', async (t) => {
  const project = bigProject(3, 34, 0);
  project.items['stream-1'] = project.items['stream-1'].slice(0, 33);
  project.items['stream-2'] = project.items['stream-2'].slice(0, 33);
  project.ids = Object.values(project.items).flat().map((item) => item.work_id);
  assert.equal(project.ids.length, 100);
  const { call, state } = await modelFixture(t, respondFor(project), { readTimeoutMs: 1000, overviewDeadlineMs: 5000 });
  const result = await call();
  assert.equal(result.ok, true, JSON.stringify(result));
  assert.equal(result.input.tasks.items.length, 100);
  assert.ok(nonSession(state).length <= 48);
  assert.equal(nonSession(state).length, 48);
  assert.equal(reviewIds(state).length, 37);
  assert.equal(result.input.reviewRounds.reason, 'truncated');
});

test('overview-model makes only session reads during twelve polls inside the cache window', async (t) => {
  const clock = AT;
  const { call, state } = await modelFixture(t, () => undefined, { now: () => clock });
  const warmed = await call();
  assert.equal(warmed.ok, true, JSON.stringify(warmed));
  const afterWarm = state.calls.length;
  for (let poll = 0; poll < 12; poll += 1) {
    const result = await call();
    assert.equal(result.ok, true, JSON.stringify(result));
  }
  const pollingCalls = state.calls.slice(afterWarm);
  assert.equal(pollingCalls.length, 12);
  assert.ok(pollingCalls.every((query) => query.op === 'session'));
  assert.equal(nonSession(state).length, 10);
});

test('overview-model revocation clears the cached model and later reads return no restricted input', async (t) => {
  const { bridge, call, state } = await modelFixture(t);
  const first = await call();
  assert.equal(first.ok, true);
  assert.equal(bridge.cacheSize(), 1);
  state.sessionRevoked = true;
  const revoked = await call();
  assert.equal(revoked.ok, false);
  assert.equal(revoked.error.code, 'SessionExpired');
  assert.equal(revoked.input, undefined);
  assert.equal(bridge.cacheSize(), 0);
  const before = state.calls.filter((query) => query.op !== 'session').length;
  const again = await call();
  assert.equal(again.ok, false);
  assert.equal(state.calls.filter((query) => query.op !== 'session').length, before);
});

test('an in-flight composition cannot repopulate restricted cache after revocation', async (t) => {
  let release;
  let started;
  const gate = new Promise((resolve) => { release = resolve; });
  const waiting = new Promise((resolve) => { started = resolve; });
  const { bridge, call, state } = await modelFixture(t, async (query) => {
    if (query.op === 'work.list') { started(); await gate; }
    return undefined;
  }, { readTimeoutMs: 1000, overviewDeadlineMs: 5000 });
  const pending = call();
  await waiting;
  state.sessionRevoked = true;
  const revoked = await call();
  assert.equal(revoked.error.code, 'SessionExpired');
  release();
  const late = await pending;
  assert.equal(late.ok, false);
  assert.equal(late.error.code, 'Unauthenticated');
  assert.equal(late.input, undefined);
  assert.equal(bridge.cacheSize(), 0);
});

test('the demo composition feeds the real deriveOverview input surface directly', async (t) => {
  const bridge = createTeamBridge({ port: 0 });
  const result = await bridge.routes['GET /api/team/overview-model'](
    new URL('http://localhost/api/team/overview-model?project=P-001'), null,
    { headers: { cookie: COOKIE } }, { getHeader: () => undefined, setHeader: () => {} },
  );
  assert.equal(result.ok, true, JSON.stringify(result));
  assert.ok(result.input.tasks.items.length > 0);
  assert.ok(result.input.reviewRounds.items.length > 0);
  assert.ok(result.input.dependencies.items.length > 0);
  assert.ok(result.input.decisions.items.length > 0);
  assert.ok(result.input.handoffs.items.length > 0);
  assert.ok(result.input.members.items.length > 0);
  const vite = await createServer({ configFile: false, root: path.resolve(__dirname, '..'),
    server: { middlewareMode: true }, appType: 'custom', logLevel: 'silent' });
  t.after(() => vite.close());
  const { deriveOverview } = await vite.ssrLoadModule('/src/core/overview/index.ts');
  const derived = deriveOverview(result.input);
  assert.equal(derived.tasks.length, result.input.tasks.items.length);
  assert.equal(derived.coverage.parts.tasks.state, result.input.tasks.coverage);
  assert.equal(result.input.approvals.coverage, 'complete');
  assert.equal(result.input.approvals.items.length, 2);
  assert.equal(derived.coverage.parts.approvals.state, 'complete');
  assert.equal(derived.coverage.parts.approvals.reason, null);
});


test('production queue samples feed review chains and the same per-person queue input', async (t) => {
  const queue = QUEUE_SAMPLES['review.queue'];
  for (const people of [[], ['reviewer'], ['reviewer', 'same-name']]) {
  const { call, state } = await modelFixture(t, (query, state) => {
    if (query.op === 'directory.read' && people.length) return { body: { data: {
      project_id: 'portal', configured: true, version: '1', updated_at_ms: AT,
      plan: { organization: { id: 'organization', name: 'Example' }, departments: [], project_department_ids: [],
        members: people.map((id) => ({ person_id: id, department_ids: [] })) },
      members: people.map((id) => ({ member_ref: { project_id: 'portal', person_id: id },
        display_name: 'Reviewer One', available: true, department_ids: [] })),
    } } };
    if (QUEUE_SAMPLES[query.op]) {
      const reply = structuredClone(QUEUE_SAMPLES[query.op]);
      Object.assign(reply, envelope(state, query)); reply.data.as_of = asOf(state);
      return { body: reply };
    }
    if (query.op === 'work.list') return { body: { ...envelope(state, query), data: {
      items: queue.data.items.map((round) => ({ ...realWorkListItem(), work_id: round.work_id,
        title: round.work_title, summary: { ...realWorkListItem().summary, phase: field('review') } })),
      total: queue.data.items.length, next_cursor: null, truncated: false, execution_authorized: false, as_of: asOf(state),
    } } };
    if (query.op === 'review.rounds') {
      const item = queue.data.items.find((item) => item.work_id === query.work_id);
      const round = { round_id: item.round_id, round_index: item.round_index, round_position: 1,
        readable: true, reason: null, state: 'open', bundle_hash: 'a'.repeat(64), contract_hash: 'b'.repeat(64),
        contract_matches_current: true, artifact_digest: null, reviewer_role: null, role_basis: null,
        reviewer_actor_id: null, reviewer_person_id: null, decision: null, decided_at_unix_ms: null,
        reason_first_line: null };
      round.missing = Object.fromEntries(['state', 'bundle_hash', 'contract_hash', 'contract_matches_current', 'artifact_digest',
        'reviewer_role', 'role_basis', 'reviewer_actor_id', 'reviewer_person_id', 'decision', 'decided_at_unix_ms', 'reason_first_line']
        .map((key) => [key, round[key] === null ? 'not_recorded' : null]));
      return { body: { ...envelope(state, query), data: { work_id: query.work_id, items: [round], total: 1,
        next_cursor: null, truncated: false, execution_authorized: false,
        as_of: asOf(state, { rounds_revision: 'c'.repeat(32) }) } } };
    }
    return undefined;
  });
  const result = await call();
  assert.equal(result.input.reviewRounds.coverage, 'complete', JSON.stringify(result));
  const named = result.input.reviewRounds.items.find((r) => r.id === 'named');
  const shared = result.input.reviewRounds.items.find((r) => r.id === 'old-role');
  assert.equal(named.reviewerPersonId, 'reviewer');
  assert.equal(named.decidedAtUnixMs, null);
  assert.equal(shared.reviewerPersonId, null, 'a shared role is not a personal assignment, even with one visible member');
  assert.equal(named.openedAtUnixMs, queue.data.items.find((r) => r.round_id === 'named').opened_at_unix_ms);
  assert.equal(state.calls.some((call) => call.op === 'team.reviewers'), false);
  const vite = await createServer({ configFile: false, root: path.resolve(__dirname, '..'),
    server: { middlewareMode: true }, appType: 'custom', logLevel: 'silent' });
  t.after(() => vite.close());
  const { deriveOverview } = await vite.ssrLoadModule('/src/core/overview/index.ts');
  // Directory identity is synthetic; routing facts above retain the production values.
  const input = { ...result.input, members: { coverage: 'complete', items: [{ personId: 'reviewer', displayName: 'Reviewer One' }] } };
  const derived = deriveOverview(input);
  const chain = derived.chains.find((chain) => chain.root.person?.id === 'reviewer');
  assert.ok(chain, JSON.stringify(derived.waits));
  assert.ok(chain.root.queue.items.some((wait) => wait.task.id === 'c'));
  assert.equal(chain.root.queue.items.length, 1);
  const person = derived.people.find((person) => person.person.id === 'reviewer');
  assert.ok(person.pending.items.some((item) => item.task?.id === 'c'), JSON.stringify(person));
  }
});

test('overview-model preserves authoritative freshness when live audit.development omits protocol_version and as_of without turning a completed contract or independent approval into verification', async (t) => {
  const { call } = await modelFixture(t, (query, state) => {
    if (query.op === 'audit.development') {
      const reply = activityReply(state);
      delete reply.protocol_version;
      delete reply.coordinator_epoch;
      delete reply.source_snapshot_id;
      delete reply.project_revision;
      delete reply.data.as_of;
      return { body: reply };
    }
    if (query.op === 'work.list') {
      const item = realWorkListItem();
      item.summary.runtime = field('completed', AT);
      return {
        body: {
          ...envelope(state, query),
          data: {
            items: [item],
            total: 1,
            next_cursor: null,
            truncated: false,
            execution_authorized: false,
            as_of: asOf(state),
          },
        },
      };
    }
    if (query.op === 'review.rounds') {
      return {
        body: {
          ...envelope(state, query),
          data: {
            work_id: query.work_id,
            items: [{
              round_id: 'round-1',
              round_index: 1,
              round_position: 1,
              readable: true,
              reason: null,
              state: 'approved',
              bundle_hash: 'a'.repeat(64),
              contract_hash: 'b'.repeat(64),
              contract_matches_current: true,
              artifact_digest: 'c'.repeat(64),
              reviewer_role: 'independent_reviewer',
              role_basis: 'recorded_approval_basis',
              reviewer_actor_id: 'reviewer-actor',
              reviewer_person_id: 'reviewer',
              decision: 'approve',
              decided_at_unix_ms: AT,
              opened_at_unix_ms: AT - 1000,
              reason_first_line: 'Approved independently',
              missing: Object.fromEntries([
                'state', 'bundle_hash', 'contract_hash', 'contract_matches_current', 'artifact_digest',
                'reviewer_role', 'role_basis', 'reviewer_actor_id', 'reviewer_person_id', 'decision',
                'decided_at_unix_ms', 'reason_first_line',
              ].map((key) => [key, null])),
            }],
            total: 1,
            next_cursor: null,
            truncated: false,
            execution_authorized: false,
            as_of: asOf(state, { rounds_revision: 'c'.repeat(32) }),
          },
        },
      };
    }
    return undefined;
  });
  const result = await call();
  assert.equal(result.ok, true, JSON.stringify(result));
  assert.equal(result.freshness.authoritative.status, 'measured', JSON.stringify(result.freshness));
  const task = result.input.tasks.items[0];
  assert.equal(task.runtimeState, 'completed');
  assert.equal(task.report.reportedAtUnixMs, REPORT.reported_at_unix_ms);
  assert.equal(task.report.completed, false);
  for (const key of ['verifiedAtUnixMs', 'integrated', 'acceptance', 'submittedResultAtUnixMs']) {
    assert.equal(Object.hasOwn(task, key), false, key);
  }
  const round = result.input.reviewRounds.items[0];
  assert.equal(round.independent, true);
  assert.equal(round.reviewerRole, 'independent_reviewer');
  assert.equal(round.authorPersonId, undefined);
  assert.equal(round.authorActorId, undefined);
});

test('overview-model uses single project-wide review.rounds.list and approvals.list when advertised in capabilities', async (t) => {
  const manyTasks = Array.from({ length: 60 }, (_, idx) => ({
    ...realWorkListItem(),
    work_id: `W-${String(idx + 1).padStart(3, '0')}`,
    title: `Task ${idx + 1}`,
  }));
  const { call, state } = await modelFixture(t, (query, st) => {
    if (query.op === 'capabilities') {
      return {
        body: {
          ...CAPABILITIES_SAMPLE,
          queries: ['workstreams.list', 'work.list', 'review.rounds.list', 'approvals.list'],
        },
      };
    }
    if (query.op === 'work.list') {
      return {
        body: {
          ...envelope(st, query),
          data: {
            items: manyTasks,
            total: manyTasks.length,
            next_cursor: null,
            truncated: false,
            execution_authorized: false,
            as_of: asOf(st),
          },
        },
      };
    }
    if (query.op === 'review.rounds.list') {
      return {
        body: {
          ...envelope(st, query),
          data: {
            work_id: null,
            workstream_id: null,
            items: [{
              work_id: 'W-001',
              round_id: 'round-proj-1',
              round_index: 1,
              round_position: 1,
              readable: true,
              reason: null,
              state: 'approved',
              bundle_hash: 'a'.repeat(64),
              contract_hash: 'b'.repeat(64),
              contract_matches_current: true,
              artifact_digest: 'c'.repeat(64),
              reviewer_role: 'independent_reviewer',
              role_basis: 'recorded_approval_basis',
              reviewer_actor_id: 'reviewer-actor',
              reviewer_person_id: 'reviewer',
              decision: 'approve',
              decided_at_unix_ms: AT,
              opened_at_unix_ms: AT - 1000,
              reason_first_line: 'Approved',
              missing: Object.fromEntries([
                'state', 'bundle_hash', 'contract_hash', 'contract_matches_current', 'artifact_digest',
                'reviewer_role', 'role_basis', 'reviewer_actor_id', 'reviewer_person_id', 'decision',
                'decided_at_unix_ms', 'reason_first_line',
              ].map((key) => [key, null])),
            }],
            total: 1,
            next_cursor: null,
            truncated: false,
            count_scope: 'authorized_matches',
            execution_authorized: false,
            as_of: asOf(st, { rounds_revision: 'd'.repeat(32) }),
          },
        },
      };
    }
    if (query.op === 'approvals.list') {
      return {
        body: {
          ...envelope(st, query),
          data: {
            workstream_id: null,
            items: [{
              approval_id: 'lesson:L-1',
              source_id: 'L-1',
              kind: 'lesson-confirmation',
              recipient_person_id: CAPABILITIES_SAMPLE.identity.person_id,
              title: 'Cache invalidation lesson',
              since_unix_ms: AT - 5000,
            }],
            total: 1,
            next_cursor: null,
            truncated: false,
            count_scope: 'authorized_matches',
            execution_authorized: false,
            as_of: asOf(st, { approvals_revision: 'e'.repeat(64) }),
          },
        },
      };
    }
    return undefined;
  });

  const result = await call();
  assert.equal(result.ok, true, JSON.stringify(result));
  assert.equal(result.freshness.authoritative.status, 'measured', JSON.stringify(result.freshness));
  assert.equal(result.input.reviewRounds.coverage, 'complete');
  assert.equal(result.input.reviewRounds.items.length, 1);
  assert.equal(result.input.reviewRounds.items[0].taskId, 'W-001');
  assert.equal(result.input.reviewRounds.items[0].decidedAtUnixMs, AT);
  assert.equal(result.input.approvals.coverage, 'complete');
  assert.equal(result.input.approvals.items.length, 1);
  assert.equal(result.input.approvals.items[0].kind, 'lesson-confirmation');
  assert.equal(result.input.approvals.items[0].recipientPersonId, CAPABILITIES_SAMPLE.identity.person_id);
  // Zero per-work review.rounds calls: 60 tasks stayed well inside the 48-read budget!
  assert.equal(state.calls.filter((q) => q.op === 'review.rounds').length, 0);
  assert.equal(state.calls.filter((q) => q.op === 'review.rounds.list').length, 1);
  assert.equal(state.calls.filter((q) => q.op === 'approvals.list').length, 1);
});

test('overview-model keeps missing reports absent across runtime states and checkpoints separate', async (t) => {
  const richItems = [
    { id: 'W-NO-RUN', runtime: { value: null, as_of_unix_ms: null, reason: 'no_runtime' }, exec: { value: null, as_of_unix_ms: null, reason: 'no_session' }, acc: 2 },
    { id: 'W-PLANNED', runtime: field('planned', AT), exec: { value: null, as_of_unix_ms: null, reason: 'no_session' }, acc: 1 },
    { id: 'W-UNCLAIMED', runtime: field('unclaimed', AT), exec: field({ session_state: 'ended', last_checkpoint_at_unix_ms: AT - 1000 }, AT), acc: 2 },
    { id: 'W-CLAIMED', runtime: field('claimed', AT), exec: field({ session_state: 'active', last_checkpoint_at_unix_ms: AT - 1000 }, AT), acc: 1 },
    { id: 'W-IN-PROG', runtime: field('in_progress', AT), exec: { value: null, as_of_unix_ms: null, reason: 'no_session' }, acc: 1 },
    { id: 'W-MIGRATED-DONE', runtime: field('completed', AT), exec: { value: null, as_of_unix_ms: null, reason: 'no_session' }, acc: 1 },
    { id: 'W-EXT-WAIT', runtime: field('blocked', AT), exec: { value: null, as_of_unix_ms: null, reason: 'no_session' }, acc: 1, ext: field({ party: 'Vendor', since_unix_ms: AT - 5000 }, AT) },
  ].map((entry) => ({
    work_id: entry.id,
    title: `Task ${entry.id}`,
    workstream_id: STREAM,
    summary: {
      version: 1,
      owner: field({ person_id: CAPABILITIES_SAMPLE.identity.person_id, display_name: 'Owner' }, AT),
      phase: { value: null, as_of_unix_ms: null, reason: 'no_session' },
      runtime: entry.runtime,
      execution: entry.exec,
      outcome: { value: null, as_of_unix_ms: null, reason: 'no_reported_outcome' },
      blocker: { value: null, as_of_unix_ms: null, reason: 'no_session' },
      next_action: { value: null, as_of_unix_ms: null, reason: 'no_session' },
      report: { value: null, as_of_unix_ms: null, reason: 'no_session' },
      acceptance_count: field(entry.acc, AT),
      external_wait: entry.ext ?? { value: null, as_of_unix_ms: null, reason: 'none' },
    },
  }));

  const { call } = await modelFixture(t, (query, st) => {
    if (query.op === 'capabilities') {
      return { body: CAPABILITIES_SAMPLE };
    }
    if (query.op === 'work.list') {
      return {
        body: {
          ...envelope(st, query),
          data: {
            items: richItems,
            total: richItems.length,
            next_cursor: null,
            truncated: false,
            execution_authorized: false,
            as_of: asOf(st),
          },
        },
      };
    }
    if (query.op === 'review.rounds.list') {
      return {
        body: {
          ...envelope(st, query),
          data: {
            workstream_id: null,
            items: [],
            total: 0,
            next_cursor: null,
            truncated: false,
            count_scope: 'authorized_matches',
            execution_authorized: false,
            as_of: asOf(st, { rounds_revision: 'd'.repeat(32) }),
          },
        },
      };
    }
    if (query.op === 'approvals.list') {
      return {
        body: {
          ...envelope(st, query),
          data: {
            workstream_id: null,
            items: [],
            total: 0,
            next_cursor: null,
            truncated: false,
            count_scope: 'authorized_matches',
            execution_authorized: false,
            as_of: asOf(st, { approvals_revision: 'e'.repeat(64) }),
          },
        },
      };
    }
    if (query.op === 'audit.development') {
      // Dates never establish that a cursor sequence is complete.
      return { body: activityReply(st, { cursor: 'older-' + ((Number(query.cursor?.split('-')[1]) || 1) + 1), total: 2000 }) };
    }
    return undefined;
  });

  const result = await call();
  assert.equal(result.ok, true, JSON.stringify(result));
  assert.equal(result.input.activity.coverage, 'partial');
  assert.equal(result.coverage.activity.missing[0].next_cursor, 'older-5');
  assert.equal(result.freshness.authoritative.status, 'not_measured');
  const byId = Object.fromEntries(result.input.tasks.items.map((item) => [item.id, item]));
  assert.equal(byId['W-NO-RUN'].externalWait, null);
  assert.equal(byId['W-NO-RUN'].acceptanceCount, 2);
  assert.equal(byId['W-PLANNED'].started, false);
  assert.equal(byId['W-PLANNED'].acceptanceCount, 1);
  assert.equal(byId['W-UNCLAIMED'].started, false);
  assert.equal(byId['W-CLAIMED'].agentActive, true);
  assert.equal(byId['W-CLAIMED'].lastCheckpointAtUnixMs, AT - 1000);
  for (const task of Object.values(byId)) assert.equal(task.report, null, task.id);
  assert.equal(byId['W-IN-PROG'].agentActive, false);
  assert.equal(byId['W-MIGRATED-DONE'].runtimeState, 'completed');
  assert.equal(byId['W-MIGRATED-DONE'].submittedResultAtUnixMs, undefined);
  assert.deepEqual(byId['W-EXT-WAIT'].externalWait, { party: 'Vendor', sinceUnixMs: AT - 5000 });
});

test('overview-model excludes Strategy A archived and cancelled historical baseline tasks from active alerts', async (t) => {
  const items = [
    { work_id: 'W-ACTIVE', title: 'Active Team Task', definition_state: 'enabled', workstream_id: STREAM, summary: {
      version: 1,
      owner: field({ person_id: CAPABILITIES_SAMPLE.identity.person_id, display_name: 'Owner' }, AT),
      phase: { value: null, as_of_unix_ms: null, reason: 'no_session' },
      runtime: { value: null, as_of_unix_ms: null, reason: 'no_runtime' },
      execution: { value: null, as_of_unix_ms: null, reason: 'no_session' },
      outcome: { value: null, as_of_unix_ms: null, reason: 'no_reported_outcome' },
      blocker: { value: null, as_of_unix_ms: null, reason: 'no_session' },
      next_action: { value: null, as_of_unix_ms: null, reason: 'no_session' },
      report: { value: null, as_of_unix_ms: null, reason: 'no_session' },
      acceptance_count: field(2, AT),
      external_wait: { value: null, as_of_unix_ms: null, reason: 'none' },
    } },
    { work_id: 'W-HIST-DONE', title: 'Historical Done Baseline', definition_state: 'archived', workstream_id: STREAM, summary: {
      version: 1,
      owner: field({ person_id: CAPABILITIES_SAMPLE.identity.person_id, display_name: 'Owner' }, AT),
      phase: { value: null, as_of_unix_ms: null, reason: 'no_session' },
      runtime: { value: null, as_of_unix_ms: null, reason: 'no_runtime' },
      execution: { value: null, as_of_unix_ms: null, reason: 'no_session' },
      outcome: { value: null, as_of_unix_ms: null, reason: 'no_reported_outcome' },
      blocker: { value: null, as_of_unix_ms: null, reason: 'no_session' },
      next_action: { value: null, as_of_unix_ms: null, reason: 'no_session' },
      report: { value: null, as_of_unix_ms: null, reason: 'no_session' },
      acceptance_count: field(1, AT),
      external_wait: { value: null, as_of_unix_ms: null, reason: 'none' },
    } },
    { work_id: 'W-HIST-CANCEL', title: 'Cancelled Historical Task', definition_state: 'cancelled', workstream_id: STREAM, summary: {
      version: 1,
      owner: field({ person_id: CAPABILITIES_SAMPLE.identity.person_id, display_name: 'Owner' }, AT),
      phase: { value: null, as_of_unix_ms: null, reason: 'no_session' },
      runtime: { value: null, as_of_unix_ms: null, reason: 'no_runtime' },
      execution: { value: null, as_of_unix_ms: null, reason: 'no_session' },
      outcome: { value: null, as_of_unix_ms: null, reason: 'no_reported_outcome' },
      blocker: { value: null, as_of_unix_ms: null, reason: 'no_session' },
      next_action: { value: null, as_of_unix_ms: null, reason: 'no_session' },
      report: { value: null, as_of_unix_ms: null, reason: 'no_session' },
      acceptance_count: field(1, AT),
      external_wait: { value: null, as_of_unix_ms: null, reason: 'none' },
    } },
  ];

  items[0].execution_health = { state: 'waiting', wait_since_unix_ms: AT - 86400000,
    needs_attention: true, wait_review_due: true, reason: 'open_wait', internal: 'excluded' };
  items.push({ ...items[0], work_id: 'retired', definition_state: 'retired' },
    { ...items[0], work_id: 'cancelled-runtime', summary: { ...items[0].summary, runtime: field('cancelled') } },
    { ...items[0], work_id: 'other-state', definition_state: 'future_state' });

  const { call } = await modelFixture(t, (query, st) => {
    if (query.op === 'capabilities') {
      return { body: CAPABILITIES_SAMPLE };
    }
    if (query.op === 'work.list') {
      return {
        body: {
          ...envelope(st, query),
          data: {
            items,
            total: items.length,
            next_cursor: null,
            truncated: false,
            execution_authorized: false,
            as_of: asOf(st),
          },
        },
      };
    }
    if (query.op === 'review.rounds.list') {
      return {
        body: {
          ...envelope(st, query),
          data: {
            workstream_id: null,
            items: [],
            total: 0,
            next_cursor: null,
            truncated: false,
            count_scope: 'authorized_matches',
            execution_authorized: false,
            as_of: asOf(st, { rounds_revision: 'd'.repeat(32) }),
          },
        },
      };
    }
    if (query.op === 'approvals.list') {
      return {
        body: {
          ...envelope(st, query),
          data: {
            workstream_id: null,
            items: [],
            total: 0,
            next_cursor: null,
            truncated: false,
            count_scope: 'authorized_matches',
            execution_authorized: false,
            as_of: asOf(st, { approvals_revision: 'e'.repeat(64) }),
          },
        },
      };
    }
    return undefined;
  });

  const result = await call();
  assert.equal(result.ok, true, JSON.stringify(result));
  assert.equal(result.historical_baseline_count, 4);
  assert.deepEqual(result.input.tasks.items.map((item) => item.id), ['W-ACTIVE', 'other-state']);
  assert.equal(Array.isArray(result.historicalWorks), true);
  assert.equal(result.historicalWorks.length, 4);
  assert.deepEqual(
    result.historicalWorks.map((item) => item.status).sort(),
    ['archived', 'cancelled', 'cancelled', 'retired'],
  );
  assert.deepEqual(result.input.tasks.items[0].executionHealth, { state: 'waiting', reason: 'open_wait',
    wait_since_unix_ms: AT - 86400000, needs_attention: true, wait_review_due: true });
  assert.equal(result.freshness.authoritative.status, 'measured');
});

test('a bound reader has only the current service identity, never a browser session or assigned ownership by default', async (t) => {
  const capabilities = structuredClone(LEGACY_CAPABILITIES);
  capabilities.identity.role = 'project_admin';
  const { call, bridge, bind, state } = await modelFixture(t, (query, st) => {
    if (query.op === 'capabilities') return { body: capabilities };
    if (query.op !== 'work.list') return;
    const { body } = defaultReply(query, st);
    const item = body.data.items[0];
    item.summary.runtime = field('blocked');
    item.summary.owner = { value: null, reason: 'not_recorded' };
    item.summary.execution = field({ session_state: 'ended', last_checkpoint_at_unix_ms: AT - 500 });
    item.summary.report = field({ origin: { actor_name: 'Assistant' }, contract_matches_current: true }, AT - 1000);
    item.summary.next_action = field('Review the new draft');
    return { body };
  });
  bind();
  const get = (name) => bridge.routes['GET /api/team/' + name](
    new URL('http://localhost/api/team/' + name), null, { headers: {} }, { setHeader() {} });
  const projects = await get('projects');
  assert.deepEqual(projects.projects, [{ key: 'portal', project_id: 'portal-id', role: 'project_admin' }]);
  assert.equal(projects.session, undefined);
  assert.equal(projects.browser_access, false);
  const result = await call();
  assert.equal(result.ok, true, JSON.stringify(result));
  const task = result.input.tasks.items[0];
  assert.equal(task.ownerPersonId, undefined);
  assert.equal(task.agentActive, false);
  assert.equal(task.report.reportedAtUnixMs, AT - 1000);
  assert.equal(task.report.nextAction, 'Review the new draft');
  assert.equal(task.lastCheckpointAtUnixMs, AT - 500);
  assert.equal(result.input.approvals.coverage, 'unread');
  assert.equal(result.input.options.views.me.personId, capabilities.identity.person_id);
  assert.equal(state.calls.filter((query) => query.op === 'capabilities').length, 2);
  capabilities.identity.person_id = null;
  const unknown = await call();
  assert.equal(unknown.input.options.views, undefined, 'actor_id is not a person identity');
  capabilities.identity.client_id = 'different-client';
  const session = await get('auth/session');
  assert.equal(session.ok, false);
  assert.equal(session.error.code, 'SessionCheckUnavailable');
  assert.equal(session.authenticated, undefined);
  const denied = await call();
  assert.equal(denied.error.code, 'Forbidden');
  assert.equal(denied.input, undefined);
});

test('bound observations do not manufacture an empty roster, a connected browser or another project', async (t) => {
  const { bridge, bind, state } = await modelFixture(t, (query) => {
    if (query.op === 'directory.read') return { status: 403, body: { code: 'Forbidden' } };
    if (query.op === 'audit.development') return { body: { data: {
      items: [{ actor_id: 'unknown-agent', client_id: 'internal-reader' }],
    } } };
  });
  bind();
  const invoke = (method, name, payload) => bridge.routes[method + ' /api/team/' + name](
    new URL('http://localhost/api/team/' + name + '?project=portal&kind=development'),
    payload, { headers: {} }, { setHeader() {} });
  const crossProject = await invoke('POST', 'read', { project: 'other', query: { protocol_version: 1, op: 'capabilities' } });
  assert.equal(crossProject.error.code, 'Forbidden');
  assert.equal(state.calls.length, 0);
  const directory = await invoke('POST', 'directory', { project: 'portal' });
  assert.equal(directory.error.code, 'Forbidden');
  assert.equal(directory.data, undefined);
  const connections = await invoke('POST', 'connections/list', { project: 'portal' });
  assert.equal(connections.error.code, 'Unsupported');
  assert.equal(connections.data, undefined);
  const activity = await invoke('GET', 'activity');
  assert.equal(activity.data.items[0].actor, undefined);
  assert.equal(activity.data.items[0].client, undefined);
});

const directoryDenied = { status: 403, body: { code: 'Forbidden', message: 'Private member details' } };

function directoryWithMember() {
  const body = structuredClone(require('./fixtures/directory-web-read-flat.json'));
  body.data.project_id = 'portal';
  body.data.members[0].member_ref.project_id = 'portal';
  return { body };
}

function assertRestrictedDirectory(model) {
  assert.equal(model.ok, true, JSON.stringify(model.error));
  assert.equal(model.input.tasks.items[0].id, WORK);
  assert.deepEqual(model.input.members, { coverage: 'unread', reason: 'permission-restricted' });
  assert.deepEqual(model.coverage.members.missing, [{ op: 'directory.read', reason: 'permission-restricted' }]);
  assert.equal(model.freshness.authoritative.status, 'not_measured');
  assert.doesNotMatch(JSON.stringify(model), /Private member details|directory-person|Project coordinator/);
}

test('a workstream reader keeps authorized tasks when only the project directory is forbidden', async (t) => {
  const { call, bind } = await modelFixture(t, (query) => {
    if (query.op === 'directory.read') return directoryDenied;
  });
  bind();
  assertRestrictedDirectory(await call());
});

test('a task owner name stays attached to its work list entry when the directory is restricted', async (t) => {
  const { call, bind } = await modelFixture(t, (query, state) => {
    if (query.op === 'directory.read') return directoryDenied;
    if (query.op !== 'work.list') return;
    const reply = defaultReply(query, state);
    const [task] = reply.body.data.items;
    task.summary.owner = field({ person_id: 'owner-a', display_name: '  Jamie  ' });
    return reply;
  });
  bind();
  const model = await call();
  assertRestrictedDirectory(model);
  const [task] = model.input.tasks.items;
  assert.equal(task.ownerPersonId, 'owner-a');
  assert.deepEqual(task.ownerLabel, { id: 'owner-a', displayName: 'Jamie' });
});

test('a current rejection survives a reported blocker without treating pending or old requests as rejected', () => {
  function read(integration, reason = null) {
    return overviewTaskFromList({
      work_id: WORK,
      summary: {
        version: 1, blocker: field({ kind: 'reported', text: 'Waiting for corrections' }),
        outcome: { ...field({ integration }), reason },
      },
    }, 'portal', STREAM);
  }
  const rejected = { current_binding: true, state: 'rejected', target_changed: false };
  assert.equal(read(rejected).integrationRejected, true);
  assert.equal(read(rejected).integrated, false);
  assert.equal(read({ ...rejected, target_changed: true }).integrationRejected, true);
  assert.equal(read(rejected, 'permission_restricted').integrationRejected, undefined);
  for (const integration of [null, { state: 'rejected' }, { ...rejected, current_binding: false },
    { ...rejected, state: 'prepared' }, { ...rejected, state: 'confirmed' }]) {
    assert.equal(read(integration).integrationRejected, undefined);
  }
  assert.equal(read({ ...rejected, state: 'confirmed' }).integrated, true);
});

test('projects a current simulated receipt without exposing the receipt or claiming verification', () => {
  const receipt = {
    independently_verified: true, independence_kind: 'simulated_member_independent',
    personal_verified: false, accepted_at_unix_ms: AT - 100, receipt_id: 'example-receipt',
  };
  const read = (value = receipt, runtime = field('completed'), reason = null) => overviewTaskFromList({
    work_id: WORK, summary: { version: 1, runtime, completion: { ...field(value), reason } },
  }, 'portal', STREAM);
  const task = read();
  assert.equal(task.simulatedCompletion, true);
  assert.equal(task.completionVerified, undefined);
  assert.equal(task.personalVerified, undefined);
  assert.equal(task.verifiedAtUnixMs, undefined);
  assert.equal(JSON.stringify(task).includes(receipt.receipt_id), false);
  for (const invalid of [
    read(receipt, field('claimed')), read(receipt, { ...field('completed'), reason: 'stale' }),
    read(receipt, field('completed'), 'permission_restricted'), read({ ...receipt, receipt_id: '   ' }),
    read({ ...receipt, accepted_at_unix_ms: -1 }), read({ ...receipt, accepted_at_unix_ms: AT + 10 }),
    read({ ...receipt, independently_verified: false }), read({ ...receipt, personal_verified: true }),
  ]) {
    assert.equal(invalid.simulatedCompletion, undefined);
    assert.equal(invalid.personalVerified, undefined);
    assert.equal(invalid.completionVerified, undefined);
  }
});

test('preserves a stale report marker independently from the work-wide wait', () => {
  const item = realWorkListItem();
  item.summary.report = field({ stale: true, contract_matches_current: true });
  item.summary.phase = field('blocked');
  const task = overviewTaskFromList(item, 'portal', STREAM);
  assert.equal(task.report.stale, true);
  assert.equal(task.phase, 'blocked');
});

test('owner labels require a readable name and a recorded owner on the same task', () => {
  for (const owner of [
    field({ display_name: 'Jamie' }),
    field({ person_id: 'owner-a', display_name: 'owner-a' }),
    field({ person_id: 'owner-a', display_name: '  ' }),
    { ...field({ person_id: 'owner-a', display_name: 'Jamie' }), reason: 'permission_restricted' },
    { value: null, reason: 'unassigned' },
  ]) {
    const task = overviewTaskFromList({
      work_id: WORK, owner_person: 'Previous owner', summary: { version: 1, owner },
    }, 'portal', STREAM);
    assert.equal(task.ownerLabel, undefined);
    if (owner.reason === 'unassigned') assert.equal(task.ownerPersonId, null);
    if (owner.reason === 'permission_restricted') assert.equal(task.ownerPersonId, undefined);
  }
});

test('a denied owner cannot be recovered from the directory, a legacy name or a grouped row', async (t) => {
  const { bridge, call } = await modelFixture(t, (query, state) => {
    if (query.op === 'directory.read') return directoryWithMember();
    if (query.op !== 'work.list') return;
    const reply = defaultReply(query, state);
    const [item] = reply.body.data.items;
    item.owner_person = 'Former owner';
    item.summary.owner = {
      ...field({ person_id: 'directory-person', display_name: 'Hidden name' }),
      reason: 'permission_restricted',
    };
    reply.body.data.items.push(
      { ...item, work_id: 'W-OLD', definition_state: 'archived' },
      { key: 'grouped', work_id: 'grouped', title: 'Grouped task', owner_person: 'Former owner', observation_summary: item.summary },
      {
        key: 'conflict', work_id: 'conflict', title: 'Conflicting task', observation_summary: item.summary,
        summary: { ...item.summary, owner: field({ person_id: 'directory-person', display_name: 'Former owner' }) },
        historical_responsibility: { provenance: 'historical', name: 'Former owner' },
      },
    );
    reply.body.data.total = 4;
    return reply;
  });
  const model = await call();
  assert.equal(model.input.members.items[0].personId, 'directory-person');
  assert.equal(model.input.tasks.items.length, 3);
  for (const task of model.input.tasks.items) {
    assert.equal(task.ownerPersonId, undefined);
    assert.equal(task.ownerLabel, undefined);
  }
  const overview = await bridge.routes['GET /api/team/overview'](
    new URL('http://localhost/api/team/overview?project=portal&includeHistorical=1'),
    null, { headers: { cookie: COOKIE } }, { setHeader() {} },
  );
  const rows = [...overview.works, ...overview.historicalWorks];
  assert.equal(rows.length, 4);
  for (const row of rows) {
    assert.equal(row.owner_person, null);
    assert.equal(row.observation_summary.owner.value, null);
    assert.equal(row.observation_summary.owner.reason, 'permission_restricted');
  }
  assert.doesNotMatch(JSON.stringify(rows), /Former owner|Hidden name|directory-person/);
});

test('a restricted overview evicts the previous roster without affecting another session', async (t) => {
  let denied = false;
  const { call, bridge } = await modelFixture(t, (query) => {
    if (query.op === 'directory.read') return denied ? directoryDenied : directoryWithMember();
  });
  const other = 'awr_web_session=another-reader';
  assert.equal((await call()).input.members.items[0].personId, 'directory-person');
  assert.equal((await call(other)).input.members.items[0].personId, 'directory-person');
  denied = true;
  assertRestrictedDirectory(await call(COOKIE, true));
  assert.equal(bridge.cacheSize(), 1);
  assertRestrictedDirectory(await call());
  assert.equal((await call(other)).input.members.items[0].personId, 'directory-person');
  denied = false;
  assert.equal((await call()).input.members.items[0].personId, 'directory-person');
});

test('a direct directory denial prevents a late overview from restoring a cached roster', { timeout: 5000 }, async (t) => {
  let pauseReview = false;
  let denied = false;
  const started = Promise.withResolvers();
  const release = Promise.withResolvers();
  const { call, directory, bridge } = await modelFixture(t, async (query) => {
    if (query.op === 'directory.read') return denied ? directoryDenied : directoryWithMember();
    if (query.op === 'review.rounds' && pauseReview) {
      started.resolve();
      await release.promise;
    }
  });
  assert.equal((await call()).input.members.items[0].personId, 'directory-person');
  pauseReview = true;
  const pending = call(COOKIE, true);
  await started.promise;
  denied = true;
  const direct = await directory();
  release.resolve();
  assert.equal(direct.error.code, 'Forbidden');
  assertRestrictedDirectory(await pending);
  assert.equal(bridge.cacheSize(), 0);
  assertRestrictedDirectory(await call());
});

test('a late directory response cannot restore members hidden by a newer overview read', { timeout: 5000 }, async (t) => {
  const started = Promise.withResolvers();
  const release = Promise.withResolvers();
  let denied = false;
  const { call, directory } = await modelFixture(t, async (query) => {
    if (query.op !== 'directory.read') return;
    if (denied) return directoryDenied;
    started.resolve();
    await release.promise;
    return directoryWithMember();
  });
  const pending = directory();
  await started.promise;
  denied = true;
  const overview = await call();
  release.resolve();
  assertRestrictedDirectory(overview);
  const late = await pending;
  assert.equal(late.error.code, 'Forbidden');
  assert.equal(late.data, undefined);
});

test('a revoked local binding cannot return a previously authorized overview', { timeout: 5000 }, async (t) => {
  const started = Promise.withResolvers();
  const release = Promise.withResolvers();
  let revoked = false;
  const { call, bind } = await modelFixture(t, async (query) => {
    if (query.op === 'capabilities' && revoked) return { status: 401, body: { code: 'Unauthenticated' } };
    if (query.op === 'directory.read') return directoryWithMember();
    if (query.op === 'review.rounds') {
      started.resolve();
      await release.promise;
    }
  });
  bind();
  const pending = call();
  await started.promise;
  revoked = true;
  const denied = await call();
  release.resolve();
  assert.equal(denied.error.code, 'Unauthenticated');
  const late = await pending;
  assert.equal(late.ok, false);
  assert.equal(late.input, undefined);
});

test('a self-scoped activity read evicts the project-wide overview', async (t) => {
  let scope = 'project';
  const { call, bridge } = await modelFixture(t, (query, state) => {
    if (query.op === 'audit.development') return { body: activityReply(state, { scope }) };
  });
  assert.equal((await call()).input.activity.coverage, 'complete');
  scope = 'self';
  assert.equal((await call(COOKIE, true)).input.activity.reason, 'permission-restricted');
  assert.equal(bridge.cacheSize(), 0);
  assert.equal((await call()).input.activity.reason, 'permission-restricted');
});

test('directory session failures and work permission revocation still invalidate the entire overview', async (t) => {
  let failure;
  const { call, bridge } = await modelFixture(t, (query) => {
    if (query.op === failure?.op) return failure;
  });
  for (const [op, status, code, expected = code] of [
    ['directory.read', 401, 'SessionExpired'],
    ['directory.read', 401, 'Unauthenticated'],
    ['directory.read', 401, 'BadGateway', 'Unauthenticated'],
    ['directory.read', 403, 'SessionExpired'],
    ['work.list', 403, 'Forbidden'],
    ['review.rounds', 403, 'Forbidden'],
  ]) {
    failure = undefined;
    assert.equal((await call()).ok, true);
    failure = { op, status, body: { code } };
    const result = await call(COOKIE, true);
    assert.equal(result.ok, false, op);
    assert.equal(result.error.code, expected);
    assert.equal(result.input, undefined);
    assert.equal(bridge.cacheSize(), 0);
  }
});

test('unreported and historical work never borrows a timestamp, author or active instruction', async (t) => {
  const { call, bind } = await modelFixture(t, (query, st) => {
    if (query.op !== 'work.list') return;
    const { body } = defaultReply(query, st);
    const item = body.data.items[0];
    item.summary.runtime = field('completed');
    item.summary.phase = field('delivered');
    item.summary.next_action = field('Send the old draft');
    item.summary.report = { value: { contract_matches_current: false } };
    return { body };
  });
  bind();
  const result = await call();
  const task = result.input.tasks.items[0];
  assert.equal(task.runtimeState, 'completed');
  assert.equal(task.phase, undefined);
  assert.deepEqual(task.report, {});
  assert.equal(task.ownerPersonId, undefined);
  assert.equal(task.acceptance, undefined);
  assert.equal(task.integrated, undefined);
  assert.equal(task.verifiedAtUnixMs, undefined);
});

for (const variant of ['valid', 'wrong-source', 'duplicate', 'new-revision']) {
  test(`plan approval pages retain exact selection and coverage on ${variant}`, async (t) => {
    const { bind, call, state } = await modelFixture(t, (query, st) => {
      if (query.op === 'capabilities') {
        return { body: { ...CAPABILITIES_SAMPLE, queries: ['approvals.list'] } };
      }
      if (query.op !== 'approvals.list') return;
      const first = !query.cursor;
      const id = first || variant === 'duplicate' ? 'draft-B' : 'draft-A';
      const revision = !first && variant === 'new-revision' ? 'b' : 'a';
      return { body: { ...envelope(st, query), data: {
        workstream_id: null,
        items: [{
          kind: 'plan-approval', approval_id: 'plan:' + id,
          source_id: !first && variant === 'wrong-source' ? 'draft-C' : id,
          recipient_person_id: CAPABILITIES_SAMPLE.identity.person_id,
          title: 'Revised schedule', since_unix_ms: AT,
        }],
        total: 2, next_cursor: first ? 'next' : null, truncated: first,
        count_scope: 'authorized_matches', execution_authorized: false,
        as_of: asOf(st, { approvals_revision: revision.repeat(64) }),
      } } };
    });
    bind();
    const model = await call();
    assert.equal(model.ok, true);
    assert.deepEqual(state.calls.filter((q) => q.op === 'approvals.list').map((q) => q.cursor), [undefined, 'next']);
    const approvals = model.input.approvals;
    assert.equal(approvals.coverage, variant === 'valid' ? 'complete' : 'partial');
    assert.deepEqual(approvals.items.map((entry) => entry.id),
      variant === 'valid' ? ['plan:draft-B', 'plan:draft-A'] : ['plan:draft-B']);
    if (variant !== 'valid') assert.equal(model.freshness.authoritative.status, 'failed');
  });
}

for (const op of ['review.rounds', 'review.rounds.list']) {
  test(`${op} preserves decisions but requires a current contract and candidate`, async (t) => {
    const { call, state } = await modelFixture(t, (query, st) => {
      if (query.op === 'capabilities' && op === 'review.rounds.list') {
        return { body: { ...LEGACY_CAPABILITIES, queries: [...LEGACY_CAPABILITIES.queries, op] } };
      }
      if (query.op !== op) return;
      const items = [undefined, true, true, false].map((current, index) => {
        const fields = {
          state: 'approved', bundle_hash: 'a'.repeat(64), contract_hash: 'b'.repeat(64),
          contract_matches_current: index !== 2, ...(current === undefined ? {} : { current_candidate: current }),
          artifact_digest: 'c'.repeat(64), reviewer_role: 'simulated_member_reviewer',
          role_basis: 'recorded_approval_basis', reviewer_actor_id: 'simulation', reviewer_person_id: 'reviewer',
          decision: 'approve', decided_at_unix_ms: AT, reason_first_line: 'Checked',
        };
        return {
          work_id: WORK, round_id: `round-${index}`, round_index: index + 1, round_position: index + 1,
          readable: true, reason: null, ...fields, missing: Object.fromEntries(Object.keys(fields).map(key => [key, null])),
        };
      });
      return { body: { ...envelope(st, query), data: {
        ...emptyList(st, { op: 'review.rounds', work_id: query.work_id ?? null }),
        workstream_id: null, count_scope: 'authorized_matches', total: items.length, items,
      } } };
    });
    const result = await call();
    assert.equal(result.input.reviewRounds.coverage, 'complete');
    assert.deepEqual(result.input.reviewRounds.items.map(round => round.current), [true, true, false, false]);
    assert.deepEqual(result.input.reviewRounds.items.map(round => round.approvedBinding), [
      undefined, { bundleHash: 'a'.repeat(64), contractHash: 'b'.repeat(64) }, undefined, undefined,
    ]);
    assert.equal(result.input.reviewRounds.items.at(-1).state, 'approved');
    assert.deepEqual(state.calls.filter(query => query.op.startsWith('review.rounds')).map(query => query.op), [op]);
  });
}

test('completed work keeps a simulated review separate from an independent human review', async (t) => {
  const { call, bind } = await modelFixture(t, (query, st) => {
    if (query.op === 'work.list') {
      const { body } = defaultReply(query, st);
      const item = body.data.items[0];
      item.summary.runtime = field('completed');
      item.summary.report = field(null);
      return { body };
    }
    if (query.op !== 'review.rounds') return;
    const round = {
      round_id: 'round-sim', round_index: 1, round_position: 1, readable: true,
      reason: null, state: 'approved', bundle_hash: 'a'.repeat(64), contract_hash: 'b'.repeat(64),
      contract_matches_current: true, artifact_digest: 'c'.repeat(64), reviewer_role: 'simulated_member_reviewer',
      role_basis: 'recorded_approval_basis', reviewer_actor_id: 'simulation', reviewer_person_id: 'reviewer',
      decision: 'approve', decided_at_unix_ms: AT, reason_first_line: 'Approved',
      missing: Object.fromEntries([
        'state', 'bundle_hash', 'contract_hash', 'contract_matches_current', 'artifact_digest',
        'reviewer_role', 'role_basis', 'reviewer_actor_id', 'reviewer_person_id', 'decision',
        'decided_at_unix_ms', 'reason_first_line',
      ].map((field) => [field, null])),
    };
    return { body: { ...envelope(st, query), data: {
      ...emptyList(st, query), total: 1, items: [round],
    } } };
  });
  bind();
  const model = await call();
  const task = model.input.tasks.items[0];
  const round = model.input.reviewRounds.items[0];
  assert.equal(task.runtimeState, 'completed');
  assert.equal(task.report, null);
  assert.equal(task.verifiedAtUnixMs, undefined);
  assert.equal(task.integrated, undefined);
  assert.equal(task.acceptance, undefined);
  assert.equal(round.reviewerRole, 'simulated_member_reviewer');
  assert.equal(round.decidedAtUnixMs, AT);
  assert.equal(round.independent, undefined);
  assert.equal(round.authorPersonId, undefined);
  assert.equal(round.authorActorId, undefined);
});

test('overview-model supports ?fresh=1 and X-AWR-Min-Revision to bypass stale cached models', async (t) => {
  let clock = AT + 1000;
  const { bridge, state } = await modelFixture(t, () => undefined, { now: () => clock });
  const callModel = (search = '?project=portal', headers = {}) => bridge.routes['GET /api/team/overview-model'](
    new URL(`http://localhost/api/team/overview-model${search}`),
    null,
    { headers: { cookie: COOKIE, ...headers } },
    { setHeader() {} },
  );

  const first = await callModel();
  assert.equal(first.ok, true);
  assert.equal(first.server_revision, '42');
  assert.equal(first.last_trusted_at_unix_ms, AT);
  const readsAfterFirst = state.calls.filter((q) => q.op !== 'session').length;

  // Immediate repeat is a cache hit.
  clock += 1000;
  const cached = await callModel();
  assert.equal(state.calls.filter((q) => q.op !== 'session').length, readsAfterFirst);
  assert.equal(cached.server_revision, '42');

  // ?fresh=1 bypasses cache immediately and reflects the new upstream revision.
  state.revision = '43';
  clock += 1000;
  const fresh = await callModel('?project=portal&fresh=1');
  assert.equal(fresh.ok, true);
  assert.equal(fresh.server_revision, '43');
  const readsAfterFresh = state.calls.filter((q) => q.op !== 'session').length;
  assert.ok(readsAfterFresh > readsAfterFirst);

  // X-AWR-Min-Revision > cached revision bypasses cache immediately.
  state.revision = '44';
  clock += 1000;
  const minRev = await callModel('?project=portal', { 'x-awr-min-revision': '44' });
  assert.equal(minRev.ok, true);
  assert.equal(minRev.server_revision, '44');
  assert.ok(state.calls.filter((q) => q.op !== 'session').length > readsAfterFresh);

  // Invalid fresh value is rejected with InvalidInput.
  const invalid = await callModel('?project=portal&fresh=bogus');
  assert.equal(invalid.ok, false);
  assert.equal(invalid.error.code, 'InvalidInput');

  // Opt-in includeHistorical=1 returns historicalWorks array cleanly without polluting active tasks.
  const withHistorical = await callModel('?project=portal&includeHistorical=1');
  assert.equal(withHistorical.ok, true);
  assert.deepEqual(withHistorical.historicalWorks, []);

  // Invalid includeHistorical value is rejected with InvalidInput.
  const invalidHistorical = await callModel('?project=portal&includeHistorical=maybe');
  assert.equal(invalidHistorical.ok, false);
  assert.equal(invalidHistorical.error.code, 'InvalidInput');
});

test('overview keeps historical works out of active works while exposing them via historicalWorks', async (t) => {
  const { bridge } = await modelFixture(t, (query, st) => {
    if (query.op !== 'work.list') return undefined;
    const { body } = defaultReply(query, st);
    const active = body.data.items[0];
    const retired = structuredClone(active);
    retired.work_id = 'W-RETIRED';
    retired.title = 'Legacy Checkout Flow';
    retired.definition_state = 'retired';
    const archived = structuredClone(active);
    archived.work_id = 'W-ARCHIVED';
    archived.title = 'Old Export Job';
    archived.definition_state = 'archived';
    body.data.items = [active, retired, archived];
    body.data.total = 3;
    return { body };
  });

  const overview = await bridge.routes['GET /api/team/overview'](
    new URL('http://localhost/api/team/overview?project=portal&includeHistorical=1'),
    null,
    { headers: { cookie: COOKIE } },
    { setHeader() {} },
  );
  assert.equal(overview.ok, true, JSON.stringify(overview));
  assert.deepEqual(overview.works.map((work) => work.key), ['issue-filter-api']);
  assert.equal(overview.coverage.works_enumerated, 1);
  assert.equal(overview.coverage.works_total, 1);
  assert.deepEqual(
    overview.historicalWorks.map((work) => ({ key: work.key, title: work.title, definition_state: work.definition_state })),
    [
      { key: 'W-RETIRED', title: 'Legacy Checkout Flow', definition_state: 'retired' },
      { key: 'W-ARCHIVED', title: 'Old Export Job', definition_state: 'archived' },
    ],
  );
});

test('overview-model accepts invalidation_reason on dependencies and never caches unmeasured reads into incomparable ordering', async (t) => {
  const { bridge } = await modelFixture(t, (query, st) => {
    if (query.op === 'dependencies.list') {
      const { body } = defaultReply(query, st);
      if (body.data.items.length > 0) {
        body.data.items[0].invalidation_reason = null;
      } else {
        body.data.items = [{
          work_id: 'issue-filter-api',
          provider_work_id: 'provider-work-1',
          provider_title: 'Provider Work',
          work_title: 'Issue Filter API',
          dependency_position: 1,
          version_policy: 'current_contract',
          review_assurance: null,
          required_version: {
            receipt_id: null,
            contract_hash: 'a'.repeat(64),
            source_snapshot_id: 'snap-1',
          },
          available_version: {
            receipt_id: 'rcpt-1',
            contract_hash: 'a'.repeat(64),
            source_snapshot_id: 'snap-1',
          },
          adopted_version: null,
          consumed_version: null,
          adoption_valid: null,
          validity: 'valid',
          reason: null,
          invalidation_reason: null,
          missing: {
            provider_title: null,
            required_version: null,
            available_version: null,
            adopted_version: 'not_recorded',
            consumed_version: 'not_recorded',
          },
        }];
        body.data.total = 1;
      }
      return { body };
    }
    if (query.op === 'audit.development') {
      return { body: activityReply(st, { scope: REAL_ACTIVITY.data.scope }) };
    }
    return undefined;
  });

  const callModel = (search = '?project=portal') => bridge.routes['GET /api/team/overview-model'](
    new URL(`http://localhost/api/team/overview-model${search}`),
    null,
    { headers: { cookie: COOKIE } },
    { setHeader() {} },
  );

  const first = await callModel('?project=portal');
  assert.equal(first.ok, true);
  assert.equal(first.input.dependencies.coverage, 'complete');
  assert.equal(first.input.dependencies.items.length, 1);
  assert.equal(first.freshness.authoritative.status, 'not_measured');
  assert.equal(first.ordering, undefined);

  // Follow-up ?fresh=1 read must NOT self-poison into ordering:'incomparable'.
  const second = await callModel('?project=portal&fresh=1');
  assert.equal(second.ok, true);
  assert.equal(second.input.dependencies.coverage, 'complete');
  assert.equal(second.ordering, undefined);
});

test('overview-model uses limit:100 on list reads and stays measured when un-enveloped live audit.development hits its 4-page cap', async (t) => {
  const { call, state } = await modelFixture(t, (query, st) => {
    if (query.op === 'audit.development') {
      const pageNum = Number(query.cursor?.split('-')[1]) || 1;
      // Mirror live awr-server activity.rs: no top-level as_of envelope, newest-first cursor.
      return {
        body: {
          data: {
            scope: 'project',
            items: REAL_ACTIVITY.data.items,
            next_cursor: `older-${pageNum + 1}`,
            request_retention_capacity: 10000,
            request_retention: REAL_ACTIVITY.data.request_retention,
            unknown_means: REAL_ACTIVITY.data.unknown_means,
            development_source: REAL_ACTIVITY.data.development_source,
            chat_text_collected: false,
            tool_io_collected: false,
          },
        },
      };
    }
    return undefined;
  });

  const result = await call();
  assert.equal(result.ok, true, JSON.stringify(result));
  assert.equal(result.input.activity.coverage, 'partial');
  assert.equal(result.input.activity.reason, 'truncated');
  assert.equal(result.freshness.authoritative.status, 'measured', JSON.stringify(result.freshness));
  assert.equal(result.freshness.authoritative.project_revision, '42');
  for (const op of ['work.list', 'dependencies.list', 'decisions.list', 'handoff.list', 'audit.development']) {
    const req = state.calls.find((q) => q.op === op);
    assert.equal(req?.limit, 100, `expected limit:100 on ${op}`);
  }
});
