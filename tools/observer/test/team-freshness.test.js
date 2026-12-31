'use strict';

/**
 * AWR-OBS-002 unified observation freshness, coverage and partial-failure
 * contract. One shared semantics for every Observer Team read: three clocks
 * (report received, authoritative measurement, page read) are presented
 * separately and never substitute for each other; composed lists declare
 * their authorized scope, enumerated/succeeded/failed/truncated coverage and
 * per-part as-of instead of claiming a capped enumeration is everything; a
 * non-auth partial failure retains the confirmed parts with their as-of while
 * an auth/permission revocation clears restricted content at once; and a
 * mixed-revision composition never claims a common version it does not have.
 */
const test = require('node:test');
const assert = require('node:assert');
const http = require('http');
const path = require('path');
const { createTeamBridge, readFreshness, readAttributionError } = require('../server/team-bridge');
const { OBSERVATION_STALE_AFTER_MS } = require('../server/observation-contract');

const FIXTURE_DIR = path.resolve(__dirname, 'fixtures');

const ENVELOPE = {
  protocol_version: 1,
  scope_id: 'main',
  source_snapshot_id: 'snap-1',
  project_revision: '20',
  coordinator_epoch: 'epoch-1',
};

function startMockUpstream(handler) {
  const server = http.createServer((req, res) => handler(req, res));
  const sockets = new Set();
  server.on('connection', (socket) => {
    sockets.add(socket);
    socket.on('close', () => sockets.delete(socket));
  });
  return new Promise((resolve) => {
    server.listen(0, '127.0.0.1', () => {
      const { port } = server.address();
      resolve({
        base: `http://127.0.0.1:${port}`,
        close: () => new Promise((r) => {
          for (const socket of sockets) socket.destroy();
          server.close(r);
        }),
      });
    });
  });
}

function startLiveBridge(teamUrl, opts = {}) {
  const bridge = createTeamBridge({ teamUrl, teamFixtureDir: FIXTURE_DIR, port: 0, ...opts });
  const server = http.createServer(async (req, res) => {
    const url = new URL(req.url, 'http://127.0.0.1');
    const handler = bridge.routes[`${req.method} ${url.pathname}`];
    if (!handler) {
      res.writeHead(404, { 'content-type': 'application/json' });
      res.end('{}');
      return;
    }
    let body = null;
    if (req.method === 'POST') {
      const chunks = [];
      for await (const c of req) chunks.push(c);
      const raw = Buffer.concat(chunks).toString('utf8');
      body = raw ? JSON.parse(raw) : {};
    }
    const json = await handler(url, body, req, res);
    res.writeHead(200, { 'content-type': 'application/json' });
    res.end(JSON.stringify(json));
  });
  return new Promise((resolve) => {
    server.listen(0, '127.0.0.1', () => {
      const { port } = server.address();
      resolve({ base: `http://127.0.0.1:${port}`, routes: bridge.routes, cacheSize: bridge.cacheSize, close: () => new Promise((r) => server.close(r)) });
    });
  });
}

function req(base, method, path, { body, timeoutMs, cookie } = {}) {
  return new Promise((resolve, reject) => {
    const headers = { 'content-type': 'application/json' };
    if (cookie) headers.cookie = cookie;
    const request = http.request(base + path, { method, headers }, (res) => {
      const chunks = [];
      res.on('data', (c) => chunks.push(c));
      res.on('end', () => resolve({ status: res.statusCode, json: JSON.parse(Buffer.concat(chunks).toString('utf8')) }));
    });
    request.on('error', reject);
    // A deadline fault that hangs the composition must fail the test in
    // seconds, not stall the runner until the job times out.
    if (timeoutMs) request.setTimeout(timeoutMs, () => request.destroy(new Error(`client test timeout after ${timeoutMs}ms`)));
    if (body !== undefined) request.write(JSON.stringify(body));
    request.end();
  });
}

test('read responses carry three distinct clocks and never substitute one for another', async () => {
  let report = { reported_at_unix_ms: 1000, recorded_project_revision: '19' };
  const upstream = await startMockUpstream((_request, response) => {
    response.end(JSON.stringify({
      ...ENVELOPE, workstream_id: 'stream',
      data: {
        work_id: 'WORK',
        snapshot: { version: 1, project_revision: '20', source_snapshot_id: 'snap-1', coordinator_epoch: 'epoch-1', queried_at_unix_ms: Date.now() },
        ...(report ? { observation: { progress: report } } : {}),
      },
    }));
  });
  const bridge = await startLiveBridge(upstream.base);
  const query = { protocol_version: 1, op: 'work.snapshot', work_id: 'WORK', workstream_id: 'stream' };
  try {
    const started = Date.now();
    const read = await req(bridge.base, 'POST', '/api/team/read', { body: { project: 'demo', query } });
    assert.equal(read.json.ok, true, JSON.stringify(read.json));
    const freshness = read.json.freshness;
    assert.deepEqual(freshness.report_received, { status: 'measured', at_unix_ms: 1000, project_revision: '19' });
    assert.equal(freshness.authoritative.status, 'measured');
    assert.ok(freshness.authoritative.at_unix_ms >= started && freshness.authoritative.at_unix_ms <= Date.now());
    // The bridge declares the staleness bound it applied next to the measurement.
    assert.equal(freshness.authoritative.stale_after_ms, OBSERVATION_STALE_AFTER_MS);
    assert.equal(freshness.authoritative.project_revision, '20');
    assert.equal(freshness.authoritative.source_snapshot_id, 'snap-1');
    assert.equal(freshness.authoritative.coordinator_epoch, 'epoch-1');
    assert.equal(freshness.page_read.status, 'measured');
    assert.ok(freshness.page_read.at_unix_ms >= started && freshness.page_read.at_unix_ms <= Date.now());
    // The report clock (revision 19, t=1000) is not "refreshed" into the page
    // clock, and the page clock is not backdated into the authoritative one.
    assert.notEqual(freshness.report_received.at_unix_ms, freshness.page_read.at_unix_ms);
    assert.notEqual(freshness.authoritative.project_revision, freshness.report_received.project_revision);

    report = null;
    const unmeasured = await req(bridge.base, 'POST', '/api/team/read', { body: { project: 'demo', query } });
    assert.equal(unmeasured.json.ok, true);
    assert.deepEqual(unmeasured.json.freshness.report_received, { status: 'not_measured' });
    assert.equal(unmeasured.json.freshness.authoritative.status, 'measured');
    assert.equal(unmeasured.json.freshness.page_read.status, 'measured');
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('generic read verifies the response belongs to the requested work, workstream and scope', async () => {
  let result;
  const upstream = await startMockUpstream((_request, response) => response.end(JSON.stringify(result)));
  const bridge = await startLiveBridge(upstream.base);
  const base = { ...ENVELOPE, workstream_id: 'stream', data: { work_id: 'WORK' } };
  try {
    for (const candidate of [
      { ...base, data: { work_id: 'OTHER' } },
      { ...base, workstream_id: 'private-stream' },
      { ...base, scope_id: 'private-scope' },
      { ...base, data: { work_id: 'WORK', execution_authorized: true } },
      { ...base, execution_authorized: true },
      { ...base, data: { work_id: 'WORK', observation: { execution_authorized: true } } },
      { ...base, data: { work_id: 'WORK', observation: { work_id: 'OTHER' } } },
      { ...base, data: { work_id: 'WORK', contract_hash: 'new', observation: { work_id: 'WORK', contract_hash: 'old' } } },
      { ...base, data: { work_id: 'WORK', review: { work_id: 'OTHER' } } },
    ]) {
      result = candidate;
      const read = await req(bridge.base, 'POST', '/api/team/read', {
        body: { project: 'demo', query: { protocol_version: 1, op: 'work.snapshot', work_id: 'WORK', workstream_id: 'stream' } },
      });
      assert.equal(read.json.error.code, 'BadGateway', JSON.stringify(candidate));
      assert.equal(read.json.result, undefined);
    }
    // A mismatched review round is not the requested object either.
    result = { ...base, data: { work_id: 'WORK', review: { work_id: 'WORK', round_id: 'OTHER' } } };
    const round = await req(bridge.base, 'POST', '/api/team/read', {
      body: { project: 'demo', query: { protocol_version: 1, op: 'review.inspect', work_id: 'WORK', review_round_id: 'round' } },
    });
    assert.equal(round.json.error.code, 'BadGateway');
    // Control: the matching response passes.
    result = base;
    const ok = await req(bridge.base, 'POST', '/api/team/read', {
      body: { project: 'demo', query: { protocol_version: 1, op: 'work.snapshot', work_id: 'WORK', workstream_id: 'stream' } },
    });
    assert.equal(ok.json.ok, true, JSON.stringify(ok.json));
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('generic read and coordination detail share one attribution semantics', async () => {
  const mismatched = { ...ENVELOPE, workstream_id: 'stream', data: { work_id: 'OTHER', execution_authorized: false } };
  const upstream = await startMockUpstream((_request, response) => response.end(JSON.stringify(mismatched)));
  const bridge = await startLiveBridge(upstream.base);
  const query = { protocol_version: 1, op: 'work.prepare', work_id: 'WORK', workstream_id: 'stream' };
  try {
    const viaRead = await req(bridge.base, 'POST', '/api/team/read', { body: { project: 'demo', query } });
    const viaDetail = await req(bridge.base, 'POST', '/api/team/inbox-detail', { body: { project: 'demo', query } });
    assert.equal(viaRead.json.error.code, 'BadGateway');
    assert.equal(viaDetail.json.error.code, 'BadGateway');
    assert.equal(viaRead.json.result, undefined);
    assert.equal(viaDetail.json.result, undefined);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

function overviewUpstream(pages, sessionId = 'ws_obs2', state = {}) {
  return startMockUpstream((request, response) => {
    const chunks = [];
    request.on('data', (c) => chunks.push(c));
    request.on('end', () => {
      response.setHeader('content-type', 'application/json');
      if (request.url === '/v1/web/session/revoke' || request.url === '/v1/web/logout') {
        state.revoked = true;
        response.end(JSON.stringify({ ok: true }));
        return;
      }
      if (request.url === '/v1/web/session') {
        if (Array.isArray(state.calls)) state.calls.push('session');
        if (state.failSession) {
          state.failSession = false;
          response.writeHead(503);
          response.end(JSON.stringify({ code: 'Unavailable', message: 'synthetic session refresh failure' }));
        } else if (state.revoked) {
          response.writeHead(401);
          response.end(JSON.stringify({ code: 'Unauthenticated', message: 'revoked' }));
        } else {
          response.end(JSON.stringify({ session_id: sessionId, expires_at_ms: state.expires_at_ms }));
        }
        return;
      }
      const query = JSON.parse(Buffer.concat(chunks).toString('utf8'));
      const key = query.op === 'work.list' ? `work.list:${query.workstream_id}` : query.op;
      const handler = pages[key] || pages[query.op];
      if (!handler) {
        response.writeHead(404);
        response.end(JSON.stringify({ code: 'NotFound' }));
        return;
      }
      handler(query, response);
    });
  });
}

test('overview declares authorized scope, per-part coverage and never counts a capped enumeration as all', async () => {
  const upstream = await overviewUpstream({
    'workstreams.list': (_q, r) => r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ id: 'backend' }, { id: 'frontend' }], next_cursor: null } })),
    'work.list:backend': (q, r) => r.end(JSON.stringify(q.cursor
      ? { ...ENVELOPE, data: { items: [{ work_id: 'api-2' }], total: 5, next_cursor: null } }
      : { ...ENVELOPE, data: { items: [{ work_id: 'api-1' }], total: 5, next_cursor: 'b2' } })),
    'work.list:frontend': (_q, r) => r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ work_id: 'ui-1' }], total: 1, next_cursor: null } })),
    'capabilities': (_q, r) => r.end(JSON.stringify({ identity: { actor_id: 'member' } })),
  });
  const bridge = await startLiveBridge(upstream.base);
  try {
    const overview = await req(bridge.base, 'GET', '/api/team/overview?project=demo');
    assert.equal(overview.json.ok, true, JSON.stringify(overview.json));
    const coverage = overview.json.coverage;
    assert.equal(coverage.scope.status, 'succeeded');
    assert.equal(coverage.scope.enumerated, 2);
    assert.equal(coverage.scope.truncated, false);
    assert.equal(coverage.scope.next_cursor, null);
    assert.equal(coverage.succeeded, 2);
    assert.equal(coverage.failed, 0);
    assert.equal(coverage.truncated, true, 'a terminal cursor does not explain three missing records');
    assert.equal(coverage.works_enumerated, 3);
    assert.equal(coverage.works_total, 6);
    const backend = coverage.streams.find((s) => s.workstream_id === 'backend');
    assert.equal(backend.status, 'succeeded');
    assert.equal(backend.works_enumerated, 2);
    assert.equal(backend.works_total, 5);
    assert.deepEqual(backend.as_of, { project_revision: '20', source_snapshot_id: 'snap-1', coordinator_epoch: 'epoch-1' });
    // Every part carries the bridge's own read time next to its as-of.
    assert.ok(Number.isFinite(backend.read_at_unix_ms));
    assert.ok(Number.isFinite(coverage.scope.read_at_unix_ms));
    // Every part shares one revision here, so the composition may say so.
    assert.equal(overview.json.freshness.authoritative.status, 'measured');
    assert.equal(overview.json.freshness.authoritative.project_revision, '20');
    assert.equal(overview.json.freshness.report_received.status, 'not_measured');
    assert.equal(overview.json.freshness.page_read.status, 'measured');
    assert.deepEqual(overview.json.works.map((w) => w.key), ['api-1', 'api-2', 'ui-1']);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('a mixed-revision composition never claims a common authoritative revision', async () => {
  const upstream = await overviewUpstream({
    'workstreams.list': (_q, r) => r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ id: 'backend' }, { id: 'frontend' }], next_cursor: null } })),
    'work.list:backend': (_q, r) => r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ work_id: 'api-1' }], next_cursor: null } })),
    'work.list:frontend': (_q, r) => r.end(JSON.stringify({
      ...ENVELOPE, project_revision: '21',
      data: { items: [{ work_id: 'ui-1' }], next_cursor: null },
    })),
    'capabilities': (_q, r) => r.end(JSON.stringify({ identity: { actor_id: 'member' } })),
  });
  const bridge = await startLiveBridge(upstream.base);
  try {
    const overview = await req(bridge.base, 'GET', '/api/team/overview?project=demo');
    assert.equal(overview.json.ok, true);
    // The old page (revision 20) must not be overridden by, or merged into,
    // the newer one (21): each part keeps its own as-of and the composition
    // claims no common revision.
    assert.equal(overview.json.freshness.authoritative.status, 'not_measured');
    const parts = overview.json.coverage.streams;
    assert.equal(parts.find((s) => s.workstream_id === 'backend').as_of.project_revision, '20');
    assert.equal(parts.find((s) => s.workstream_id === 'frontend').as_of.project_revision, '21');
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('overview measures common authoritative revision when live workstreams.list is a flat catalog without as_of', async () => {
  const upstream = await overviewUpstream({
    'workstreams.list': (_q, r) => r.end(JSON.stringify({
      items: [{ id: 'backend', external_key: 'backend', title: 'Backend' }],
      total: 1,
      next_cursor: null,
    })),
    'work.list:backend': (_q, r) => r.end(JSON.stringify({
      ...ENVELOPE,
      data: { items: [{ work_id: 'api-1' }], total: 1, next_cursor: null },
    })),
    'capabilities': (_q, r) => r.end(JSON.stringify({ identity: { actor_id: 'member' } })),
  });
  const bridge = await startLiveBridge(upstream.base);
  try {
    const overview = await req(bridge.base, 'GET', '/api/team/overview?project=demo');
    assert.equal(overview.json.ok, true, JSON.stringify(overview.json));
    assert.equal(overview.json.freshness.authoritative.status, 'measured');
    assert.equal(overview.json.freshness.authoritative.project_revision, '20');
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('a non-auth partial failure retains the confirmed parts with their as-of', async () => {
  const upstream = await overviewUpstream({
    'workstreams.list': (_q, r) => r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ id: 'backend' }, { id: 'frontend' }], next_cursor: null } })),
    'work.list:backend': (_q, r) => r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ work_id: 'api-1' }], total: 3, next_cursor: null } })),
    'work.list:frontend': (_q, r) => {
      r.writeHead(500);
      r.end(JSON.stringify({ code: 'DatabaseUnavailable', message: 'synthetic storage failure' }));
    },
    'capabilities': (_q, r) => r.end(JSON.stringify({ identity: { actor_id: 'member' } })),
  });
  const bridge = await startLiveBridge(upstream.base);
  try {
    const overview = await req(bridge.base, 'GET', '/api/team/overview?project=demo');
    assert.equal(overview.json.ok, true, JSON.stringify(overview.json));
    assert.deepEqual(overview.json.works.map((w) => w.key), ['api-1']);
    const coverage = overview.json.coverage;
    assert.equal(coverage.succeeded, 1);
    assert.equal(coverage.failed, 1);
    const failed = coverage.streams.find((s) => s.workstream_id === 'frontend');
    assert.equal(failed.status, 'failed');
    assert.equal(failed.error_code, 'DatabaseUnavailable');
    assert.equal(failed.works_enumerated, 0);
    const backend = coverage.streams.find((s) => s.workstream_id === 'backend');
    assert.equal(backend.status, 'succeeded');
    assert.deepEqual(backend.as_of, { project_revision: '20', source_snapshot_id: 'snap-1', coordinator_epoch: 'epoch-1' });
    // The failed part's total is unknown, so the composition has no total.
    assert.equal(coverage.works_total, null);
    assert.equal(coverage.works_enumerated, 1);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('an auth revocation mid-composition clears everything instead of retaining restricted content', async () => {
  const upstream = await overviewUpstream({
    'workstreams.list': (_q, r) => r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ id: 'backend' }, { id: 'frontend' }], next_cursor: null } })),
    'work.list:backend': (_q, r) => r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ work_id: 'api-1' }], total: 3, next_cursor: null } })),
    'work.list:frontend': (_q, r) => {
      r.writeHead(403);
      r.end(JSON.stringify({ code: 'Forbidden', message: 'grant revoked' }));
    },
    'capabilities': (_q, r) => r.end(JSON.stringify({ identity: { actor_id: 'member' } })),
  });
  const bridge = await startLiveBridge(upstream.base);
  try {
    const overview = await req(bridge.base, 'GET', '/api/team/overview?project=demo');
    assert.equal(overview.json.ok, false);
    assert.equal(overview.json.error.code, 'Forbidden');
    assert.equal(overview.json.works, undefined);
    assert.equal(overview.json.coverage, undefined);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('an enumeration that hits the page cap is declared truncated, never counted as all', async () => {
  const upstream = await overviewUpstream({
    'workstreams.list': (_q, r) => r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ id: 'backend' }, { id: 'frontend' }], next_cursor: null } })),
    'work.list:backend': (q, r) => {
      const page = q.cursor ? Number(q.cursor.slice(1)) : 0;
      r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ work_id: `api-${page}` }], total: 150, next_cursor: `c${page + 1}` } }));
    },
    'work.list:frontend': (_q, r) => r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ work_id: 'ui-1' }], total: 1, next_cursor: null } })),
    'capabilities': (_q, r) => r.end(JSON.stringify({ identity: { actor_id: 'member' } })),
  });
  const bridge = await startLiveBridge(upstream.base);
  try {
    const overview = await req(bridge.base, 'GET', '/api/team/overview?project=demo');
    assert.equal(overview.json.ok, true, JSON.stringify(overview.json));
    const backend = overview.json.coverage.streams.find((s) => s.workstream_id === 'backend');
    assert.equal(backend.truncated, true);
    assert.equal(typeof backend.next_cursor, 'string');
    assert.equal(backend.works_enumerated, 100);
    assert.equal(backend.works_total, 150);
    assert.equal(overview.json.coverage.truncated, true);
    assert.equal(overview.json.coverage.works_enumerated, 101);
    assert.equal(overview.json.coverage.works_total, 151);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('a truncated authorized-scope enumeration is declared instead of silently narrowing the scope', async () => {
  const upstream = await overviewUpstream({
    'workstreams.list': (q, r) => {
      const page = q.cursor ? Number(q.cursor.slice(1)) : 0;
      r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ id: `stream-${page}` }], next_cursor: `c${page + 1}` } }));
    },
    // Every enumerated stream reads as an empty list with a reported total.
    'work.list': (_q, r) => r.end(JSON.stringify({ ...ENVELOPE, data: { items: [], total: 0, next_cursor: null } })),
    'capabilities': (_q, r) => r.end(JSON.stringify({ identity: { actor_id: 'member' } })),
  });
  const bridge = await startLiveBridge(upstream.base);
  try {
    const overview = await req(bridge.base, 'GET', '/api/team/overview?project=demo');
    assert.equal(overview.json.ok, true, JSON.stringify(overview.json));
    assert.equal(overview.json.coverage.scope.truncated, true);
    assert.equal(typeof overview.json.coverage.scope.next_cursor, 'string');
    assert.equal(overview.json.coverage.scope.enumerated, 100);
    assert.equal(overview.json.coverage.truncated, true);
    // A truncated scope has no total even when every enumerated part reported one.
    assert.equal(overview.json.coverage.works_total, null);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('a stalled scoped list read is bounded and reported as a timeout, not as empty data', async () => {
  const upstream = await overviewUpstream({
    'workstreams.list': (_q, r) => r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ id: 'backend' }], next_cursor: null } })),
    'work.list:backend': () => {}, // never answers
    'capabilities': (_q, r) => r.end(JSON.stringify({ identity: { actor_id: 'member' } })),
  });
  const bridge = await startLiveBridge(upstream.base);
  try {
    const started = Date.now();
    const overview = await req(bridge.base, 'GET', '/api/team/overview?project=demo', { timeoutMs: 8000 });
    assert.ok(Date.now() - started < 9000);
    assert.equal(overview.json.ok, false);
    assert.equal(overview.json.error.code, 'ReadTimeout');
    assert.equal(overview.json.works, undefined);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('work detail presents report, authoritative and page-read clocks side by side', async () => {
  const runtime = { state: 'in_progress', work_version: '7', last_fence: '3', recovery_blocked: false, selected_completion_id: null };
  const observedAt = Date.now();
  let progress = { phase: 'delivered', summary: 'Implementation submitted', reported_at_unix_ms: 1000,
    reported_contract_hash: 'current', recorded_project_revision: '19', client_observed_at_unix_ms: null, provenance: 'caller_declared' };
  const upstream = await startMockUpstream((_request, response) => {
    response.setHeader('content-type', 'application/json');
    response.end(JSON.stringify({ ...ENVELOPE, workstream_id: 'stream', data: {
      work_id: 'WORK', contract_hash: 'current', runtime: { ...runtime }, context_complete: true,
      visible_contract: { acceptance: ['Check the result'], required_dependencies: [] },
      snapshot: { version: 1, consistency: 'repeatable_read', project_revision: '20', source_snapshot_id: 'snap-1',
        coordinator_epoch: 'epoch-1', queried_at_unix_ms: observedAt },
      observation: { work_id: 'WORK', contract_hash: 'current', observed_at_unix_ms: observedAt, runtime: { ...runtime },
        session: { id: 'session', actor_name: 'Member', client_id: 'client' },
        ...(progress ? { progress } : {}),
        guidance: { code: 'inspect_delivery', action: { note: 'Inspect the current candidate' } }, pr_deliveries: [] },
    } }));
  });
  const bridge = await startLiveBridge(upstream.base);
  try {
    const started = Date.now();
    const detail = await req(bridge.base, 'GET', '/api/team/work?project=demo&work=WORK&workstream=stream&contract=current');
    assert.equal(detail.json.ok, true, JSON.stringify(detail.json));
    const freshness = detail.json.freshness;
    assert.deepEqual(freshness.report_received, { status: 'measured', at_unix_ms: 1000, project_revision: '19' });
    assert.equal(freshness.authoritative.status, 'measured');
    assert.equal(freshness.authoritative.at_unix_ms, observedAt);
    assert.equal(freshness.authoritative.project_revision, '20');
    assert.ok(freshness.page_read.at_unix_ms >= started && freshness.page_read.at_unix_ms <= Date.now());
    progress = null;
    const unmeasured = await req(bridge.base, 'GET', '/api/team/work?project=demo&work=WORK&workstream=stream&contract=current');
    assert.equal(unmeasured.json.ok, true, JSON.stringify(unmeasured.json));
    assert.deepEqual(unmeasured.json.freshness.report_received, { status: 'not_measured' });
    assert.equal(unmeasured.json.freshness.authoritative.status, 'measured');
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

// --- Plane vocabulary: measured | stale | failed | not_measured, never substituted ---

test('a report revision without a receipt time is measured but never backdated to the page clock', () => {
  const freshness = readFreshness({
    ...ENVELOPE,
    data: { work_id: 'WORK', observation: { progress: { recorded_project_revision: '19' } } },
  }, 5000);
  assert.deepEqual(freshness.report_received, { status: 'measured', project_revision: '19' });
  assert.deepEqual(freshness.page_read, { status: 'measured', at_unix_ms: 5000 });
});

test('a report receipt time without a revision is measured', () => {
  const freshness = readFreshness({
    ...ENVELOPE,
    data: { work_id: 'WORK', observation: { progress: { reported_at_unix_ms: 1000 } } },
  }, 5000);
  assert.deepEqual(freshness.report_received, { status: 'measured', at_unix_ms: 1000 });
});

test('an empty progress record is not a measurement', () => {
  const freshness = readFreshness({
    ...ENVELOPE,
    data: { work_id: 'WORK', observation: { progress: {} } },
  }, 5000);
  assert.deepEqual(freshness.report_received, { status: 'not_measured' });
});

test('a top-level progress record is measured the same as a nested one', () => {
  const freshness = readFreshness({
    ...ENVELOPE,
    data: { work_id: 'WORK', progress: { reported_at_unix_ms: 1000, recorded_project_revision: '19' } },
  }, 5000);
  assert.deepEqual(freshness.report_received, { status: 'measured', at_unix_ms: 1000, project_revision: '19' });
});

test('an authoritative measurement without a query time never borrows the page clock', () => {
  const freshness = readFreshness({ ...ENVELOPE, data: { work_id: 'WORK' } }, 5000);
  assert.deepEqual(freshness.authoritative, {
    status: 'measured',
    project_revision: '20',
    source_snapshot_id: 'snap-1',
    coordinator_epoch: 'epoch-1',
    stale_after_ms: OBSERVATION_STALE_AFTER_MS,
  });
});

test('the authoritative query time falls back to the observation time, never to the page clock', () => {
  const topLevel = readFreshness({ ...ENVELOPE, data: { work_id: 'WORK', observed_at_unix_ms: 1234 } }, 5000);
  assert.equal(topLevel.authoritative.at_unix_ms, 1234);
  assert.equal(topLevel.authoritative.age_ms, 3766);
  const nested = readFreshness({
    ...ENVELOPE,
    data: { work_id: 'WORK', observation: { observed_at_unix_ms: 1234 } },
  }, 5000);
  assert.equal(nested.authoritative.at_unix_ms, 1234);
});

test('a non-numeric envelope revision is not a measurement', () => {
  const freshness = readFreshness({ ...ENVELOPE, project_revision: 'rev-20', data: { work_id: 'WORK' } }, 5000);
  assert.deepEqual(freshness.authoritative, { status: 'not_measured' });
});

test('an incomplete envelope is not_measured, never a partial measurement', () => {
  const noEpoch = { ...ENVELOPE, data: { work_id: 'WORK' } };
  delete noEpoch.coordinator_epoch;
  assert.deepEqual(readFreshness(noEpoch, 5000).authoritative, { status: 'not_measured' });
  const noSource = { ...ENVELOPE, data: { work_id: 'WORK' } };
  delete noSource.source_snapshot_id;
  assert.deepEqual(readFreshness(noSource, 5000).authoritative, { status: 'not_measured' });
});

test('a service-declared stale report reads stale and surfaces its ordering basis and bound', () => {
  const freshness = readFreshness({
    ...ENVELOPE,
    data: {
      work_id: 'WORK',
      reporting: { stale_after_ms: 900000 },
      observation: {
        progress: {
          reported_at_unix_ms: 1000, recorded_project_revision: '19',
          stale: true, report_order_basis: 'recorded_project_revision',
        },
      },
    },
  }, 5000);
  assert.deepEqual(freshness.report_received, {
    status: 'stale',
    at_unix_ms: 1000,
    project_revision: '19',
    report_order_basis: 'recorded_project_revision',
    stale_after_ms: 900000,
    age_ms: 4000,
  });
});

test('a report older than the service-declared bound reads stale with the bound and age reported', () => {
  const freshness = readFreshness({
    ...ENVELOPE,
    data: {
      work_id: 'WORK',
      reporting: { stale_after_ms: 100 },
      observation: { progress: { reported_at_unix_ms: 1000, recorded_project_revision: '19' } },
    },
  }, 5000);
  assert.equal(freshness.report_received.status, 'stale');
  assert.equal(freshness.report_received.stale_after_ms, 100);
  assert.equal(freshness.report_received.age_ms, 4000);
});

test('the authoritative plane always uses the bridge-declared bound, never the report bound', () => {
  // The response declares the report bound (15 minutes) and its query time is
  // 10 minutes old: the authoritative plane is stale by the bridge's own
  // declared bound, the report plane is still inside the service's bound.
  const readAt = 10000000;
  const freshness = readFreshness({
    ...ENVELOPE,
    data: {
      work_id: 'WORK',
      reporting: { stale_after_ms: 900000 },
      snapshot: { version: 1, queried_at_unix_ms: readAt - 600000 },
      observation: { progress: { reported_at_unix_ms: readAt - 600000, recorded_project_revision: '19' } },
    },
  }, readAt);
  assert.equal(freshness.authoritative.status, 'stale');
  assert.equal(freshness.authoritative.stale_after_ms, OBSERVATION_STALE_AFTER_MS);
  assert.equal(freshness.authoritative.age_ms, 600000);
  assert.equal(freshness.report_received.status, 'measured');
  assert.equal(freshness.report_received.stale_after_ms, 900000);
  assert.equal(freshness.report_received.age_ms, 600000);
  // A fresh measurement stays measured under the same bridge bound.
  const fresh = readFreshness({
    ...ENVELOPE,
    data: { work_id: 'WORK', snapshot: { version: 1, queried_at_unix_ms: readAt - 1 } },
  }, readAt);
  assert.equal(fresh.authoritative.status, 'measured');
  assert.equal(fresh.authoritative.age_ms, 1);
});

test('a stale report declaration never marks the authoritative plane stale', () => {
  const freshness = readFreshness({
    ...ENVELOPE,
    data: {
      work_id: 'WORK',
      snapshot: { version: 1, queried_at_unix_ms: 4999 },
      observation: { progress: { reported_at_unix_ms: 4999, recorded_project_revision: '19', stale: true } },
    },
  }, 5000);
  assert.equal(freshness.report_received.status, 'stale');
  assert.equal(freshness.authoritative.status, 'measured');
});

test('the reporting block is read from the observation as well as the top level', () => {
  const nested = readFreshness({
    ...ENVELOPE,
    data: {
      work_id: 'WORK',
      observation: {
        reporting: { stale_after_ms: 100 },
        progress: { reported_at_unix_ms: 1000, recorded_project_revision: '19' },
      },
    },
  }, 5000);
  assert.equal(nested.report_received.status, 'stale');
  assert.equal(nested.report_received.stale_after_ms, 100);
  const topLevel = readFreshness({
    ...ENVELOPE,
    data: {
      work_id: 'WORK',
      reporting: { stale_after_ms: 100 },
      observation: { progress: { reported_at_unix_ms: 1000, recorded_project_revision: '19' } },
    },
  }, 5000);
  assert.equal(topLevel.report_received.status, 'stale');
  assert.equal(topLevel.report_received.stale_after_ms, 100);
});

// --- Failed reads keep the clocks instead of dropping them ---

test('a failed read reports its planes as failed with the error code and keeps the page clock', async () => {
  const upstream = await startMockUpstream((_request, response) => {
    response.writeHead(500);
    response.end(JSON.stringify({ code: 'DatabaseUnavailable', message: 'synthetic storage failure' }));
  });
  const bridge = await startLiveBridge(upstream.base);
  try {
    const started = Date.now();
    const read = await req(bridge.base, 'POST', '/api/team/read', {
      body: { project: 'demo', query: { protocol_version: 1, op: 'work.snapshot', work_id: 'WORK', workstream_id: 'stream' } },
    });
    assert.equal(read.json.ok, false);
    assert.equal(read.json.error.code, 'DatabaseUnavailable');
    assert.deepEqual(read.json.freshness.report_received, { status: 'failed', error_code: 'DatabaseUnavailable' });
    assert.deepEqual(read.json.freshness.authoritative, { status: 'failed', error_code: 'DatabaseUnavailable' });
    assert.equal(read.json.freshness.page_read.status, 'measured');
    assert.ok(read.json.freshness.page_read.at_unix_ms >= started && read.json.freshness.page_read.at_unix_ms <= Date.now());
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('a failed work detail read reports its planes as failed instead of dropping the clocks', async () => {
  const upstream = await startMockUpstream((_request, response) => {
    response.writeHead(500);
    response.end(JSON.stringify({ code: 'DatabaseUnavailable', message: 'synthetic storage failure' }));
  });
  const bridge = await startLiveBridge(upstream.base);
  try {
    const detail = await req(bridge.base, 'GET', '/api/team/work?project=demo&work=WORK&workstream=stream');
    assert.equal(detail.json.ok, false);
    assert.equal(detail.json.error.code, 'DatabaseUnavailable');
    assert.deepEqual(detail.json.freshness.report_received, { status: 'failed', error_code: 'DatabaseUnavailable' });
    assert.deepEqual(detail.json.freshness.authoritative, { status: 'failed', error_code: 'DatabaseUnavailable' });
    assert.equal(detail.json.freshness.page_read.status, 'measured');
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

// --- Attribution: single-object reads must echo the requested identity ---

test('the echo registry refuses an omitted identity per single-object op class', () => {
  for (const op of ['work.prepare', 'work.snapshot', 'work.observe',
    'delivery.neutral.inspect', 'delivery.submission.describe', 'delivery.neutral.outcome',
    'delivery.source.status']) {
    const query = { protocol_version: 1, op, work_id: 'WORK' };
    assert.equal(readAttributionError(query, { ...ENVELOPE, data: {} }).code, 'BadGateway', `${op} omitted`);
    assert.equal(readAttributionError(query, { ...ENVELOPE, data: { work_id: 'WORK' } }), null, `${op} echoed`);
    assert.equal(readAttributionError(query, { ...ENVELOPE, data: { work_id: 'OTHER' } }).code, 'BadGateway', `${op} mismatched`);
  }
  // delivery.inspect nests its work echo inside delivery (D37).
  const deliveryQuery = { protocol_version: 1, op: 'delivery.inspect', work_id: 'WORK' };
  assert.equal(readAttributionError(deliveryQuery, { ...ENVELOPE, data: {} }).code, 'BadGateway', 'delivery omitted');
  assert.equal(readAttributionError(deliveryQuery, { ...ENVELOPE, data: { delivery: { work_id: 'WORK' } } }), null, 'delivery echoed');
  assert.equal(readAttributionError(deliveryQuery, { ...ENVELOPE, data: { delivery: { work_id: 'OTHER' } } }).code, 'BadGateway', 'delivery mismatched');
  // review.inspect echoes the work and the round inside the review object.
  const reviewQuery = { protocol_version: 1, op: 'review.inspect', work_id: 'WORK', review_round_id: 'round-1' };
  assert.equal(readAttributionError(reviewQuery, { ...ENVELOPE, data: { work_id: 'WORK', review: { round_id: 'round-1' } } }).code, 'BadGateway', 'review work omitted');
  assert.equal(readAttributionError(reviewQuery, { ...ENVELOPE, data: { work_id: 'WORK', review: { work_id: 'WORK' } } }).code, 'BadGateway', 'review round omitted');
  assert.equal(readAttributionError(reviewQuery, { ...ENVELOPE, data: { review: { work_id: 'WORK', round_id: 'round-1' } } }), null, 'review echoed');
  // delivery.integration.inspect echoes the request as integration_id.
  const integrationQuery = { protocol_version: 1, op: 'delivery.integration.inspect', work_id: 'WORK', request_id: 'request-1' };
  assert.equal(readAttributionError(integrationQuery, { ...ENVELOPE, data: { work_id: 'WORK' } }).code, 'BadGateway', 'integration omitted');
  assert.equal(readAttributionError(integrationQuery, { ...ENVELOPE, data: { work_id: 'WORK', integration_id: 'request-1' } }), null, 'integration echoed');
  // A list read names no object: omission is acceptable.
  assert.equal(readAttributionError(
    { protocol_version: 1, op: 'work.list', workstream_id: 'stream' },
    { ...ENVELOPE, workstream_id: 'stream', data: { items: [] } }
  ), null, 'list read');
  // work.admission and work.recovery carry no upstream object echo today and
  // stay attributable only by their request binding (registry-exempt).
  assert.equal(readAttributionError(
    { protocol_version: 1, op: 'work.recovery', work_id: 'WORK' },
    { ...ENVELOPE, data: { items: [] } }
  ), null, 'echo-exempt op');
});

test('the generic read refuses single-object responses that omit the requested identity', async () => {
  let result;
  const upstream = await startMockUpstream((_request, response) => response.end(JSON.stringify(result)));
  const bridge = await startLiveBridge(upstream.base);
  const query = { protocol_version: 1, op: 'work.snapshot', work_id: 'WORK', workstream_id: 'stream' };
  try {
    result = { ...ENVELOPE, workstream_id: 'stream', data: {} };
    const omitted = await req(bridge.base, 'POST', '/api/team/read', { body: { project: 'demo', query } });
    assert.equal(omitted.json.error.code, 'BadGateway');
    result = { ...ENVELOPE, workstream_id: 'stream', data: { work_id: 'WORK' } };
    const echoed = await req(bridge.base, 'POST', '/api/team/read', { body: { project: 'demo', query } });
    assert.equal(echoed.json.ok, true, JSON.stringify(echoed.json));
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('the coordination detail pins its workstream even when the response omits it', async () => {
  let result;
  const upstream = await startMockUpstream((_request, response) => response.end(JSON.stringify(result)));
  const bridge = await startLiveBridge(upstream.base);
  const query = { protocol_version: 1, op: 'work.prepare', work_id: 'WORK', workstream_id: 'stream' };
  try {
    // The generic read accepts an unattributed-workstream response (nothing to
    // compare); the coordination detail always selects one and must refuse it.
    result = { ...ENVELOPE, data: { work_id: 'WORK' } };
    const viaRead = await req(bridge.base, 'POST', '/api/team/read', { body: { project: 'demo', query } });
    assert.equal(viaRead.json.ok, true, JSON.stringify(viaRead.json));
    const viaDetail = await req(bridge.base, 'POST', '/api/team/inbox-detail', { body: { project: 'demo', query } });
    assert.equal(viaDetail.json.error.code, 'BadGateway');
    result = { ...ENVELOPE, workstream_id: 'other-stream', data: { work_id: 'WORK' } };
    const mismatched = await req(bridge.base, 'POST', '/api/team/inbox-detail', { body: { project: 'demo', query } });
    assert.equal(mismatched.json.error.code, 'BadGateway');
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('a non-numeric envelope revision is refused before attribution', async () => {
  const result = { ...ENVELOPE, project_revision: 'rev-20', workstream_id: 'stream', data: { work_id: 'WORK' } };
  const upstream = await startMockUpstream((_request, response) => response.end(JSON.stringify(result)));
  const bridge = await startLiveBridge(upstream.base);
  try {
    const read = await req(bridge.base, 'POST', '/api/team/read', {
      body: { project: 'demo', query: { protocol_version: 1, op: 'work.snapshot', work_id: 'WORK', workstream_id: 'stream' } },
    });
    assert.equal(read.json.error.code, 'BadGateway');
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

// --- Auth revocation clears, for every auth failure code ---

test('an Unauthenticated reply mid-composition clears everything', async () => {
  const upstream = await overviewUpstream({
    'workstreams.list': (_q, r) => r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ id: 'backend' }, { id: 'frontend' }], next_cursor: null } })),
    'work.list:backend': (_q, r) => r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ work_id: 'api-1' }], total: 3, next_cursor: null } })),
    'work.list:frontend': (_q, r) => { r.writeHead(401); r.end(JSON.stringify({})); },
    'capabilities': (_q, r) => r.end(JSON.stringify({ identity: { actor_id: 'member' } })),
  });
  const bridge = await startLiveBridge(upstream.base);
  try {
    const overview = await req(bridge.base, 'GET', '/api/team/overview?project=demo');
    assert.equal(overview.json.ok, false);
    assert.equal(overview.json.error.code, 'Unauthenticated');
    assert.equal(overview.json.works, undefined);
    assert.equal(overview.json.coverage, undefined);
    assert.deepEqual(overview.json.freshness.authoritative, { status: 'failed', error_code: 'Unauthenticated' });
    // A failed composition has no report plane to fail: it stays not_measured.
    assert.deepEqual(overview.json.freshness.report_received, { status: 'not_measured' });
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('a SessionExpired reply mid-composition clears everything', async () => {
  const upstream = await overviewUpstream({
    'workstreams.list': (_q, r) => r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ id: 'backend' }, { id: 'frontend' }], next_cursor: null } })),
    'work.list:backend': (_q, r) => r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ work_id: 'api-1' }], total: 3, next_cursor: null } })),
    'work.list:frontend': (_q, r) => { r.writeHead(401); r.end(JSON.stringify({ code: 'SessionExpired' })); },
    'capabilities': (_q, r) => r.end(JSON.stringify({ identity: { actor_id: 'member' } })),
  });
  const bridge = await startLiveBridge(upstream.base);
  try {
    const overview = await req(bridge.base, 'GET', '/api/team/overview?project=demo');
    assert.equal(overview.json.ok, false);
    assert.equal(overview.json.error.code, 'SessionExpired');
    assert.equal(overview.json.works, undefined);
    assert.equal(overview.json.coverage, undefined);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

// --- Paging as-of and totals ---

test('pages of one stream that mix revisions claim no as-of but keep their works', async () => {
  const upstream = await overviewUpstream({
    'workstreams.list': (_q, r) => r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ id: 'backend' }], next_cursor: null } })),
    'work.list:backend': (q, r) => r.end(JSON.stringify(q.cursor
      ? { ...ENVELOPE, project_revision: '21', data: { items: [{ work_id: 'api-2' }], total: 2, next_cursor: null } }
      : { ...ENVELOPE, data: { items: [{ work_id: 'api-1' }], total: 2, next_cursor: 'b2' } })),
    'capabilities': (_q, r) => r.end(JSON.stringify({ identity: { actor_id: 'member' } })),
  });
  const bridge = await startLiveBridge(upstream.base);
  try {
    const overview = await req(bridge.base, 'GET', '/api/team/overview?project=demo');
    assert.equal(overview.json.ok, true, JSON.stringify(overview.json));
    const backend = overview.json.coverage.streams.find((s) => s.workstream_id === 'backend');
    assert.equal(backend.status, 'succeeded');
    assert.equal(backend.works_enumerated, 2);
    assert.equal(backend.as_of, null);
    // The composition cannot claim one revision from mixed pages.
    assert.equal(overview.json.freshness.authoritative.status, 'not_measured');
    assert.deepEqual(overview.json.works.map((w) => w.key), ['api-1', 'api-2']);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('a page with an incomplete envelope triple claims no as-of', async () => {
  const upstream = await overviewUpstream({
    'workstreams.list': (_q, r) => r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ id: 'backend' }], next_cursor: null } })),
    'work.list:backend': (q, r) => {
      if (!q.cursor) {
        r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ work_id: 'api-1' }], next_cursor: 'b2' } }));
        return;
      }
      const incomplete = { ...ENVELOPE, data: { items: [{ work_id: 'api-2' }], next_cursor: null } };
      delete incomplete.coordinator_epoch;
      r.end(JSON.stringify(incomplete));
    },
    'capabilities': (_q, r) => r.end(JSON.stringify({ identity: { actor_id: 'member' } })),
  });
  const bridge = await startLiveBridge(upstream.base);
  try {
    const overview = await req(bridge.base, 'GET', '/api/team/overview?project=demo');
    assert.equal(overview.json.ok, true, JSON.stringify(overview.json));
    const backend = overview.json.coverage.streams.find((s) => s.workstream_id === 'backend');
    assert.equal(backend.status, 'succeeded');
    assert.equal(backend.as_of, null);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('a truncated stream with mixed page revisions declares truncation and no as-of', async () => {
  const upstream = await overviewUpstream({
    'workstreams.list': (_q, r) => r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ id: 'backend' }], next_cursor: null } })),
    'work.list:backend': (q, r) => {
      const page = q.cursor ? Number(q.cursor.slice(1)) : 0;
      r.end(JSON.stringify({
        ...ENVELOPE, project_revision: page % 2 ? '21' : '20',
        data: { items: [{ work_id: `api-${page}` }], total: 150, next_cursor: `c${page + 1}` },
      }));
    },
    'capabilities': (_q, r) => r.end(JSON.stringify({ identity: { actor_id: 'member' } })),
  });
  const bridge = await startLiveBridge(upstream.base);
  try {
    const overview = await req(bridge.base, 'GET', '/api/team/overview?project=demo');
    assert.equal(overview.json.ok, true, JSON.stringify(overview.json));
    const backend = overview.json.coverage.streams.find((s) => s.workstream_id === 'backend');
    assert.equal(backend.truncated, true);
    assert.equal(backend.works_enumerated, 100);
    assert.equal(backend.as_of, null);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('a negative page total is not a total', async () => {
  const upstream = await overviewUpstream({
    'workstreams.list': (_q, r) => r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ id: 'backend' }, { id: 'frontend' }], next_cursor: null } })),
    'work.list:backend': (_q, r) => r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ work_id: 'api-1' }], total: -3, next_cursor: null } })),
    'work.list:frontend': (_q, r) => r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ work_id: 'ui-1' }], next_cursor: null } })),
    'capabilities': (_q, r) => r.end(JSON.stringify({ identity: { actor_id: 'member' } })),
  });
  const bridge = await startLiveBridge(upstream.base);
  try {
    const overview = await req(bridge.base, 'GET', '/api/team/overview?project=demo');
    assert.equal(overview.json.ok, true, JSON.stringify(overview.json));
    const backend = overview.json.coverage.streams.find((s) => s.workstream_id === 'backend');
    assert.equal(backend.works_total, null);
    // One part without a total (and one with an invalid one) means no composition total.
    assert.equal(overview.json.coverage.works_total, null);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('a composition with a part that reported no total has no total', async () => {
  const upstream = await overviewUpstream({
    'workstreams.list': (_q, r) => r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ id: 'backend' }, { id: 'frontend' }], next_cursor: null } })),
    'work.list:backend': (_q, r) => r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ work_id: 'api-1' }], total: 5, next_cursor: null } })),
    'work.list:frontend': (_q, r) => r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ work_id: 'ui-1' }], next_cursor: null } })),
    'capabilities': (_q, r) => r.end(JSON.stringify({ identity: { actor_id: 'member' } })),
  });
  const bridge = await startLiveBridge(upstream.base);
  try {
    const overview = await req(bridge.base, 'GET', '/api/team/overview?project=demo');
    assert.equal(overview.json.ok, true, JSON.stringify(overview.json));
    assert.equal(overview.json.coverage.works_total, null);
    assert.equal(overview.json.coverage.works_enumerated, 2);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

// --- Partial failure keeps the confirmed pages (AWR-OBS-002 acceptance 3) ---

test('a mid-stream page failure retains the confirmed pages with their as-of, resume cursor and read time', async () => {
  const upstream = await overviewUpstream({
    'workstreams.list': (_q, r) => r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ id: 'backend' }, { id: 'frontend' }], next_cursor: null } })),
    'work.list:backend': (q, r) => {
      if (!q.cursor) {
        r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ work_id: 'api-1' }], total: 3, next_cursor: 'b2' } }));
        return;
      }
      r.writeHead(500);
      r.end(JSON.stringify({ code: 'DatabaseUnavailable', message: 'synthetic storage failure' }));
    },
    'work.list:frontend': (_q, r) => r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ work_id: 'ui-1' }], total: 1, next_cursor: null } })),
    'capabilities': (_q, r) => r.end(JSON.stringify({ identity: { actor_id: 'member' } })),
  });
  const bridge = await startLiveBridge(upstream.base);
  try {
    const overview = await req(bridge.base, 'GET', '/api/team/overview?project=demo');
    assert.equal(overview.json.ok, true, JSON.stringify(overview.json));
    // The confirmed first page is retained, not dropped with the failed part.
    assert.deepEqual(overview.json.works.map((w) => w.key), ['api-1', 'ui-1']);
    const backend = overview.json.coverage.streams.find((s) => s.workstream_id === 'backend');
    assert.equal(backend.status, 'failed');
    assert.equal(backend.error_code, 'DatabaseUnavailable');
    assert.equal(backend.works_enumerated, 1);
    assert.equal(backend.works_total, 3);
    assert.deepEqual(backend.as_of, { project_revision: '20', source_snapshot_id: 'snap-1', coordinator_epoch: 'epoch-1' });
    assert.equal(backend.next_cursor, 'b2');
    assert.ok(Number.isFinite(backend.read_at_unix_ms));
    assert.equal(overview.json.coverage.failed, 1);
    assert.equal(overview.json.coverage.works_total, null);
    assert.equal(overview.json.coverage.works_enumerated, 2);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('an auth failure on a later page clears everything instead of retaining the confirmed pages', async () => {
  const upstream = await overviewUpstream({
    'workstreams.list': (_q, r) => r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ id: 'backend' }], next_cursor: null } })),
    'work.list:backend': (q, r) => {
      if (!q.cursor) {
        r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ work_id: 'api-1' }], next_cursor: 'b2' } }));
        return;
      }
      r.writeHead(403);
      r.end(JSON.stringify({ code: 'Forbidden', message: 'grant revoked' }));
    },
    'capabilities': (_q, r) => r.end(JSON.stringify({ identity: { actor_id: 'member' } })),
  });
  const bridge = await startLiveBridge(upstream.base);
  try {
    const overview = await req(bridge.base, 'GET', '/api/team/overview?project=demo');
    assert.equal(overview.json.ok, false);
    assert.equal(overview.json.error.code, 'Forbidden');
    assert.equal(overview.json.works, undefined);
    assert.equal(overview.json.coverage, undefined);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

// --- One deadline bounds the whole composition ---

test('two stalled streams are bounded by one composition deadline, not by two page timeouts', async () => {
  const upstream = await overviewUpstream({
    'workstreams.list': (_q, r) => r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ id: 'stalled-a' }, { id: 'stalled-b' }], next_cursor: null } })),
    'work.list:stalled-a': () => {}, // never answers
    'work.list:stalled-b': () => {}, // never answers
    'capabilities': (_q, r) => r.end(JSON.stringify({ identity: { actor_id: 'member' } })),
  });
  const bridge = await startLiveBridge(upstream.base, { readTimeoutMs: 800, overviewDeadlineMs: 1000 });
  try {
    const started = Date.now();
    const overview = await req(bridge.base, 'GET', '/api/team/overview?project=demo', { timeoutMs: 5000 });
    const elapsed = Date.now() - started;
    assert.ok(elapsed < 1600, `elapsed ${elapsed}ms must stay under two page timeouts`);
    assert.equal(overview.json.ok, false);
    assert.equal(overview.json.error.code, 'ReadTimeout');
    assert.equal(overview.json.works, undefined);
    assert.deepEqual(overview.json.freshness.authoritative, { status: 'failed', error_code: 'ReadTimeout' });
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('a stalled stream is declared failed while healthy streams are still read within the deadline', async () => {
  const upstream = await overviewUpstream({
    'workstreams.list': (_q, r) => r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ id: 'stalled' }, { id: 'healthy' }], next_cursor: null } })),
    'work.list:stalled': () => {}, // never answers
    'work.list:healthy': (_q, r) => r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ work_id: 'ui-1' }], total: 1, next_cursor: null } })),
    'capabilities': (_q, r) => r.end(JSON.stringify({ identity: { actor_id: 'member' } })),
  });
  const bridge = await startLiveBridge(upstream.base, { readTimeoutMs: 800, overviewDeadlineMs: 5000 });
  try {
    const overview = await req(bridge.base, 'GET', '/api/team/overview?project=demo', { timeoutMs: 5000 });
    assert.equal(overview.json.ok, true, JSON.stringify(overview.json));
    const stalled = overview.json.coverage.streams.find((s) => s.workstream_id === 'stalled');
    assert.equal(stalled.status, 'failed');
    assert.equal(stalled.error_code, 'ReadTimeout');
    assert.equal(stalled.works_enumerated, 0);
    assert.ok(Number.isFinite(stalled.read_at_unix_ms));
    const healthy = overview.json.coverage.streams.find((s) => s.workstream_id === 'healthy');
    assert.equal(healthy.status, 'succeeded');
    assert.deepEqual(overview.json.works.map((w) => w.key), ['ui-1']);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

// --- The scope read that fails ---

test('a failed scope read keeps the confirmed streams and declares the scope failed', async () => {
  const upstream = await overviewUpstream({
    'workstreams.list': (q, r) => {
      if (!q.cursor) {
        r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ id: 'backend' }], total: 2, next_cursor: 's2' } }));
        return;
      }
      r.writeHead(500);
      r.end(JSON.stringify({ code: 'DatabaseUnavailable', message: 'synthetic storage failure' }));
    },
    'work.list:backend': (_q, r) => r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ work_id: 'api-1' }], total: 1, next_cursor: null } })),
    'capabilities': (_q, r) => r.end(JSON.stringify({ identity: { actor_id: 'member' } })),
  });
  const bridge = await startLiveBridge(upstream.base);
  try {
    const overview = await req(bridge.base, 'GET', '/api/team/overview?project=demo');
    assert.equal(overview.json.ok, true, JSON.stringify(overview.json));
    const scope = overview.json.coverage.scope;
    assert.equal(scope.status, 'failed');
    assert.equal(scope.error_code, 'DatabaseUnavailable');
    assert.equal(scope.enumerated, 1);
    // A failed scope is never a complete enumeration: truncated with the resume cursor.
    assert.equal(scope.truncated, true);
    assert.equal(scope.next_cursor, 's2');
    assert.ok(Number.isFinite(scope.read_at_unix_ms));
    // The confirmed stream is still read and retained.
    assert.deepEqual(overview.json.works.map((w) => w.key), ['api-1']);
    assert.equal(overview.json.coverage.succeeded, 1);
    // No total exists while the scope itself was not fully enumerated.
    assert.equal(overview.json.coverage.works_total, null);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('an auth failure during the scope read clears everything, even with confirmed streams', async () => {
  const upstream = await overviewUpstream({
    'workstreams.list': (q, r) => {
      if (!q.cursor) {
        r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ id: 'backend' }], next_cursor: 's2' } }));
        return;
      }
      r.writeHead(403);
      r.end(JSON.stringify({ code: 'Forbidden', message: 'grant revoked' }));
    },
    'work.list:backend': (_q, r) => r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ work_id: 'api-1' }], total: 1, next_cursor: null } })),
    'capabilities': (_q, r) => r.end(JSON.stringify({ identity: { actor_id: 'member' } })),
  });
  const bridge = await startLiveBridge(upstream.base);
  try {
    const overview = await req(bridge.base, 'GET', '/api/team/overview?project=demo');
    assert.equal(overview.json.ok, false);
    assert.equal(overview.json.error.code, 'Forbidden');
    assert.equal(overview.json.works, undefined);
    assert.equal(overview.json.coverage, undefined);
    assert.deepEqual(overview.json.freshness.authoritative, { status: 'failed', error_code: 'Forbidden' });
    assert.deepEqual(overview.json.freshness.report_received, { status: 'not_measured' });
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('a scope read that confirms nothing fails closed', async () => {
  const upstream = await overviewUpstream({
    'workstreams.list': (_q, r) => {
      r.writeHead(500);
      r.end(JSON.stringify({ code: 'DatabaseUnavailable', message: 'synthetic storage failure' }));
    },
    'capabilities': (_q, r) => r.end(JSON.stringify({ identity: { actor_id: 'member' } })),
  });
  const bridge = await startLiveBridge(upstream.base);
  try {
    const overview = await req(bridge.base, 'GET', '/api/team/overview?project=demo');
    assert.equal(overview.json.ok, false);
    assert.equal(overview.json.error.code, 'DatabaseUnavailable');
    assert.equal(overview.json.works, undefined);
    assert.equal(overview.json.coverage, undefined);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

// --- The deadline and the timeouts ---

test('a stream whose first page starts after the deadline fails without a request', async () => {
  const requested = [];
  // A fake clock decides the deadline; the page timeout still finishes the
  // stalled page on a real short timer. The fake clock starts at a constant
  // far from the real clock, so this test also pins the opts.now option
  // itself: any deadline arithmetic that read Date.now() would see the
  // deadline in the remote past and the stalled page would never start
  // (requested would stay empty), and a deadlineAt built from Date.now()
  // would let the late page out (requested would gain 'late').
  let fakeNow = 1_000_000;
  const upstream = await overviewUpstream({
    'workstreams.list': (_q, r) => r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ id: 'stalled' }, { id: 'late' }], next_cursor: null } })),
    'work.list:stalled': () => { requested.push('stalled'); fakeNow += 10000; }, // never answers
    'work.list:late': (_q, r) => { requested.push('late'); r.end(JSON.stringify({ ...ENVELOPE, data: { items: [], next_cursor: null } })); },
    'capabilities': (_q, r) => r.end(JSON.stringify({ identity: { actor_id: 'member' } })),
  });
  // The page timeout (100ms real) is the smaller bound for the stalled page
  // — no same-instant race with the deadline (400ms of fake time), and the
  // clock is already 10s past the deadline when the late page would start.
  const bridge = await startLiveBridge(upstream.base, {
    readTimeoutMs: 100, overviewDeadlineMs: 400, now: () => fakeNow,
  });
  try {
    const overview = await req(bridge.base, 'GET', '/api/team/overview?project=demo', { timeoutMs: 5000 });
    assert.equal(overview.json.ok, false);
    assert.equal(overview.json.error.code, 'ReadTimeout');
    // The stalled stream burned the deadline; the late stream's first page
    // never started — no request was issued for it.
    assert.deepEqual(requested, ['stalled']);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('a page that would start exactly at the deadline is not sent', async () => {
  const requested = [];
  let fakeNow = 1_000_000;
  const upstream = await overviewUpstream({
    'workstreams.list': (_q, r) => r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ id: 'stalled' }, { id: 'late' }], next_cursor: null } })),
    // The clock stops exactly on the deadline while this page never answers.
    'work.list:stalled': () => { requested.push('stalled'); fakeNow += 400; },
    'work.list:late': (_q, r) => { requested.push('late'); r.end(JSON.stringify({ ...ENVELOPE, data: { items: [], next_cursor: null } })); },
    'capabilities': (_q, r) => r.end(JSON.stringify({ identity: { actor_id: 'member' } })),
  });
  const bridge = await startLiveBridge(upstream.base, {
    readTimeoutMs: 100, overviewDeadlineMs: 400, now: () => fakeNow,
  });
  try {
    const overview = await req(bridge.base, 'GET', '/api/team/overview?project=demo', { timeoutMs: 5000 });
    assert.equal(overview.json.ok, false);
    assert.equal(overview.json.error.code, 'ReadTimeout');
    // remaining == 0 is refused by `remaining <= 0`. This case cannot
    // distinguish `< 0` from `<= 0`: with `< 0` the late page would leave
    // with an already-aborted signal (AbortSignal.timeout(0)) and the fetch
    // would reject before any request reached the upstream, so `requested`
    // would still be ['stalled'] — that fault is equivalent here.
    assert.deepEqual(requested, ['stalled']);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('the capabilities read is refused when the deadline has passed before it starts', async () => {
  // The fake clock starts far in the future and jumps past the deadline when
  // the last list is answered, so only the 1ms floor remains for the
  // capabilities read. Its answer comes 100ms later: the 1ms abort always
  // wins, while a read that computed its budget from Date.now() would see
  // the whole 4s page timeout and succeed — red. (An instant answer would
  // race the 1ms abort and make this test flaky.)
  let fakeNow = 9_000_000_000_000;
  const upstream = await overviewUpstream({
    'workstreams.list': (_q, r) => r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ id: 'backend' }], next_cursor: null } })),
    'work.list:backend': (_q, r) => { fakeNow += 10000; r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ work_id: 'api-1' }], total: 1, next_cursor: null } })); },
    'capabilities': (_q, r) => setTimeout(() => r.end(JSON.stringify({ identity: { actor_id: 'member' } })), 100),
  });
  const bridge = await startLiveBridge(upstream.base, { overviewDeadlineMs: 400, now: () => fakeNow });
  try {
    const overview = await req(bridge.base, 'GET', '/api/team/overview?project=demo', { timeoutMs: 5000 });
    assert.equal(overview.json.ok, false);
    assert.equal(overview.json.error.code, 'ReadTimeout');
    assert.equal(overview.json.works, undefined);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('the capabilities read is bounded by what is left of the deadline', async () => {
  const upstream = await overviewUpstream({
    'workstreams.list': (_q, r) => r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ id: 'backend' }], next_cursor: null } })),
    'work.list:backend': (_q, r) => r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ work_id: 'api-1' }], total: 1, next_cursor: null } })),
    'capabilities': (_q, r) => setTimeout(() => r.end(JSON.stringify({ identity: { actor_id: 'member' } })), 1500),
  });
  // The composition deadline (500ms) is the smaller bound, not the page
  // timeout (default 4s): the lists answer at once, so ~500ms are left when
  // the capabilities read starts; its answer would come at 1500ms. A version
  // bounded only by readTimeoutMs would wait for it and succeed.
  const bridge = await startLiveBridge(upstream.base, { overviewDeadlineMs: 500 });
  try {
    const started = Date.now();
    const overview = await req(bridge.base, 'GET', '/api/team/overview?project=demo', { timeoutMs: 5000 });
    const elapsed = Date.now() - started;
    assert.ok(elapsed < 1200, `elapsed ${elapsed}ms must stay near the 500ms deadline, not wait for the 1500ms answer`);
    assert.equal(overview.json.ok, false);
    assert.equal(overview.json.error.code, 'ReadTimeout');
    assert.equal(overview.json.works, undefined);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('a stalled page honors the configured page timeout', async () => {
  const upstream = await overviewUpstream({
    'workstreams.list': (_q, r) => r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ id: 'stalled' }], next_cursor: null } })),
    'work.list:stalled': () => {}, // never answers
    'capabilities': (_q, r) => r.end(JSON.stringify({ identity: { actor_id: 'member' } })),
  });
  const bridge = await startLiveBridge(upstream.base, { readTimeoutMs: 500 });
  try {
    const started = Date.now();
    const overview = await req(bridge.base, 'GET', '/api/team/overview?project=demo', { timeoutMs: 5000 });
    const elapsed = Date.now() - started;
    assert.ok(elapsed < 1500, `elapsed ${elapsed}ms must honor the 500ms page timeout`);
    assert.equal(overview.json.ok, false);
    assert.equal(overview.json.error.code, 'ReadTimeout');
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

// --- A refused request is not a failed read ---

test('a request refused before any read carries unmeasured planes, not failed ones', async () => {
  let calls = 0;
  const upstream = await startMockUpstream((_request, response) => { calls++; response.end('{}'); });
  const bridge = await startLiveBridge(upstream.base);
  try {
    const read = await req(bridge.base, 'POST', '/api/team/read', {
      body: { project: 'demo', query: { protocol_version: 1, op: 'work.drop', work_id: 'WORK' } },
    });
    assert.equal(read.json.ok, false);
    assert.equal(read.json.error.code, 'Unsupported');
    assert.deepEqual(read.json.freshness.report_received, { status: 'not_measured' });
    assert.deepEqual(read.json.freshness.authoritative, { status: 'not_measured' });
    assert.equal(read.json.freshness.page_read.status, 'measured');
    assert.equal(calls, 0);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

// --- Retention: a failed part whose pages mixed revisions claims no as-of ---

test('a failed part whose pages mixed revisions claims no as-of', async () => {
  const upstream = await overviewUpstream({
    'workstreams.list': (_q, r) => r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ id: 'backend' }, { id: 'frontend' }], next_cursor: null } })),
    'work.list:backend': (q, r) => {
      const page = q.cursor ? Number(q.cursor.slice(1)) : 0;
      if (page === 0) {
        r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ work_id: 'api-1' }], next_cursor: 'c1' } }));
        return;
      }
      if (page === 1) {
        r.end(JSON.stringify({ ...ENVELOPE, project_revision: '21', data: { items: [{ work_id: 'api-2' }], next_cursor: 'c2' } }));
        return;
      }
      r.writeHead(500);
      r.end(JSON.stringify({ code: 'DatabaseUnavailable', message: 'synthetic storage failure' }));
    },
    'work.list:frontend': (_q, r) => r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ work_id: 'ui-1' }], total: 1, next_cursor: null } })),
    'capabilities': (_q, r) => r.end(JSON.stringify({ identity: { actor_id: 'member' } })),
  });
  const bridge = await startLiveBridge(upstream.base);
  try {
    const overview = await req(bridge.base, 'GET', '/api/team/overview?project=demo');
    assert.equal(overview.json.ok, true, JSON.stringify(overview.json));
    const backend = overview.json.coverage.streams.find((s) => s.workstream_id === 'backend');
    assert.equal(backend.status, 'failed');
    assert.equal(backend.works_enumerated, 2);
    assert.equal(backend.as_of, null);
    assert.equal(backend.next_cursor, 'c2');
    assert.deepEqual(overview.json.works.map((w) => w.key), ['api-1', 'api-2', 'ui-1']);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

// --- Per-cookie-session bounded composition cache ---

function overviewCachePages(calls, state = {}) {
  return {
    'workstreams.list': (_q, r) => {
      calls.push('workstreams.list');
      if (state.failWorkstreams) {
        state.failWorkstreams = false;
        r.writeHead(503);
        r.end(JSON.stringify({ code: 'Unavailable', message: 'synthetic workstream failure' }));
        return;
      }
      r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ id: 'backend' }], next_cursor: null } }));
    },
    'work.list:backend': (_q, r) => {
      if (state.stallWork) return;
      calls.push('work.list');
      r.end(JSON.stringify({ ...ENVELOPE, data: { items: [{ work_id: 'api-1' }], total: 1, next_cursor: null } }));
    },
    'capabilities': (_q, r) => {
      calls.push('capabilities');
      if (state.failCapabilities) {
        state.failCapabilities = false;
        r.writeHead(503);
        r.end(JSON.stringify({ code: 'Unavailable', message: 'synthetic refresh failure' }));
        return;
      }
      r.end(JSON.stringify({ identity: { actor_id: 'member' } }));
    },
  };
}

test('a failed workstream list is not cached after the upstream recovers', async () => {
  const calls = [];
  const state = { calls, failWorkstreams: true };
  const upstream = await overviewUpstream(overviewCachePages(calls, state), 'ws_obs2', state);
  const bridge = await startLiveBridge(upstream.base);
  const cookie = 'awr_web_session=ws_obs2';
  try {
    const failed = await req(bridge.base, 'GET', '/api/team/overview?project=demo', { cookie });
    assert.equal(failed.json.ok, false);
    assert.equal(failed.json.error.code, 'Unavailable');
    assert.equal(bridge.cacheSize(), 0);

    const recovered = await req(bridge.base, 'GET', '/api/team/overview?project=demo', { cookie });
    assert.equal(recovered.json.ok, true, JSON.stringify(recovered.json));
    assert.equal(recovered.json.works.length, 1);
    assert.equal(calls.filter((key) => key === 'workstreams.list').length, 2);

    const cached = await req(bridge.base, 'GET', '/api/team/overview?project=demo', { cookie });
    assert.equal(cached.json.ok, true);
    assert.equal(calls.filter((key) => key === 'workstreams.list').length, 2);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('cached overview parts are re-read at the upstream session expiry', async () => {
  const calls = [];
  let fakeNow = 1_000_000;
  const state = { calls, expires_at_ms: 1_030_000 };
  const upstream = await overviewUpstream(overviewCachePages(calls, state), 'ws_obs2', state);
  const bridge = await startLiveBridge(upstream.base, { now: () => fakeNow });
  const cookie = 'awr_web_session=ws_obs2';
  try {
    const first = await req(bridge.base, 'GET', '/api/team/overview?project=demo', { cookie });
    assert.equal(first.json.ok, true);
    assert.equal(bridge.cacheSize(), 2);
    const firstScopeReadAt = first.json.coverage.scope.read_at_unix_ms;

    fakeNow = 1_030_000;
    const refreshed = await req(bridge.base, 'GET', '/api/team/overview?project=demo', { cookie });
    assert.equal(refreshed.json.ok, true, JSON.stringify(refreshed.json));
    assert.ok(refreshed.json.coverage.scope.read_at_unix_ms > firstScopeReadAt);
    // The upstream still authorizes the session, but its declared expiry means
    // neither the scope nor identity reply from before that instant is reusable.
    assert.deepEqual(calls, [
      'session', 'workstreams.list', 'work.list', 'capabilities',
      'session', 'workstreams.list', 'work.list', 'capabilities',
    ]);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('overview cache is invisible to another cookie session', async () => {
  const calls = [];
  const state = { calls };
  const upstream = await overviewUpstream(overviewCachePages(calls, state), 'ws_obs2', state);
  const bridge = await startLiveBridge(upstream.base);
  const first = 'awr_web_session=ws_obs2';
  try {
    for (let index = 0; index < 2; index += 1) {
      const overview = await req(bridge.base, 'GET', '/api/team/overview?project=demo', { cookie: first });
      assert.equal(overview.json.ok, true, JSON.stringify(overview.json));
    }
    assert.deepEqual(calls, ['session', 'workstreams.list', 'work.list', 'capabilities', 'session', 'work.list']);
    calls.length = 0;
    const other = await req(bridge.base, 'GET', '/api/team/overview?project=demo', { cookie: 'awr_web_session=ws_other' });
    assert.equal(other.json.ok, true);
    assert.deepEqual(calls, ['session', 'workstreams.list', 'work.list', 'capabilities']);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('overview cache expires at the TTL and keeps original read times', async () => {
  const calls = [];
  let fakeNow = 1_000_000;
  const upstream = await overviewUpstream(overviewCachePages(calls));
  const bridge = await startLiveBridge(upstream.base, { now: () => fakeNow });
  const cookie = 'awr_web_session=ws_obs2';
  try {
    const first = await req(bridge.base, 'GET', '/api/team/overview?project=demo', { cookie });
    assert.equal(first.json.ok, true);
    const firstReadAt = first.json.freshness.page_read.at_unix_ms;
    const scopeReadAt = first.json.coverage.scope.read_at_unix_ms;
    fakeNow += 30000;
    const cached = await req(bridge.base, 'GET', '/api/team/overview?project=demo', { cookie });
    assert.equal(cached.json.ok, true);
    assert.equal(cached.json.freshness.page_read.at_unix_ms, firstReadAt);
    assert.equal(cached.json.coverage.scope.read_at_unix_ms, scopeReadAt);
    assert.deepEqual(calls, ['workstreams.list', 'work.list', 'capabilities', 'work.list']);
    fakeNow += 30000;
    const refreshed = await req(bridge.base, 'GET', '/api/team/overview?project=demo', { cookie });
    assert.equal(refreshed.json.ok, true);
    assert.ok(refreshed.json.freshness.page_read.at_unix_ms > firstReadAt);
    assert.deepEqual(calls, ['workstreams.list', 'work.list', 'capabilities', 'work.list', 'workstreams.list', 'work.list', 'capabilities']);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('a failed refresh cannot extend an expired cached composition', async () => {
  const calls = [];
  const state = {};
  let fakeNow = 1_000_000;
  const upstream = await overviewUpstream(overviewCachePages(calls, state));
  const bridge = await startLiveBridge(upstream.base, { now: () => fakeNow });
  const cookie = 'awr_web_session=ws_obs2';
  try {
    const first = await req(bridge.base, 'GET', '/api/team/overview?project=demo', { cookie });
    assert.equal(first.json.ok, true);
    fakeNow += 60000;
    state.failCapabilities = true;
    const failed = await req(bridge.base, 'GET', '/api/team/overview?project=demo', { cookie });
    assert.equal(failed.json.ok, false, JSON.stringify(failed.json));
    assert.equal(failed.json.works, undefined);
    const recovered = await req(bridge.base, 'GET', '/api/team/overview?project=demo', { cookie });
    assert.equal(recovered.json.ok, true);
    assert.equal(calls.filter((key) => key === 'capabilities').length, 3);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('revoke and logout drop the cookie session cache before the next read', async () => {
  const calls = [];
  const state = { calls };
  const upstream = await overviewUpstream(overviewCachePages(calls, state), 'ws_obs2', state);
  const bridge = await startLiveBridge(upstream.base);
  const cookie = 'awr_web_session=ws_obs2';
  try {
    const first = await req(bridge.base, 'GET', '/api/team/overview?project=demo', { cookie });
    assert.equal(first.json.ok, true);
    await req(bridge.base, 'POST', '/api/team/session/revoke', { body: {}, cookie });
    const revoked = await req(bridge.base, 'GET', '/api/team/overview?project=demo', { cookie });
    assert.equal(revoked.json.ok, false);
    assert.equal(revoked.json.error.code, 'Unauthenticated');
    state.revoked = false;
    const resumed = await req(bridge.base, 'GET', '/api/team/overview?project=demo', { cookie });
    assert.equal(resumed.json.ok, true);
    await req(bridge.base, 'POST', '/api/team/logout', { body: {}, cookie });
    const loggedOut = await req(bridge.base, 'GET', '/api/team/overview?project=demo', { cookie });
    assert.equal(loggedOut.json.ok, false);
    assert.equal(loggedOut.json.error.code, 'Unauthenticated');
    assert.equal(calls.filter((key) => key === 'session').length, 4);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('cached list and identity reads cannot bypass the composition deadline', async () => {
  const calls = [];
  const state = {};
  const upstream = await overviewUpstream(overviewCachePages(calls, state));
  const bridge = await startLiveBridge(upstream.base, { readTimeoutMs: 100, overviewDeadlineMs: 200 });
  const cookie = 'awr_web_session=ws_obs2';
  try {
    const first = await req(bridge.base, 'GET', '/api/team/overview?project=demo', { cookie });
    assert.equal(first.json.ok, true);
    state.stallWork = true;
    const timedOut = await req(bridge.base, 'GET', '/api/team/overview?project=demo', { cookie, timeoutMs: 3000 });
    assert.equal(timedOut.json.ok, false);
    assert.equal(timedOut.json.error.code, 'ReadTimeout');
    assert.equal(timedOut.json.works, undefined);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('storing a session sweeps expired entries from other sessions', async () => {
  const calls = [];
  let fakeNow = 1_000_000;
  const upstream = await overviewUpstream(overviewCachePages(calls));
  const bridge = await startLiveBridge(upstream.base, { now: () => fakeNow });
  try {
    const first = await req(bridge.base, 'GET', '/api/team/overview?project=demo', { cookie: 'awr_web_session=ws_obs2' });
    assert.equal(first.json.ok, true);
    assert.equal(bridge.cacheSize(), 2);
    fakeNow += 60001;
    const second = await req(bridge.base, 'GET', '/api/team/overview?project=demo', { cookie: 'awr_web_session=ws_other' });
    assert.equal(second.json.ok, true);
    // Only the new session's workstreams and capabilities remain live.
    assert.equal(bridge.cacheSize(), 2);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

async function seedOverviewCache(state = {}, now) {
  const calls = [];
  state.calls = calls;
  const upstream = await overviewUpstream(overviewCachePages(calls, state), 'ws_obs2', state);
  const bridge = await startLiveBridge(upstream.base, now ? { now } : {});
  const cookie = 'awr_web_session=ws_obs2';
  try {
    const first = await req(bridge.base, 'GET', '/api/team/overview?project=demo', { cookie });
    assert.equal(first.json.ok, true, JSON.stringify(first.json));
    assert.equal(bridge.cacheSize(), 2);
    return { calls, state, upstream, bridge, cookie };
  } catch (error) {
    // A failed seed must not leak both servers before the caller's finally.
    await Promise.all([bridge.close(), upstream.close()]);
    throw error;
  }
}

for (const action of ['revoke', 'logout']) {
  test(`${action} empties the cookie session cache immediately`, { timeout: 10000 }, async () => {
    const { upstream, bridge, cookie } = await seedOverviewCache();
    try {
      const path = action === 'revoke' ? '/api/team/session/revoke' : '/api/team/logout';
      const response = await req(bridge.base, 'POST', path, { body: {}, cookie });
      assert.equal(response.json.ok, true, JSON.stringify(response.json));
      assert.equal(bridge.cacheSize(), 0);
    } finally {
      await bridge.close();
      await upstream.close();
    }
  });
}

test('a failed session refresh empties the cookie session cache', { timeout: 10000 }, async () => {
  const { state, upstream, bridge, cookie } = await seedOverviewCache();
  try {
    state.failSession = true;
    const failed = await req(bridge.base, 'GET', '/api/team/overview?project=demo', { cookie });
    assert.equal(failed.json.ok, false);
    assert.equal(failed.json.error.code, 'Unavailable');
    assert.equal(bridge.cacheSize(), 0);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('a failed capabilities refresh empties the cookie session cache', { timeout: 10000 }, async () => {
  let fakeNow = 1_000_000;
  const { state, upstream, bridge, cookie } = await seedOverviewCache({}, () => fakeNow);
  try {
    fakeNow += 60000;
    state.failCapabilities = true;
    const failed = await req(bridge.base, 'GET', '/api/team/overview?project=demo', { cookie });
    assert.equal(failed.json.ok, false);
    assert.equal(failed.json.error.code, 'Unavailable');
    assert.equal(bridge.cacheSize(), 0);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('mutating the original composition cannot change a stored cache value', async () => {
  const calls = [];
  const upstream = await overviewUpstream(overviewCachePages(calls));
  const bridge = await startLiveBridge(upstream.base);
  const cookie = 'awr_web_session=ws_obs2';
  const readDirect = () => bridge.routes['GET /api/team/overview'](
    new URL('http://127.0.0.1/api/team/overview?project=demo'),
    null,
    { method: 'GET', headers: { cookie } },
    { setHeader() {} },
  );
  try {
    const first = await readDirect();
    assert.equal(first.ok, true);
    assert.equal(first.identity.actor_id, 'member');
    // Direct route results retain object identity, unlike an HTTP round trip.
    // This is the original object that was just passed to the cache store.
    first.identity.actor_id = 'edited-after-store';

    const cached = await readDirect();
    assert.equal(cached.ok, true);
    assert.equal(cached.identity.actor_id, 'member');
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

// --- Echo registry: session-selected reads and strict comparison ---

test('a session-selected read has no work identity to echo and accepts the resolved one', () => {
  const query = { protocol_version: 1, op: 'work.snapshot', session_id: 'session-1' };
  assert.equal(readAttributionError(query, { ...ENVELOPE, data: { work_id: 'RESOLVED' } }), null);
  assert.equal(readAttributionError(query, { ...ENVELOPE, data: {} }), null);
});

test('the identity echo compares strictly: a number is not the string', () => {
  // delivery.integration.inspect echoes request_id as integration_id, an
  // identity the generic work_id fallback below the echo loop never sees —
  // only the echo comparison itself can refuse a loose match here.
  const query = { protocol_version: 1, op: 'delivery.integration.inspect', request_id: '123' };
  assert.equal(readAttributionError(query, { ...ENVELOPE, data: { integration_id: 123 } }).code, 'BadGateway');
  assert.equal(readAttributionError(query, { ...ENVELOPE, data: { integration_id: '123' } }), null);
});

test('?fresh=1 and X-AWR-Min-Revision bypass stale overview cache and expose last_trusted_at_unix_ms on degraded failures', async () => {
  const calls = [];
  let fakeNow = 2_000_000;
  let currentRevision = '20';
  const state = { calls };
  const pages = overviewCachePages(calls, state);
  pages['workstreams.list'] = (_q, r) => {
    calls.push('workstreams.list');
    r.end(JSON.stringify({
      ...ENVELOPE,
      project_revision: currentRevision,
      data: { items: [{ id: 'backend' }], next_cursor: null },
    }));
  };
  pages['work.list:backend'] = (_q, r) => {
    calls.push('work.list');
    r.end(JSON.stringify({
      ...ENVELOPE,
      project_revision: currentRevision,
      data: { items: [{ work_id: 'api-1' }], total: 1, next_cursor: null },
    }));
  };
  const upstream = await overviewUpstream(pages, 'ws_fresh', state);
  const bridge = await startLiveBridge(upstream.base, { now: () => fakeNow });
  const cookie = 'awr_web_session=ws_fresh';
  try {
    const first = await req(bridge.base, 'GET', '/api/team/overview?project=demo', { cookie });
    assert.equal(first.json.ok, true);
    assert.equal(first.json.server_revision, '20');
    assert.equal(first.json.last_trusted_at_unix_ms, 2_000_000);
    assert.equal(calls.filter((c) => c === 'workstreams.list').length, 1);

    // ?fresh=1 forces re-reading cached metadata immediately.
    fakeNow += 1000;
    currentRevision = '21';
    const fresh = await req(bridge.base, 'GET', '/api/team/overview?project=demo&fresh=1', { cookie });
    assert.equal(fresh.json.ok, true);
    assert.equal(fresh.json.server_revision, '21');
    assert.equal(fresh.json.last_trusted_at_unix_ms, 2_001_000);
    assert.equal(calls.filter((c) => c === 'workstreams.list').length, 2);

    // X-AWR-Min-Revision header also bypasses cached metadata.
    fakeNow += 1000;
    currentRevision = '22';
    const minRevRes = await fetch(`${bridge.base}/api/team/overview?project=demo`, {
      headers: { cookie, 'x-awr-min-revision': '22' },
    });
    const minRevJson = await minRevRes.json();
    assert.equal(minRevJson.ok, true);
    assert.equal(minRevJson.server_revision, '22');
    assert.equal(minRevJson.last_trusted_at_unix_ms, 2_002_000);
    assert.equal(calls.filter((c) => c === 'workstreams.list').length, 3);

    // On a non-auth degraded failure, last_trusted_at_unix_ms and server_revision stay visible for UI cutoff display.
    fakeNow += 1000;
    state.failCapabilities = true;
    const degraded = await req(bridge.base, 'GET', '/api/team/overview?project=demo&fresh=1', { cookie });
    assert.equal(degraded.json.ok, false);
    assert.equal(degraded.json.error.code, 'Unavailable');
    assert.equal(degraded.json.last_trusted_at_unix_ms, 2_002_000);
    assert.equal(degraded.json.server_revision, '22');

    // On auth revocation, trust metadata is cleared immediately (no prior timestamps leaked).
    state.revoked = true;
    const revoked = await req(bridge.base, 'GET', '/api/team/overview?project=demo', { cookie });
    assert.equal(revoked.json.ok, false);
    assert.equal(revoked.json.error.code, 'Unauthenticated');
    assert.equal(revoked.json.last_trusted_at_unix_ms, null);
    assert.equal(revoked.json.server_revision, null);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('a new claim does not inherit the previous report or its timestamp', async () => {
  const previous = { summary: 'Review pending', reported_at_unix_ms: 500, origin: { session_id: 'previous' } };
  const observation = {
    session: { id: 'current', state: 'active' }, claim: { state: 'active', lease_live: true },
    client: { capabilities: { progress: 'supported' } },
    progress: previous, current_progress: null,
  };
  const upstream = await startMockUpstream((_request, response) => {
    response.end(JSON.stringify({ ...ENVELOPE, workstream_id: 'stream', data: { work_id: 'WORK', observation } }));
  });
  const bridge = await startLiveBridge(upstream.base);
  const query = { protocol_version: 1, op: 'work.snapshot', work_id: 'WORK', workstream_id: 'stream' };
  const read = async () => (await req(bridge.base, 'POST', '/api/team/read', { body: { project: 'demo', query } })).json;
  try {
    const waiting = await read();
    assert.equal(waiting.ok, true);
    assert.strictEqual(waiting.result.data.observation.progress, null);
    assert.equal(waiting.result.data.observation.missing.progress, 'not_reported_by_client');
    assert.equal(waiting.result.data.observation.session.id, 'current');
    assert.deepEqual(waiting.freshness.report_received, { status: 'not_measured' });
    observation.current_progress = { summary: 'Testing', reported_at_unix_ms: 900, origin: { session_id: 'current' }, contract_matches_current: true };
    const active = await read();
    assert.deepEqual(active.result.data.observation.progress, observation.current_progress);
    assert.equal(active.freshness.report_received.at_unix_ms, 900);
    delete observation.current_progress;
    assert.deepEqual((await read()).result.data.observation.progress, previous);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('the report clock stays private even without a claim-specific report field', () => {
  const progress = { reported_at_unix_ms: 400, recorded_project_revision: '12' };
  const observation = { progress, missing: { progress: 'permission_restricted' } };
  for (const data of [observation, { observation, progress }]) {
    assert.deepEqual(readFreshness({ ...ENVELOPE, data }, 5000).report_received, { status: 'not_measured' });
  }
});

test('the last report on completed work is independent of the remaining claim time', async () => {
  const runtime = { state: 'completed', selected_completion_id: 'accepted' };
  const submitted = {
    phase: 'ready_for_review', summary: 'Ready to check', stale: true, reported_at_unix_ms: 600,
    recorded_project_revision: '12', contract_matches_current: true, reported_contract_hash: 'same',
    origin: { actor_name: 'Author', session_id: 'author-session' },
  };
  const delivered = {
    ...submitted, phase: 'delivered', summary: 'Delivery confirmed', stale: false, reported_at_unix_ms: 850,
    recorded_project_revision: '19', origin: { actor_name: 'Coordinator', session_id: 'delivery-session' },
  };
  const observation = {
    work_id: 'WORK', contract_hash: 'same', runtime,
    session: { id: 'author-session', state: 'active' }, claim: { state: 'active', lease_live: true },
    progress: delivered, current_progress: submitted,
  };
  let outer = runtime;
  const upstream = await startMockUpstream(async (request, response) => {
    let body = '';
    for await (const chunk of request) body += chunk;
    const data = JSON.parse(body).op === 'work.observe' ? observation
      : { work_id: 'WORK', contract_hash: 'same', runtime: outer, observation };
    response.end(JSON.stringify({ ...ENVELOPE, workstream_id: 'stream', data }));
  });
  const bridge = await startLiveBridge(upstream.base);
  const read = async (op) => {
    const query = { protocol_version: 1, op, work_id: 'WORK', workstream_id: 'stream' };
    const { json } = await req(bridge.base, 'POST', '/api/team/read', { body: { project: 'demo', query } });
    assert.equal(json.ok, true);
    return { data: json.result.data.observation ?? json.result.data, time: json.freshness.report_received };
  };
  try {
    for (const op of ['work.snapshot', 'work.observe']) {
      const { data, time } = await read(op);
      assert.deepEqual(data.progress, delivered);
      assert.deepEqual(data.current_progress, submitted);
      assert.deepEqual(data.claim, observation.claim);
      assert.equal(time.at_unix_ms, delivered.reported_at_unix_ms);
      assert.equal(time.project_revision, delivered.recorded_project_revision);
    }
    for (outer of [null, { state: 'claimed' }, { state: 'completed', selected_completion_id: 'other' }]) {
      const conflict = await read('work.snapshot');
      assert.deepEqual(conflict.data.progress, submitted);
      assert.equal(conflict.time.at_unix_ms, submitted.reported_at_unix_ms);
    }
    outer = runtime;
    observation.claim.lease_live = false;
    delete observation.current_progress;
    assert.deepEqual((await read('work.snapshot')).data.progress, delivered);
    observation.claim.lease_live = true;
    observation.current_progress = submitted;
    runtime.state = 'claimed';
    const reopened = await read('work.snapshot');
    assert.deepEqual(reopened.data.progress, submitted);
    assert.equal(reopened.time.at_unix_ms, submitted.reported_at_unix_ms);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});
