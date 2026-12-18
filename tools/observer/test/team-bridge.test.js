'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const http = require('http');
const fs = require('fs');
const path = require('path');
const { createTeamBridge, createSseFrameParser, parseSseFrame } = require('../server/team-bridge');

const FIXTURE_DIR = path.resolve(__dirname, '../../../tests/fixtures/workstreams/team-web-loop');
const GUARD = { 'x-awr-observer': '1', origin: 'http://127.0.0.1' };

function coordinationPage(items = [], next = null) {
  return { protocol_version: 1, scope_id: 'main', project_revision: '20', source_snapshot_id: 'source', coordinator_epoch: 'epoch',
    data: { identity: { actor_id: 'member', client_id: 'member-agent', role: 'reviewer' }, items, next_cursor: next,
      state_basis: 'current_persistent_facts', deduplicate_by: 'item_key', refresh_from_first_page_on_change: true, execution_authorized: false } };
}
function coordinationItem(op = 'review.inspect') {
  const query = { protocol_version: 1, op, work_id: 'WORK', workstream_id: 'stream',
    ...(op === 'review.inspect' ? { review_round_id: 'round' } : op === 'delivery.integration.inspect' ? { request_id: 'integration' } : {}) };
  return { item_key: 'semantic-key', work_id: 'WORK', workstream_id: 'stream', contract_hash: 'requirements',
    title: 'Review the integration', title_truncated: false, next_query: query,
    guidance: { code: 'review', when: 'Review is open', because: ['The current round needs a decision'],
      action: { op, query }, recheck_on: 'Requirements, review or permissions change' } };
}

function startBridge(options = {}) {
  const bridge = createTeamBridge({ teamFixtureDir: FIXTURE_DIR, port: 0, ...options });
  const server = http.createServer(async (req, res) => {
    const url = new URL(req.url, 'http://127.0.0.1');
    const key = `${req.method} ${url.pathname}`;
    const handler = bridge.routes[key] || (
      req.method === 'GET' && /^\/api\/team\/auth\/sso\/callback\/[a-z0-9][a-z0-9_-]{0,31}$/.test(url.pathname)
        ? bridge.routes['GET /api/team/auth/sso/callback']
        : null
    );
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
    try {
      const json = await handler(url, body, req, res);
      if (res.writableEnded || res.headersSent) return;
      const cookie = res.getHeader('set-cookie');
      const headers = { 'content-type': 'application/json' };
      if (cookie) headers['set-cookie'] = cookie;
      res.writeHead(200, headers);
      res.end(JSON.stringify(json));
    } catch (err) {
      res.writeHead(500, { 'content-type': 'application/json' });
      res.end(JSON.stringify({ ok: false, error: { message: String(err.message || err) } }));
    }
  });
  return new Promise((resolve) => {
    server.listen(0, '127.0.0.1', () => {
      const { port } = server.address();
      resolve({
        base: `http://127.0.0.1:${port}`,
        close: () => new Promise((resolve) => {
          server.close(resolve);
          server.closeAllConnections();
        }),
        bridge,
      });
    });
  });
}

async function req(base, method, urlPath, { body, headers, cookie } = {}) {
  const res = await fetch(base + urlPath, {
    method,
    headers: {
      ...GUARD,
      ...(headers || {}),
      ...(cookie ? { cookie } : {}),
      ...(body ? { 'content-type': 'application/json' } : {}),
    },
    body: body ? JSON.stringify(body) : undefined,
  });
  const setCookie = typeof res.headers.getSetCookie === 'function' ? res.headers.getSetCookie() : [];
  const json = await res.json();
  return { status: res.status, json, setCookie };
}

test('fixtures exist for personal and team views', () => {
  for (const name of ['personal-view.json', 'team-view.json', 'acceptance-cases.json']) {
    assert.ok(fs.existsSync(path.join(FIXTURE_DIR, name)));
  }
});

test('team overview covers owner agent outcome blocker next and card fields', async () => {
  const b = await startBridge();
  try {
    const { json } = await req(b.base, 'GET', '/api/team/overview?view=team&project=demo');
    assert.equal(json.ok, true);
    assert.ok(json.works.length >= 2);
    const blocked = json.works.find((w) => w.key === 'TW-202');
    assert.ok(blocked.blocker.prerequisite_outcome);
    assert.ok(blocked.blocker.release_condition);
    assert.ok(blocked.blocker.check_basis);
    assert.ok(blocked.depends_on.some((d) => d.visible));
    assert.equal(typeof blocked.blocker.backend_code, 'string');
    const hidden = json.works.find((w) => (w.hidden_deps || []).length);
    assert.ok(hidden.hidden_deps[0].hint);
    assert.equal(hidden.hidden_deps[0].leaks, false);
  } finally {
    await b.close();
  }
});

test('login sets cookie, logout and revoke clear it; bearer not echoed', async () => {
  const b = await startBridge();
  try {
    const login = await req(b.base, 'POST', '/api/team/login', {
      body: { bearer: 'awr1.test.0123456789abcdef' },
    });
    assert.equal(login.json.ok, true);
    assert.equal(login.json.auth.bearer_in_page, false);
    assert.ok(!JSON.stringify(login.json).includes('awr1.test.0123456789abcdef'));
    assert.ok(login.setCookie.some((c) => c.startsWith('awr_web_session=') && c.includes('HttpOnly')));
    const cookie = login.setCookie[0].split(';')[0];
    const logout = await req(b.base, 'POST', '/api/team/logout', { cookie, body: {} });
    assert.equal(logout.json.logged_out, true);
  } finally {
    await b.close();
  }
});

test('legacy demonstration actions cannot create or replay a success receipt', async () => {
  const b = await startBridge();
  try {
    for (const expired of [false, false, true]) {
      const { json } = await req(b.base, 'POST', '/api/team/action', {
        body: { project: 'demo', work_key: 'TW-201', action: 'submit_review', request_id: 'req-1', expired },
      });
      assert.equal(json.ok, false);
      assert.equal(json.error.code, 'Unsupported');
      assert.equal(json.receipt, undefined);
    }
  } finally {
    await b.close();
  }
});

test('rewriteOwnedCookiePath maps upstream Path=/v1/web to /api/team', () => {
  const { rewriteOwnedCookiePath } = require('../server/team-bridge');
  const set = rewriteOwnedCookiePath(
    'awr_web_session=ws_abc; HttpOnly; Path=/v1/web; SameSite=Strict; Max-Age=28800'
  );
  assert.ok(set.includes('Path=/api/team'));
  assert.ok(!set.includes('Path=/v1/web'));
  const clear = rewriteOwnedCookiePath(
    'awr_web_session=; HttpOnly; Path=/v1/web; SameSite=Strict; Max-Age=0'
  );
  assert.ok(clear.includes('Path=/api/team'));
  assert.ok(clear.includes('Max-Age=0'));
});

function startMockUpstream(handler) {
  const server = http.createServer((req, res) => handler(req, res));
  return new Promise((resolve) => {
    server.listen(0, '127.0.0.1', () => {
      const { port } = server.address();
      resolve({
        base: `http://127.0.0.1:${port}`,
        close: () => new Promise((resolve) => {
          server.close(resolve);
          server.closeAllConnections();
        }),
        port,
      });
    });
  });
}

function startLiveBridge(teamUrl, options = {}) {
  const bridge = createTeamBridge({ teamUrl, teamFixtureDir: FIXTURE_DIR, port: 0, ...options });
  const server = http.createServer(async (req, res) => {
    const url = new URL(req.url, 'http://127.0.0.1');
    const key = `${req.method} ${url.pathname}`;
    const handler = bridge.routes[key] || (
      req.method === 'GET' && /^\/api\/team\/auth\/sso\/callback\/[a-z0-9][a-z0-9_-]{0,31}$/.test(url.pathname)
        ? bridge.routes['GET /api/team/auth/sso/callback']
        : null
    );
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
    try {
      const json = await handler(url, body, req, res);
      if (res.writableEnded || res.headersSent) return;
      const cookie = res.getHeader('set-cookie');
      const headers = { 'content-type': 'application/json' };
      if (cookie) headers['set-cookie'] = cookie;
      res.writeHead(200, headers);
      res.end(JSON.stringify(json));
    } catch (err) {
      res.writeHead(500, { 'content-type': 'application/json' });
      res.end(JSON.stringify({ ok: false, error: { message: String(err.message || err) } }));
    }
  });
  return new Promise((resolve) => {
    server.listen(0, '127.0.0.1', () => {
      const { port } = server.address();
      resolve({
        base: `http://127.0.0.1:${port}`,
        close: () => new Promise((resolve) => {
          server.close(resolve);
          server.closeAllConnections();
        }),
        bridge,
      });
    });
  });
}

test('live mode keeps authenticated reads but never forwards browser commands', async () => {
  const calls = [];
  const upstream = await startMockUpstream((req, res) => {
    const chunks = [];
    req.on('data', (c) => chunks.push(c));
    req.on('end', () => {
      const raw = Buffer.concat(chunks).toString('utf8');
      calls.push({ method: req.method, url: req.url, cookie: req.headers.cookie || null, body: raw });
      if (req.url === '/v1/web/login' && req.method === 'POST') {
        res.writeHead(200, {
          'content-type': 'application/json',
          'set-cookie':
            'awr_web_session=ws_live1; HttpOnly; Path=/v1/web; SameSite=Strict; Max-Age=28800',
        });
        res.end(JSON.stringify({ ok: true, session_id: 'ws_live1', projects: ['demo'] }));
        return;
      }
      if (req.url === '/v1/web/session' && req.method === 'GET') {
        if (!req.headers.cookie || !req.headers.cookie.includes('awr_web_session=ws_live1')) {
          res.writeHead(401, { 'content-type': 'application/json' });
          res.end(JSON.stringify({ code: 'Unauthenticated', message: 'no web session' }));
          return;
        }
        res.writeHead(200, { 'content-type': 'application/json' });
        res.end(JSON.stringify({ ok: true, session_id: 'ws_live1', expires_at_ms: Date.now() + 60000 }));
        return;
      }
      if (req.url === '/v1/web/projects/demo/query' && req.method === 'POST') {
        res.writeHead(200, { 'content-type': 'application/json' });
        const query = JSON.parse(raw);
        res.end(JSON.stringify(query.op === 'workstreams.list'
          ? { items: [{ id: 'stream-live' }], next_cursor: null }
          : { data: { items: [{ external_key: 'TW-LIVE', status: 'open' }], next_cursor: null } }));
        return;
      }
      res.writeHead(404, { 'content-type': 'application/json' });
      res.end(JSON.stringify({ code: 'NotFound' }));
    });
  });

  const b = await startLiveBridge(upstream.base);
  try {
    const login = await req(b.base, 'POST', '/api/team/login', {
      body: { bearer: 'awr1.test.0123456789abcdef' },
    });
    assert.equal(login.json.ok, true);
    assert.ok(login.setCookie.some((c) => c.includes('Path=/api/team')));
    assert.ok(!login.setCookie.some((c) => c.includes('Path=/v1/web')));
    const cookie = login.setCookie[0].split(';')[0];

    const overviewNoCookie = await req(b.base, 'GET', '/api/team/overview?project=demo');
    assert.equal(overviewNoCookie.json.ok, false);
    assert.equal(overviewNoCookie.json.error.code, 'Unauthenticated');

    const overview = await req(b.base, 'GET', '/api/team/overview?project=demo', { cookie });
    assert.equal(overview.json.ok, true);
    assert.equal(overview.json.works[0].key, 'TW-LIVE');
    assert.equal(overview.json.schema, 'awr-team-web-loop-live/v1');

    const denyAction = await req(b.base, 'POST', '/api/team/action', {
      body: { project: 'demo', action: 'accept', request_id: 'x', work_key: 'TW-LIVE' },
    });
    assert.equal(denyAction.json.ok, false);
    assert.equal(denyAction.json.error.code, 'Unsupported');

    for (const op of ['review.accept', 'review.return', 'handoff.accept', 'handoff.reject', 'claim.acquire',
      'decision.respond', 'session.start', 'execution.reconcile', 'delivery.finalize']) {
      const command = {
        protocol_version: 1, request_id: 'req-replay', op, workstream_id: '1', work_id: 'TW-LIVE',
        coordinator_epoch: 'e', expected_project_revision: '1', expected_authority_version: '1',
        expected_ownership_version: '1', expected_contract_hash: 'a'.repeat(64), args: {},
      };
      for (const payload of [{ command }, command]) {
        const { json } = await req(b.base, 'POST', '/api/team/action', { cookie, body: { project: 'demo', ...payload } });
        assert.equal(json.ok, false, op);
        assert.equal(json.error.code, 'Unsupported', op);
        assert.equal(json.receipt, undefined, op);
      }
    }

    assert.ok(calls.some((c) => c.url === '/v1/web/login'));
    assert.ok(calls.some((c) => c.url === '/v1/web/projects/demo/query'));
    assert.equal(calls.some((c) => c.url.endsWith('/command')), false);
  } finally {
    await b.close();
    await upstream.close();
  }
});

test('live overview discovers authorized streams and follows scoped pagination', async () => {
  const queries = [];
  const upstream = await startMockUpstream((request, response) => {
    const chunks = [];
    request.on('data', (chunk) => chunks.push(chunk));
    request.on('end', () => {
      response.setHeader('content-type', 'application/json');
      if (request.url === '/v1/web/session') {
        response.end(JSON.stringify({ session_id: 'ws_multi' }));
        return;
      }
      const query = JSON.parse(Buffer.concat(chunks).toString());
      queries.push(query);
      assert.equal(request.headers.cookie, 'awr_web_session=ws_multi');
      if (query.op === 'capabilities') {
        response.end(JSON.stringify({ identity: { actor_id: 'member', can_manage_members: false } }));
      } else if (query.op === 'workstreams.list') {
        response.end(JSON.stringify(query.cursor
          ? { items: [{ id: 'frontend' }], next_cursor: null }
          : { items: [{ id: 'backend' }], next_cursor: 'streams-2' }));
      } else if (query.workstream_id === 'backend') {
        response.end(JSON.stringify({ data: query.cursor
          ? { items: [{ work_id: 'api-2' }], next_cursor: null }
          : { items: [{ work_id: 'api-1' }], next_cursor: 'backend-2' } }));
      } else if (query.workstream_id === 'frontend') {
        response.end(JSON.stringify({ data: { items: [{ work_id: 'ui-1' }], next_cursor: null } }));
      } else {
        response.writeHead(403);
        response.end(JSON.stringify({ code: 'Forbidden' }));
      }
    });
  });
  const bridge = await startLiveBridge(upstream.base);
  try {
    const overview = await req(bridge.base, 'GET', '/api/team/overview?project=demo', {
      cookie: 'awr_web_session=ws_multi',
    });
    assert.equal(overview.json.ok, true);
    assert.equal(overview.json.identity.actor_id, 'member');
    assert.deepEqual(overview.json.works.map((work) => [work.key, work.workstream_id]), [
      ['api-1', 'backend'], ['api-2', 'backend'], ['ui-1', 'frontend'],
    ]);
    assert.deepEqual(overview.json.workstreams, [{ id: 'backend' }, { id: 'frontend' }]);
    assert.deepEqual(queries.map(({ op, workstream_id, cursor }) => [op, workstream_id, cursor]), [
      ['workstreams.list', undefined, undefined],
      ['workstreams.list', undefined, 'streams-2'],
      ['work.list', 'backend', undefined],
      ['work.list', 'backend', 'backend-2'],
      ['work.list', 'frontend', undefined],
      ['capabilities', undefined, undefined],
    ]);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

for (const scenario of ['empty', 'revoked', 'invalid_page', 'repeated_cursor']) {
  test(`live overview handles ${scenario} without claiming a partial result`, async () => {
    const upstream = await startMockUpstream((request, response) => {
      const chunks = [];
      request.on('data', (chunk) => chunks.push(chunk));
      request.on('end', () => {
        response.setHeader('content-type', 'application/json');
        if (request.url === '/v1/web/session') {
          response.end(JSON.stringify({ session_id: 'ws_test' }));
          return;
        }
        const query = JSON.parse(Buffer.concat(chunks).toString());
        if (query.op === 'workstreams.list') {
          response.end(JSON.stringify({ items: scenario === 'empty' ? [] : [{ id: 'backend' }], next_cursor: null }));
        } else if (scenario === 'revoked') {
          response.writeHead(403);
          response.end(JSON.stringify({ code: 'Forbidden', message: 'grant revoked' }));
        } else if (scenario === 'invalid_page') {
          response.end(JSON.stringify({ data: { items: null } }));
        } else {
          response.end(JSON.stringify({ data: { items: [{ work_id: 'api' }], next_cursor: 'same' } }));
        }
      });
    });
    const bridge = await startLiveBridge(upstream.base);
    try {
      const overview = await req(bridge.base, 'GET', '/api/team/overview?project=demo');
      if (scenario === 'empty') {
        assert.equal(overview.json.ok, true);
        assert.deepEqual(overview.json.works, []);
      } else {
        assert.equal(overview.json.ok, false);
        assert.equal(overview.json.error.code, scenario === 'revoked' ? 'Forbidden' : 'BadGateway');
        assert.equal(overview.json.works, undefined);
      }
    } finally {
      await bridge.close();
      await upstream.close();
    }
  });
}

test('live mode expired session denies overview and action', async () => {
  const upstream = await startMockUpstream((req, res) => {
    if (req.url === '/v1/web/session') {
      res.writeHead(401, { 'content-type': 'application/json' });
      res.end(JSON.stringify({ code: 'SessionExpired', message: 'web session expired or revoked' }));
      return;
    }
    res.writeHead(500, { 'content-type': 'application/json' });
    res.end(JSON.stringify({ code: 'Unexpected' }));
  });
  const b = await startLiveBridge(upstream.base);
  try {
    const overview = await req(b.base, 'GET', '/api/team/overview?project=demo', {
      cookie: 'awr_web_session=ws_expired',
    });
    assert.equal(overview.json.ok, false);
    assert.equal(overview.json.error.code, 'SessionExpired');
    const action = await req(b.base, 'POST', '/api/team/action', {
      cookie: 'awr_web_session=ws_expired',
      body: {
        project: 'demo',
        command: { protocol_version: 1, request_id: 'r', op: 'review.accept' },
      },
    });
    assert.equal(action.json.ok, false);
    assert.equal(action.json.error.code, 'Unsupported');
  } finally {
    await b.close();
    await upstream.close();
  }
});

test('live project discovery restores the existing cookie session even with no projects', async () => {
  const upstream = await startMockUpstream((request, response) => {
    response.setHeader('content-type', 'application/json');
    response.end(JSON.stringify(request.url === '/v1/web/session'
      ? { ok: true, session_id: 'ws_existing', expires_at_ms: 1000 }
      : { ok: true, projects: [] }));
  });
  const bridge = await startLiveBridge(upstream.base);
  try {
    const result = await req(bridge.base, 'GET', '/api/team/projects');
    assert.equal(result.json.session.session_id, 'ws_existing');
    assert.deepEqual(result.json.projects, []);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

for (const scenario of ['detail', 'detail-no-guidance', 'changed', 'denied', 'observe-denied', 'observe-changed']) {
  test(`live work detail preserves scope and handles ${scenario}`, async () => {
    const queries = [];
    const upstream = await startMockUpstream((request, response) => {
      const chunks = [];
      request.on('data', (chunk) => chunks.push(chunk));
      request.on('end', () => {
        const query = JSON.parse(Buffer.concat(chunks).toString());
        queries.push(query);
        response.setHeader('content-type', 'application/json');
        if (scenario === 'denied' || (scenario === 'observe-denied' && query.op === 'work.observe')) {
          response.writeHead(403);
          response.end(JSON.stringify({ code: 'Forbidden', message: 'not authorized' }));
          return;
        }
        if (query.op === 'work.snapshot') {
          response.writeHead(400);
          response.end(JSON.stringify({ code: 'Unsupported', message: 'Legacy query catalog' }));
          return;
        }
        if (query.op === 'work.observe') {
          response.end(JSON.stringify({ workstream_id: 'stream', data: {
            work_id: 'WORK', contract_hash: scenario === 'observe-changed' ? 'new' : 'current', observed_at_unix_ms: 1234,
            session: { id: 'session', actor_name: 'Developer', client_id: 'agent-client' },
            checkpoint: { id: 'checkpoint', contract_matches_current: true, next_action: 'Review the change', open_loops: [] },
            guidance: { code: 'inspect_delivery', action: { note: 'Inspect delivery' } },
            runtime: null, pr_deliveries: [],
          } }));
          return;
        }
        response.end(JSON.stringify({ workstream_id: 'stream', data: {
          work_id: 'WORK', contract_hash: 'current', runtime: null,
          visible_contract: { acceptance: ['Contract criterion'], required_dependencies: ['VISIBLE'] },
          dependency_export_unavailable: true, context_complete: false,
          guidance: scenario === 'detail-no-guidance' ? undefined : { code: 'restore_context', action: { note: 'Restore missing context' } },
          next_step: 'Restore missing context',
          completeness_reasons: ['dependency_export_unavailable'], execution_admission: 'not_evaluated',
        } }));
      });
    });
    const bridge = await startLiveBridge(upstream.base);
    try {
      const result = await req(bridge.base, 'GET', '/api/team/work?project=demo&work=WORK&workstream=stream&contract=' + (scenario === 'changed' ? 'old' : 'current'));
      const expectedOps = scenario === 'denied' ? ['work.snapshot'] : ['work.snapshot', 'work.prepare',
        ...(['detail', 'detail-no-guidance', 'observe-denied', 'observe-changed'].includes(scenario) ? ['work.observe'] : [])];
      assert.deepEqual(queries, expectedOps.map(op => ({ protocol_version: 1, op, work_id: 'WORK', workstream_id: 'stream',
        ...(op === 'work.snapshot' ? { max_context_bytes: 262144 } : {}) })));
      if (!scenario.startsWith('detail')) {
        assert.equal(result.json.ok, false);
        assert.equal(result.json.error.code, scenario.endsWith('changed') ? 'SourceChanged' : 'Forbidden');
        assert.equal(result.json.work, undefined);
      } else {
        assert.equal(result.json.work.status, null);
        assert.equal(result.json.work.session_id, 'session');
        assert.equal(result.json.work.next_step, 'Restore missing context');
        assert.equal(result.json.work.guidance.code, 'restore_context');
        assert.equal(result.json.work.claimant, null);
        assert.equal(result.json.work.last_participant, 'Developer');
        assert.equal(result.json.work.dependency_export_unavailable, true);
        assert.equal(result.json.work.snapshot.consistency, 'unconfirmed_legacy');
        assert.deepEqual(result.json.work.acceptance, ['Contract criterion']);
        assert.deepEqual(result.json.work.depends_on, [{ key: 'VISIBLE', visible: true }]);
      }
    } finally {
      await bridge.close();
      await upstream.close();
    }
  });
}


function atomicWorkFixture() {
  const runtime = { state: 'in_progress', work_version: '7', last_fence: '3', recovery_blocked: false, selected_completion_id: null };
  return { project_revision: '20', source_snapshot_id: 'source-snapshot', coordinator_epoch: 'epoch', workstream_id: 'stream', data: {
    work_id: 'WORK', contract_hash: 'current', runtime: { ...runtime }, context_complete: true,
    visible_contract: { acceptance: ['Check the result'], required_dependencies: [] },
    snapshot: { version: 1, consistency: 'repeatable_read', project_revision: '20', source_snapshot_id: 'source-snapshot',
      coordinator_epoch: 'epoch', queried_at_unix_ms: 1234 },
    observation: { work_id: 'WORK', contract_hash: 'current', observed_at_unix_ms: 1234, runtime: { ...runtime },
      session: { id: 'session', actor_name: 'Member', client_id: 'client' },
      progress: { phase: 'delivered', summary: 'Implementation submitted', reported_at_unix_ms: 1000,
        reported_contract_hash: 'current', recorded_project_revision: '19', client_observed_at_unix_ms: null, provenance: 'caller_declared' },
      execution: { state: 'succeeded', terminal_reported: true, artifact_verified: false, effects_settled: true,
        settlement_basis: 'caller_asserted', settlement_scope: 'admitted_workspace_paths' },
      guidance: { code: 'inspect_delivery', action: { note: 'Inspect the current candidate' } }, pr_deliveries: [],
      collaboration: { candidate: { digest: 'neutral-binding', current: true, selection_version: '2', required_checks: ['search'] },
        verification: [{ check: 'search', run_id: 'check-run', outcome: 'passed' }], review: { id: 'round', state: 'open' },
        integration: { id: 'original-request', state: 'unknown' }, publication: { id: 'publication', phase: 'pending' },
        facts_truncated: false, acceptance_inferred: false, source_synchronized: false },
    },
  } };
}

for (const scenario of ['normal', 'incomplete', 'forbidden', 'context_error', 'budget_error', 'server_error',
  'revision', 'source', 'epoch', 'query_time', 'runtime', 'empty_runtime', 'work', 'stream', 'version',
  'missing_contract', 'unauthorized_effect']) {
  test(`atomic work detail handles ${scenario} without an implicit legacy fallback`, async () => {
    const queries = [], fixture = atomicWorkFixture();
    if (scenario === 'incomplete') { fixture.data.context_complete = false; fixture.data.next_step = 'Restore the source'; }
    if (scenario === 'revision') fixture.data.snapshot.project_revision = '19';
    if (scenario === 'source') fixture.data.snapshot.source_snapshot_id = 'other';
    if (scenario === 'epoch') fixture.data.snapshot.coordinator_epoch = 'other';
    if (scenario === 'query_time') fixture.data.snapshot.queried_at_unix_ms = 1233;
    if (scenario === 'runtime') fixture.data.observation.runtime.work_version = '6';
    if (scenario === 'empty_runtime') { fixture.data.runtime = {}; fixture.data.observation.runtime = {}; }
    if (scenario === 'work') fixture.data.observation.work_id = 'OTHER';
    if (scenario === 'stream') fixture.workstream_id = 'other';
    if (scenario === 'version') fixture.data.snapshot.version = 2;
    if (scenario === 'missing_contract') delete fixture.data.contract_hash;
    if (scenario === 'unauthorized_effect') fixture.data.observation.execution_authorized = true;
    const codes = { forbidden: [403, 'Forbidden'], context_error: [409, 'ContextChanged'],
      budget_error: [400, 'ContextIncomplete'], server_error: [500, 'DatabaseUnavailable'] };
    const upstream = await startMockUpstream((request, response) => {
      const chunks = []; request.on('data', chunk => chunks.push(chunk)); request.on('end', () => {
        queries.push(JSON.parse(Buffer.concat(chunks).toString())); response.setHeader('content-type', 'application/json');
        const error = codes[scenario];
        response.writeHead(error ? error[0] : 200);
        response.end(JSON.stringify(error ? { code: error[1], message: 'Synthetic read failure' } : fixture));
      });
    });
    const bridge = await startLiveBridge(upstream.base);
    try {
      const result = await req(bridge.base, 'GET', '/api/team/work?project=demo&work=WORK&workstream=stream&contract=current');
      assert.deepEqual(queries, [{ protocol_version: 1, op: 'work.snapshot', work_id: 'WORK', workstream_id: 'stream', max_context_bytes: 262144 }]);
      if (['normal', 'incomplete'].includes(scenario)) {
        const work = result.json.work;
        assert.equal(work.snapshot.consistency, 'repeatable_read'); assert.equal(work.snapshot.project_revision, '20');
        assert.equal(work.status, 'in_progress'); assert.equal(work.progress_report.phase, 'delivered');
        assert.equal(work.progress_report.recorded_project_revision, '19');
        assert.equal(work.progress_report.client_observed_at_unix_ms, null);
        assert.equal(work.execution.terminal_reported, true); assert.equal(work.execution.artifact_verified, false);
        assert.equal(work.execution.settlement_basis, 'caller_asserted');
        assert.deepEqual(work.collaboration, fixture.data.observation.collaboration);
        assert.equal(work.pr_reference, null);
        if (scenario === 'incomplete') assert.equal(work.guidance.code, 'restore_context');
      } else {
        assert.equal(result.json.ok, false); assert.equal(result.json.work, undefined);
        assert.equal(result.json.error.code, codes[scenario]?.[1] || 'BadGateway');
      }
    } finally { await bridge.close(); await upstream.close(); }
  });
}

test('a stalled optional repository observation never delays the atomic AWR response', async () => {
  let release, timer;
  const gate = new Promise(resolve => { release = resolve; });
  const fixture = atomicWorkFixture();
  fixture.data.observation.pr_deliveries = [{ state: 'active', contract_matches_current: true,
    url: 'https://github.com/example/repo/pull/1', head_sha: 'a'.repeat(40) }];
  const upstream = await startMockUpstream((_request, response) => {
    response.setHeader('content-type', 'application/json'); response.end(JSON.stringify(fixture));
  });
  const bridge = await startLiveBridge(upstream.base, { githubFetch: async () => { await gate; return { ok: false, status: 503 }; } });
  try {
    const result = await Promise.race([
      req(bridge.base, 'GET', '/api/team/work?project=demo&work=WORK&workstream=stream&contract=current'),
      new Promise((_resolve, reject) => { timer = setTimeout(() => reject(new Error('AWR waited for the optional repository')), 1000); }),
    ]);
    assert.equal(result.json.ok, true); assert.equal(result.json.work.progress_report.summary, 'Implementation submitted');
    assert.equal(result.json.work.github.pending, true); assert.equal(result.json.work.github.observed_at_ms, null);
  } finally { clearTimeout(timer); release(); await bridge.close(); await upstream.close(); }
});

for (const legacy of [false, true]) {
  test(`scoped detail deadline aborts the upstream read${legacy ? ' across legacy fallback' : ''} without retrying`, async () => {
    const queries = [];
    let aborted;
    const stopped = new Promise(resolve => { aborted = resolve; });
    const upstream = await startMockUpstream((request, response) => {
      const chunks = []; request.on('data', chunk => chunks.push(chunk)); request.on('end', () => {
        const query = JSON.parse(Buffer.concat(chunks).toString()); queries.push(query.op);
        if (legacy && query.op === 'work.snapshot') {
          response.writeHead(400, { 'content-type': 'application/json' });
          response.end(JSON.stringify({ code: 'Unsupported' }));
        } else response.on('close', () => aborted(!response.writableEnded));
      });
    });
    const bridge = await startLiveBridge(upstream.base);
    try {
      const result = await req(bridge.base, 'GET', '/api/team/work?project=demo&work=WORK&workstream=stream&contract=current');
      assert.equal(result.json.ok, false); assert.equal(result.json.error.code, 'ReadTimeout');
      assert.equal(result.json.work, undefined);
      assert.equal(await stopped, true);
      assert.deepEqual(queries, legacy ? ['work.snapshot', 'work.prepare'] : ['work.snapshot']);
    } finally { await bridge.close(); await upstream.close(); }
  });
}

test('member connection URL is configured independently of the private bridge URL', async () => {
  const upstream = await startMockUpstream(async (req, res) => {
    res.setHeader('content-type', 'application/json');
    if (req.url === '/v1/web/session') res.end(JSON.stringify({ session_id: 'synthetic' }));
    else res.end(JSON.stringify({ items: [], next_cursor: null }));
  });
  try {
    const bridge = createTeamBridge({ teamUrl: upstream.base, teamPublicUrl: 'https://team.example/awr', port: 7382 });
    const result = await bridge.routes['GET /api/team/overview'](new URL('http://localhost/api/team/overview?project=p'), null,
      { headers: { cookie: 'synthetic' } }, { setHeader() {} });
    assert.equal(result.mcp_url, 'https://team.example/awr/v1/projects/p/mcp');
    for (const url of ['https://user:secret@team.example', 'https://team.example/?token=hidden', 'https://team.example/;command'])
      assert.throws(() => createTeamBridge({ teamUrl: upstream.base, teamPublicUrl: url }));
  } finally { await upstream.close(); }
});


test('member administration and activity proxies allow only designed operations and preserve server denials', async () => {
  const calls = [];
  const upstream = await startMockUpstream((request, response) => {
    const chunks=[]; request.on('data', c=>chunks.push(c)); request.on('end',()=>{
      calls.push({ path: request.url, body: JSON.parse(Buffer.concat(chunks).toString()), cookie: request.headers.cookie });
      response.setHeader('content-type','application/json');
      if (request.headers.cookie !== 'awr_web_session=manager') {
        response.writeHead(403); response.end(JSON.stringify({ code: 'Forbidden' }));
      } else response.end(JSON.stringify(request.url.endsWith('/query') ? { data: { scope:'project',items:[],next_cursor:null } } : { items:[],next_cursor:null }));
    });
  });
  const bridge=await startLiveBridge(upstream.base);
  try {
    const directory=await req(bridge.base,'POST','/api/team/access',{ cookie:'awr_web_session=manager',body:{ project:'demo',operation:'inspect',payload:{protocol_version:1,limit:25} } });
    assert.equal(directory.json.ok,true); assert.deepEqual(directory.json.data.items,[]);
    const denied=await req(bridge.base,'POST','/api/team/access',{ cookie:'awr_web_session=member',body:{ project:'demo',operation:'inspect',payload:{protocol_version:1} } });
    assert.equal(denied.json.error.code,'Forbidden');
    const invalid=await req(bridge.base,'POST','/api/team/access',{ cookie:'awr_web_session=manager',body:{ project:'demo',operation:'../command',payload:{} } });
    assert.equal(invalid.json.error.code,'InvalidInput');
    const activity=await req(bridge.base,'GET','/api/team/activity?project=demo&kind=requests&member_actor_id=alex&cursor=page',{cookie:'awr_web_session=manager'});
    assert.equal(activity.json.ok,true);
    assert.deepEqual(calls.at(-1).body,{protocol_version:1,op:'audit.requests',limit:50,cursor:'page',member_actor_id:'alex'});
    assert.equal(calls.length,3);
  } finally {await bridge.close();await upstream.close();}
});

test('live /api/team/events streams upstream SSE frames and rejects unauthenticated requests', async () => {
  const upstream = await startMockUpstream((request, response) => {
    if (request.url !== '/v1/web/projects/demo/events') {
      response.writeHead(404, { 'content-type': 'application/json' });
      response.end(JSON.stringify({ code: 'NotFound' }));
      return;
    }
    if (request.headers['x-awr-web'] !== '1' || request.headers.cookie !== 'awr_web_session=ok') {
      response.writeHead(401, { 'content-type': 'application/json' });
      response.end(JSON.stringify({ code: 'Unauthenticated', message: 'no web session' }));
      return;
    }
    response.writeHead(200, {
      'content-type': 'text/event-stream; charset=utf-8',
      'cache-control': 'no-store',
    });
    response.write('event: ready\ndata: {"project":"demo"}\n\n');
    setTimeout(() => {
      response.write('event: change\ndata: {"project":"demo","op":"review.decide","work_id":"W-1","at_ms":1}\n\n');
      response.end();
    }, 20);
  });
  const bridge = await startLiveBridge(upstream.base);
  try {
    const unauth = await req(bridge.base, 'GET', '/api/team/events?project=demo');
    assert.equal(unauth.status, 401);
    assert.equal(unauth.json.ok, false);
    assert.equal(unauth.json.error.code, 'Unauthenticated');

    const streamRes = await fetch(`${bridge.base}/api/team/events?project=demo`, {
      headers: { cookie: 'awr_web_session=ok' },
    });
    assert.equal(streamRes.status, 200);
    assert.match(streamRes.headers.get('content-type') || '', /text\/event-stream/);
    const body = await streamRes.text();
    assert.match(body, /event: ready/);
    assert.match(body, /event: change/);
    assert.match(body, /review\.decide/);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('live POST /api/team/projects/create forwards bounded fields and surfaces duplicate conflicts', async () => {
  const seen = [];
  const upstream = await startMockUpstream((request, response) => {
    const chunks = [];
    request.on('data', (c) => chunks.push(c));
    request.on('end', () => {
      const body = JSON.parse(Buffer.concat(chunks).toString('utf8'));
      seen.push({ path: request.url, body });
      response.setHeader('content-type', 'application/json');
      if (body.key === 'taken') {
        response.writeHead(409);
        response.end(JSON.stringify({ code: 'ProjectAlreadyExists', message: 'already exists' }));
        return;
      }
      response.end(JSON.stringify({
        ok: true,
        project: { key: body.key, tenant_id: 't1', project_id: 'p2', title: body.title },
        workstream_id: '01JWS',
      }));
    });
  });
  const bridge = await startLiveBridge(upstream.base);
  try {
    const forged = await req(bridge.base, 'POST', '/api/team/projects/create', {
      cookie: 'awr_web_session=admin',
      body: { key: 'alpha', title: 'Alpha', tenant_id: 'evil' },
    });
    assert.equal(forged.json.ok, false);
    assert.equal(forged.json.error.code, 'InvalidInput');

    const created = await req(bridge.base, 'POST', '/api/team/projects/create', {
      cookie: 'awr_web_session=admin',
      body: { key: 'payments-v2', title: 'Payments', workstream_title: 'Core' },
    });
    assert.equal(created.json.ok, true);
    assert.equal(created.json.project.key, 'payments-v2');
    assert.deepEqual(seen[0], {
      path: '/v1/web/projects',
      body: { protocol_version: 1, key: 'payments-v2', title: 'Payments', workstream_title: 'Core' },
    });

    const dup = await req(bridge.base, 'POST', '/api/team/projects/create', {
      cookie: 'awr_web_session=admin',
      body: { key: 'taken', title: 'Taken' },
    });
    assert.equal(dup.json.ok, false);
    assert.equal(dup.json.error.code, 'ProjectAlreadyExists');
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('live POST /api/team/projects/import/preview and apply proxy bounded payloads up to 4 MiB', async () => {
  const seen = [];
  const upstream = await startMockUpstream((request, response) => {
    const chunks = [];
    request.on('data', (c) => chunks.push(c));
    request.on('end', () => {
      const body = JSON.parse(Buffer.concat(chunks).toString('utf8'));
      seen.push({ path: request.url, body });
      response.setHeader('content-type', 'application/json');
      if (request.url === '/v1/web/projects/import/preview') {
        response.end(JSON.stringify({
          ok: true,
          preview: {
            suggested_key: 'billing-local',
            suggested_title: 'Billing Local',
            source_project_key: 'billing-local',
            matched_files: ['GOALS.md', 'work-ledger.yaml'],
            request_id: 'web-import-1234567890abcdef',
            provenance_sha256: 'a'.repeat(64),
            strategy_a: {
              strategy: 'A_active_clean_historical_baseline',
              active_works_count: 1,
              historical_baseline_count: 1,
              cancelled_works_count: 0,
              resolved_historical_dependencies: 1,
              goals_count: 1,
            },
            goals: [{ key: 'G-1', title: 'Launch Billing', status: 'active', success_criteria: [] }],
            works: [
              { key: 'W-1', title: 'Done', personal_status: 'completed', acceptance: [], dependencies: [], goal_keys: ['G-1'] },
              { key: 'W-2', title: 'Live', personal_status: 'in_progress', acceptance: [], dependencies: ['W-1'], goal_keys: ['G-1'] },
            ],
            warnings: [],
          },
        }));
        return;
      }
      response.end(JSON.stringify({
        ok: true,
        project: { key: body.key, tenant_id: 't1', project_id: 'p3', title: body.title },
        bootstrap: {
          active_works_count: 1,
          historical_baseline_count: 1,
          cancelled_works_count: 0,
          default_owner_person_id: 'beta-owner',
        },
      }));
    });
  });
  const bridge = await startLiveBridge(upstream.base);
  try {
    // Reject forged extra fields
    const forged = await req(bridge.base, 'POST', '/api/team/projects/import/preview', {
      cookie: 'awr_web_session=admin',
      body: { files: [{ path: 'work-ledger.yaml', text: 'x' }], actor_id: 'evil' },
    });
    assert.equal(forged.json.ok, false);
    assert.equal(forged.json.error.code, 'InvalidInput');

    // Accept > 64 KiB local ledger bundle on import preview
    const bigText = `# padding ${'x'.repeat(80000)}\nwork_items: []\n`;
    const preview = await req(bridge.base, 'POST', '/api/team/projects/import/preview', {
      cookie: 'awr_web_session=admin',
      body: { folder_hint: 'billing-local', files: [{ path: 'work-ledger.yaml', text: bigText }] },
    });
    assert.equal(preview.status, 200);
    assert.equal(preview.json.ok, true);
    assert.equal(preview.json.preview.strategy_a.active_works_count, 1);
    assert.equal(seen[0].path, '/v1/web/projects/import/preview');

    // Apply atomically
    const applied = await req(bridge.base, 'POST', '/api/team/projects/import/apply', {
      cookie: 'awr_web_session=admin',
      body: {
        key: 'billing-team',
        title: 'Billing Team',
        workstream_title: 'Main',
        request_id: preview.json.preview.request_id,
        source_project_key: preview.json.preview.source_project_key,
        provenance_sha256: preview.json.preview.provenance_sha256,
        goals: preview.json.preview.goals,
        works: preview.json.preview.works,
      },
    });
    assert.equal(applied.status, 200);
    assert.equal(applied.json.ok, true);
    assert.equal(applied.json.project.key, 'billing-team');
    assert.equal(seen[1].path, '/v1/web/projects/import/apply');
    assert.equal(seen[1].body.protocol_version, 1);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('coordination proxies a single scoped page and preserves empty-page cursors and semantic items', async () => {
  const calls = [];
  const item = coordinationItem();
  const upstream = await startMockUpstream((request, response) => {
    const chunks = []; request.on('data', c => chunks.push(c)); request.on('end', () => {
      const query = JSON.parse(Buffer.concat(chunks).toString());
      calls.push({ path: request.url, cookie: request.headers.cookie, query });
      response.end(JSON.stringify(query.cursor ? coordinationPage([item]) : coordinationPage([], 'opaque-next')));
    });
  });
  const bridge = await startLiveBridge(upstream.base);
  try {
    const first = await req(bridge.base, 'GET', '/api/team/inbox?project=demo', { cookie: 'awr_web_session=member-session' });
    assert.equal(first.json.ok, true);
    assert.deepEqual(first.json.result, coordinationPage([], 'opaque-next'));
    // OBS-002 freshness envelope: the coordination page is measured by the
    // service (authoritative) and by this bridge (page_read); no caller
    // report plane exists on this read.
    assert.equal(first.json.freshness.authoritative.status, 'measured');
    assert.equal(first.json.freshness.authoritative.project_revision, '20');
    assert.deepEqual(first.json.freshness.report_received, { status: 'not_measured' });
    assert.equal(first.json.freshness.page_read.status, 'measured');
    assert.equal(calls.length, 1, 'The bridge must not drain all pages or query providers');
    const next = await req(bridge.base, 'GET', '/api/team/inbox?project=demo&cursor=opaque-next', { cookie: 'awr_web_session=member-session' });
    assert.deepEqual(next.json.result.data.items, [item]);
    assert.deepEqual(calls.map(c => c.query), [{ protocol_version: 1, op: 'work.inbox', limit: 20 },
      { protocol_version: 1, op: 'work.inbox', limit: 20, cursor: 'opaque-next' }]);
    assert.ok(calls.every(c => c.path === '/v1/web/projects/demo/query' && c.cookie === 'awr_web_session=member-session'));
  } finally { await bridge.close(); await upstream.close(); }
});

for (const code of ['Forbidden', 'Unauthenticated', 'CursorExpired', 'SourceChanged', 'Unsupported']) {
  test(`coordination preserves ${code} without treating it as an empty page`, async () => {
    const upstream = await startMockUpstream((_request, response) => {
      response.writeHead(403); response.end(JSON.stringify({ code, message: 'Current read refused' }));
    });
    const bridge = await startLiveBridge(upstream.base);
    try {
      const result = await req(bridge.base, 'GET', '/api/team/inbox?project=demo&cursor=old');
      assert.equal(result.json.ok, false);
      assert.deepEqual(result.json.error, { code, message: 'Current read refused' });
      assert.equal(result.json.result, undefined);
      // The failed read keeps its clocks: the planes say failed with the code.
      assert.deepEqual(result.json.freshness.authoritative, { status: 'failed', error_code: code });
    } finally { await bridge.close(); await upstream.close(); }
  });
}

for (const kind of ['oversized', 'repeated_cursor', 'too_many', 'missing_versions', 'missing_cursor',
  'authorized', 'wrong_work', 'write_selector', 'mismatched_selector', 'bad_identity', 'invalid_guidance']) {
  test(`coordination refuses the ${kind} page without publishing its items`, async () => {
    const page = coordinationPage([coordinationItem()]);
    if (kind === 'oversized') page.data.padding = 'x'.repeat(65537);
    if (kind === 'repeated_cursor') page.data.next_cursor = 'old';
    if (kind === 'too_many') page.data.items = Array.from({ length: 21 }, coordinationItem);
    if (kind === 'missing_versions') delete page.coordinator_epoch;
    if (kind === 'missing_cursor') delete page.data.next_cursor;
    if (kind === 'authorized') page.data.execution_authorized = true;
    if (kind === 'wrong_work') page.data.items[0].work_id = 'OTHER';
    if (kind === 'write_selector') { page.data.items[0].next_query.op = 'review.decide'; page.data.items[0].guidance.action.op = 'review.decide'; }
    if (kind === 'mismatched_selector') page.data.items[0].guidance.action.query = { ...page.data.items[0].next_query, review_round_id: 'OTHER' };
    if (kind === 'bad_identity') page.data.identity = {};
    if (kind === 'invalid_guidance') delete page.data.items[0].guidance.because;
    const upstream = await startMockUpstream((_request, response) => response.end(JSON.stringify(page)));
    const bridge = await startLiveBridge(upstream.base);
    try {
      const result = await req(bridge.base, 'GET', '/api/team/inbox?project=demo&cursor=old');
      assert.equal(result.json.ok, false); assert.equal(result.json.result, undefined);
      assert.equal(result.json.error.code, kind === 'oversized' ? 'ResponseTooLarge' : 'BadGateway');
    } finally { await bridge.close(); await upstream.close(); }
  });
}

test('coordination accepts only its bounded page parameters and never falls back to demo', async () => {
  let calls = 0;
  const upstream = await startMockUpstream((_request, response) => { calls++; response.end('{}'); });
  const bridge = await startLiveBridge(upstream.base), demo = await startBridge();
  try {
    for (const path of ['/api/team/inbox', '/api/team/inbox?project=demo&limit=100',
      '/api/team/inbox?project=demo&work=private', '/api/team/inbox?project=demo&cursor=',
      '/api/team/inbox?project=demo&cursor=' + 'x'.repeat(4097)]) {
      const result = await req(bridge.base, 'GET', path); assert.equal(result.json.error.code, 'InvalidInput');
    }
    assert.equal(calls, 0);
    assert.equal((await req(demo.base, 'GET', '/api/team/inbox?project=demo')).json.error.code, 'Unsupported');
  } finally { await bridge.close(); await demo.close(); await upstream.close(); }
});

test('a rework limit reminder carries an exact admission read and no command', async () => {
  const item = coordinationItem('work.admission');
  item.event_kind = 'reassessment_required';
  item.guidance.code = 'reassessment_required';
  const upstream = await startMockUpstream((_request, response) => response.end(JSON.stringify(coordinationPage([item]))));
  const bridge = await startLiveBridge(upstream.base);
  try {
    const read = () => req(bridge.base, 'POST', '/api/team/read', {
      body: { project: 'demo', query: { protocol_version: 1, op: 'work.inbox' } },
    });
    assert.deepEqual((await read()).json.result.data.items, [item]);
    item.event_kind = 'repeated_return';
    assert.equal((await read()).json.error.code, 'BadGateway');
    item.event_kind = 'reassessment_required';
    item.next_query.override = true;
    assert.equal((await read()).json.error.code, 'BadGateway');
  } finally { await bridge.close(); await upstream.close(); }
});

for (const op of ['work.prepare', 'work.admission', 'work.observe', 'work.recovery', 'review.inspect',
  'delivery.neutral.inspect', 'delivery.integration.inspect', 'delivery.source.status']) {
  test(`coordination detail forwards the exact ${op} selector as an authorized read`, async () => {
    const calls = [], query = coordinationItem(op).next_query;
    // Single-object responses echo the requested identity, as the service does.
    const result = { protocol_version: 1, scope_id: 'main', project_revision: '20', source_snapshot_id: 'source',
      coordinator_epoch: 'epoch', workstream_id: 'stream', data: { work_id: 'WORK', execution_authorized: false,
        ...(op === 'review.inspect' ? { review: { work_id: 'WORK', round_id: query.review_round_id } } : {}),
        ...(op === 'delivery.integration.inspect' ? { integration_id: query.request_id } : {}) } };
    const upstream = await startMockUpstream((request, response) => {
      const chunks = []; request.on('data', c => chunks.push(c)); request.on('end', () => {
        calls.push({ path: request.url, query: JSON.parse(Buffer.concat(chunks).toString()) }); response.end(JSON.stringify(result));
      });
    });
    const bridge = await startLiveBridge(upstream.base);
    try {
      const read = await req(bridge.base, 'POST', '/api/team/inbox-detail', { body: { project: 'demo', query } });
      assert.equal(read.json.ok, true);
      assert.deepEqual(read.json.query, query);
      assert.deepEqual(read.json.result, result);
      assert.equal(read.json.freshness.authoritative.status, 'measured');
      assert.equal(read.json.freshness.page_read.status, 'measured');
      assert.deepEqual(calls, [{ path: '/v1/web/projects/demo/query', query }]);
    } finally { await bridge.close(); await upstream.close(); }
  });
}

test('coordination detail rejects commands, additional authority selectors and incomplete references', async () => {
  let calls = 0;
  const upstream = await startMockUpstream((_request, response) => { calls++; response.end('{}'); });
  const bridge = await startLiveBridge(upstream.base);
  try {
    const query = coordinationItem().next_query;
    for (const candidate of [{ ...query, op: 'review.decide' }, { ...query, actor_id: 'administrator' },
      { ...query, review_round_id: undefined }, { ...query, review_round_id: '' }, { ...query, session_id: 'other' },
      { ...query, protocol_version: 2 }, { ...query, max_context_bytes: 262144 }]) {
      const read = await req(bridge.base, 'POST', '/api/team/inbox-detail', { body: { project: 'demo', query: candidate } });
      assert.equal(read.json.error.code, 'InvalidInput');
    }
    assert.equal(calls, 0);
  } finally { await bridge.close(); await upstream.close(); }
});

test('coordination detail refuses a mismatched work or response envelope without exposing data', async () => {
  let result;
  const upstream = await startMockUpstream((_request, response) => response.end(JSON.stringify(result)));
  const bridge = await startLiveBridge(upstream.base);
  try {
    const query = coordinationItem().next_query;
    const base = { protocol_version: 1, scope_id: 'main', workstream_id: 'stream', source_snapshot_id: 'source',
      project_revision: '20', coordinator_epoch: 'epoch', data: { work_id: 'WORK' } };
    for (const fixture of [{ ...base, workstream_id: 'private-stream' }, { ...base, data: { review: { work_id: 'OTHER' } } },
      { ...base, data: { work_id: 'OTHER' } }, { ...base, data: { execution_authorized: true } }, { ...base, data: null },
      { ...base, coordinator_epoch: undefined }, { ...base, protocol_version: 2 }]) {
      result = fixture;
      const read = await req(bridge.base, 'POST', '/api/team/inbox-detail', { body: { project: 'demo', query } });
      assert.equal(read.json.error.code, 'BadGateway'); assert.equal(read.json.result, undefined);
    }
  } finally { await bridge.close(); await upstream.close(); }
});

test('a stalled coordination read is bounded and never retries or issues a write', async () => {
  const calls = [];
  const upstream = await startMockUpstream((request, _response) => { calls.push(request.url); });
  const bridge = await startLiveBridge(upstream.base);
  try {
    const started = Date.now();
    const result = await req(bridge.base, 'GET', '/api/team/inbox?project=demo');
    assert.equal(result.json.error.code, 'ReadTimeout'); assert.equal(result.json.result, undefined);
    assert.ok(Date.now() - started < 6500);
    assert.deepEqual(calls, ['/v1/web/projects/demo/query']);
  } finally { await bridge.close(); await upstream.close(); }
});

test('coordination detail rejects a different review round or integration request', async () => {
  let result;
  const upstream = await startMockUpstream((_request, response) => response.end(JSON.stringify(result)));
  const bridge = await startLiveBridge(upstream.base);
  try {
    for (const op of ['review.inspect', 'delivery.integration.inspect']) {
      const query = coordinationItem(op).next_query;
      result = { protocol_version: 1, scope_id: 'main', workstream_id: 'stream', source_snapshot_id: 'source',
        project_revision: '20', coordinator_epoch: 'epoch', data: { work_id: 'WORK',
          ...(op === 'review.inspect' ? { review: { work_id: 'WORK', round_id: 'OTHER' } } : { integration_id: 'OTHER' }) } };
      const rejected = await req(bridge.base, 'POST', '/api/team/inbox-detail', { body: { project: 'demo', query } });
      assert.equal(rejected.json.error.code, 'BadGateway'); assert.equal(rejected.json.result, undefined);
      if (op === 'review.inspect') result.data.review.round_id = query.review_round_id;
      else result.data.integration_id = query.request_id;
      const accepted = await req(bridge.base, 'POST', '/api/team/inbox-detail', { body: { project: 'demo', query } });
      assert.equal(accepted.json.ok, true);
      assert.deepEqual(accepted.json.query, query);
      assert.deepEqual(accepted.json.result, result);
      assert.equal(accepted.json.freshness.authoritative.status, 'measured');
    }
  } finally { await bridge.close(); await upstream.close(); }
});


test('the relocated bridge finds explicitly selected legacy demonstration fixtures', async () => {
  const bridge = await startBridge({ teamFixtureDir: FIXTURE_DIR, demo: true });
  try {
    const overview = await req(bridge.base, 'GET', '/api/team/overview?view=team&project=demo');
    assert.equal(overview.json.ok, true);
    assert.ok(overview.json.works.some((work) => work.key === 'TW-202'));
  } finally {
    await bridge.close();
  }
});

test('legacy browser intents fail before selection, preparation, session creation or a write', async (t) => {
  const calls = [];
  const upstream = await startMockUpstream((request, response) => {
    calls.push(request.url);
    response.end(JSON.stringify({ ok: true, data: { items: [
      { candidate_id: 'draft-A', candidate_digest: 'a'.repeat(64), state: 'draft' },
      { candidate_id: 'draft-B', candidate_digest: 'b'.repeat(64), state: 'draft' },
    ] } }));
  });
  const bridge = await startLiveBridge(upstream.base);
  t.after(() => bridge.close());
  t.after(() => upstream.close());
  const intents = [
    ...['approve', 'return'].flatMap((decision) =>
      ['plan:draft-B', 'draft-B', 'plan:removed', undefined].map((source_id) => ({
        kind: 'plan-approval', decision, source_id, candidate_digest: 'c'.repeat(64),
      }))),
    { kind: 'decision', decision: 'approve', source_id: 'question-B' },
    { kind: 'answer', decision: 'answer', source_id: 'stale-question' },
    { kind: 'review', decision: 'return', source_id: 'stale-round' },
    { kind: 'review', decision: 'approve' },
    { kind: 'handoff', decision: 'accept', source_id: 'handoff-B' },
    { kind: 'handoff', decision: 'return', source_id: 'unavailable' },
    { kind: 'lesson', decision: 'approve', source_id: 'lesson-B' },
    { kind: 'execution', decision: 'reconcile' },
  ];
  await Promise.all(intents.map(async (intent, index) => {
    const { json } = await req(bridge.base, 'POST', '/api/team/action', {
      cookie: 'awr_web_session=member-session',
      body: { project: 'demo', request_id: 'req-' + index, intent: { work_id: 'work-B', ...intent } },
    });
    assert.equal(json.ok, false);
    assert.equal(json.error.code, 'Unsupported');
    assert.equal(json.receipt, undefined);
  }));
  assert.deepEqual(calls, []);
});

test('authenticated periodic updates retain their dedicated endpoint', async () => {
  const calls = [];
  const upstream = await startMockUpstream(async (request, response) => {
    const chunks = [];
    for await (const c of request) chunks.push(c);
    const body = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}');
    calls.push({ url: request.url, body });
    if (request.url === '/v1/web/session') {
      return response.end(JSON.stringify({ authenticated: true, actor_id: 'lead', projects: ['demo'] }));
    }
    if (request.url === '/v1/web/projects/demo/updates/record') {
      return response.end(JSON.stringify({
        replayed: false,
        receipt: { op: 'update.record', update_id: 'UPD-99', status: body.status, summary: body.summary },
      }));
    }
    response.statusCode = 404;
    response.end(JSON.stringify({ code: 'NotFound', message: request.url }));
  });
  const bridge = await startLiveBridge(upstream.base);
  try {
    const updRes = await req(bridge.base, 'POST', '/api/team/updates/record', {
      body: {
        project: 'demo',
        request_id: 'req-upd-1',
        period_kind: 'week',
        period_key: '2026-W47',
        starts_on: '2026-11-16',
        ends_on: '2026-11-22',
        status: 'risk',
        summary: 'Waiting on independent review before release.',
      },
    });
    assert.equal(updRes.json.ok, true);
    assert.equal(updRes.json.update_id, 'UPD-99');
    const updCall = calls.find((c) => c.url === '/v1/web/projects/demo/updates/record');
    assert.ok(updCall);
    assert.equal(updCall.body.status, 'risk');
    assert.equal(updCall.body.protocol_version, 1);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('live bridge proxies SSO providers, start redirect, and callback cookie rewrite', async () => {
  const calls = [];
  const upstream = await startMockUpstream((request, response) => {
    calls.push({ method: request.method, url: request.url });
    if (request.url === '/v1/web/auth/providers') {
      response.writeHead(200, { 'content-type': 'application/json' });
      return response.end(JSON.stringify({
        ok: true,
        providers: [
          { id: 'github', kind: 'github', display_name: 'GitHub', start_path: 'https://evil.example/hijack' },
          { id: 'BAD ID', kind: 'oidc', display_name: 'Invalid' },
        ],
      }));
    }
    if (request.url.startsWith('/v1/web/auth/sso/github/start')) {
      response.writeHead(302, {
        location: 'https://github.com/login/oauth/authorize?client_id=cid&state=st1',
      });
      return response.end();
    }
    if (request.url.startsWith('/v1/web/auth/sso/github/callback')) {
      response.writeHead(302, {
        location: 'https://observer.example/projects?scope=demo',
        'set-cookie': 'awr_web_session=ws_sso_123; HttpOnly; Path=/v1/web; SameSite=Strict; Max-Age=28800',
      });
      return response.end();
    }
    response.statusCode = 404;
    response.end(JSON.stringify({ code: 'NotFound' }));
  });
  const bridge = await startLiveBridge(upstream.base);
  try {
    // 1. Providers list sanitizes start_path and drops malformed IDs.
    const providersRes = await req(bridge.base, 'GET', '/api/team/auth/providers');
    assert.equal(providersRes.status, 200);
    assert.equal(providersRes.json.ok, true);
    assert.deepEqual(providersRes.json.providers, [
      {
        id: 'github',
        kind: 'github',
        display_name: 'GitHub',
        start_path: '/api/team/auth/sso/start?provider=github',
      },
    ]);

    // 2. SSO start forwards 302 redirect to the IdP and sanitizes return_to.
    const startRes = await fetch(
      `${bridge.base}/api/team/auth/sso/start?provider=github&return_to=${encodeURIComponent('/projects')}`,
      { headers: GUARD, redirect: 'manual' },
    );
    assert.equal(startRes.status, 302);
    assert.equal(
      startRes.headers.get('location'),
      'https://github.com/login/oauth/authorize?client_id=cid&state=st1',
    );
    assert.ok(calls.some((c) => c.url === '/v1/web/auth/sso/github/start?return_to=%2Fprojects'));

    // 3. Invalid provider fails closed without calling upstream.
    const badStart = await fetch(`${bridge.base}/api/team/auth/sso/start?provider=../evil`, {
      headers: GUARD,
      redirect: 'manual',
    });
    assert.equal(badStart.status, 302);
    assert.equal(badStart.headers.get('location'), '/account?sso_error=sso_unavailable');

    // 4. Path-segment SSO callback rewrites Set-Cookie Path=/v1/web -> Path=/api/team and returns relative Location.
    const cbRes = await fetch(`${bridge.base}/api/team/auth/sso/callback/github?code=c1&state=st1`, {
      headers: GUARD,
      redirect: 'manual',
    });
    assert.equal(cbRes.status, 302);
    assert.equal(cbRes.headers.get('location'), '/projects?scope=demo');
    const cookies = typeof cbRes.headers.getSetCookie === 'function' ? cbRes.headers.getSetCookie() : [];
    assert.equal(cookies.length, 1);
    assert.match(cookies[0], /^awr_web_session=ws_sso_123;/);
    assert.match(cookies[0], /Path=\/api\/team(?:;|$)/);
    assert.doesNotMatch(cookies[0], /Path=\/v1\/web/);
    assert.ok(calls.some((c) => c.url === '/v1/web/auth/sso/github/callback?code=c1&state=st1'));
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('GET /api/team/auth/session reports live authentication state without leaking credentials', async () => {
  let authed = false;
  const upstream = await startMockUpstream((request, response) => {
    if (request.url === '/v1/web/session') {
      response.writeHead(authed ? 200 : 401, { 'content-type': 'application/json' });
      response.end(JSON.stringify(authed ? { session_id: 'ws_1', expires_at_ms: 9999999999 } : { error: 'Unauthenticated' }));
      return;
    }
    response.writeHead(404);
    response.end();
  });
  const bridge = await startLiveBridge(upstream.base);
  try {
    const unauthRes = await req(bridge.base, 'GET', '/api/team/auth/session');
    assert.equal(unauthRes.status, 200);
    assert.deepEqual(unauthRes.json, { ok: true, mode: 'live', authenticated: false });

    authed = true;
    const authRes = await req(bridge.base, 'GET', '/api/team/auth/session');
    assert.equal(authRes.status, 200);
    assert.deepEqual(authRes.json, { ok: true, mode: 'live', authenticated: true });
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('an interrupted session check never becomes a sign-in or a sign-out', async () => {
  let reply;
  const upstream = await startMockUpstream((_request, response) => {
    response.writeHead(reply.status, { 'content-type': 'application/json' });
    response.end(JSON.stringify(reply.body));
  });
  const bridge = await startLiveBridge(upstream.base);
  const read = async () => (await req(bridge.base, 'GET', '/api/team/auth/session')).json;
  try {
    for (reply of [
      { status: 503, body: { message: 'internal details' } },
      { status: 403, body: { code: 'Forbidden' } },
      { status: 401, body: { code: 'BadGateway' } },
      { status: 200, body: { ok: false } },
      { status: 200, body: { ok: true, expires_at_ms: 9999999999 } },
      { status: 200, body: { session_id: 'test-session' } },
    ]) {
      const result = await read();
      assert.equal(result.ok, false);
      assert.equal(result.error.code, 'SessionCheckUnavailable');
      assert.equal(Object.hasOwn(result, 'authenticated'), false);
      assert.doesNotMatch(JSON.stringify(result), /internal details|test-session/);
    }
    reply = { status: 401, body: { code: 'SessionExpired' } };
    assert.deepEqual(await read(), { ok: true, mode: 'live', authenticated: false });
    reply = { status: 200, body: { ok: true, session_id: 'test-session', expires_at_ms: 9999999999 } };
    assert.deepEqual(await read(), { ok: true, mode: 'live', authenticated: true });
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('handoff details reject different or missing targets even within one work', async (t) => {
  let handoff;
  const upstream = await startMockUpstream((_request, response) => response.end(JSON.stringify({
    protocol_version: 1, scope_id: 'main', project_revision: '2', coordinator_epoch: 'epoch', source_snapshot_id: 'source',
    data: { handoff },
  })));
  const bridge = await startLiveBridge(upstream.base);
  t.after(() => bridge.close());
  t.after(() => upstream.close());
  const read = () => req(bridge.base, 'POST', '/api/team/read', {
    body: { project: 'demo', query: { protocol_version: 1, op: 'handoff.inspect', handoff_id: 'target', work_id: 'selected' } },
  });
  for (handoff of [
    { id: 'other', work_item_id: 'selected' }, { id: 'target', work_item_id: 'other' },
    { id: 'target' }, { work_item_id: 'selected' }, { id: 'target', work_item_id: 'selected', handoff_id: 'other' },
  ]) {
    const { json } = await read();
    assert.equal(json.error.code, 'BadGateway');
    assert.equal(json.result, undefined);
  }
  handoff = { id: 'target', work_item_id: 'selected' };
  assert.deepEqual((await read()).json.result.data.handoff, handoff);
});

test('work details reject ambiguous links without choosing any work or contract', async (t) => {
  let calls = 0;
  const upstream = await startMockUpstream((_request, response) => { calls++; response.end('{}'); });
  const bridge = await startLiveBridge(upstream.base);
  t.after(() => bridge.close());
  t.after(() => upstream.close());
  for (const duplicate of ['work=B', 'project=other', 'workstream=other', 'contract=old']) {
    const { json } = await req(bridge.base, 'GET', '/api/team/work?project=demo&work=A&workstream=stream&contract=new&' + duplicate);
    assert.equal(json.error.code, 'InvalidInput');
  }
  assert.equal(calls, 0);
});

test('SSE frame parser reassembles split chunks and multi-frame packets cleanly', () => {
  const frames = [];
  const parser = createSseFrameParser((frame) => frames.push(frame));
  parser.push(Buffer.from('event: rea'));
  parser.push(Buffer.from('dy\ndata: {"project":"demo"}\n\nevent: ch'));
  parser.push(Buffer.from('ange\ndata: {"project":"demo","op":"session.checkpoint",'));
  parser.push(Buffer.from('"work_id":"W-7","project_revision":"19"}\n\n: keepalive\n\n'));
  parser.end();

  assert.equal(frames.length, 3);
  assert.equal(frames[0].event, 'ready');
  assert.deepEqual(frames[0].data, { project: 'demo' });
  assert.equal(frames[1].event, 'change');
  assert.deepEqual(frames[1].data, {
    project: 'demo',
    op: 'session.checkpoint',
    work_id: 'W-7',
    project_revision: '19',
  });
  assert.equal(frames[2].commentOnly, true);
  assert.equal(parseSseFrame('event: revoked\ndata: {"reason":"session_revoked"}').event, 'revoked');
});

test('live /api/team/events parses chunk-split SSE change events, invalidates overviewCache immediately, and forwards structured JSON', async () => {
  let revision = '10';
  let workstreamsReads = 0;
  let releaseEvent;
  const eventReady = new Promise((resolve) => { releaseEvent = resolve; });

  const upstream = await startMockUpstream((request, response) => {
    if (request.url === '/v1/web/session') {
      response.writeHead(200, { 'content-type': 'application/json' });
      response.end(JSON.stringify({ ok: true, session_id: 'ws_sse_1', expires_at_ms: Date.now() + 300_000 }));
      return;
    }
    if (request.url === '/v1/web/projects/demo/events') {
      response.writeHead(200, {
        'content-type': 'text/event-stream; charset=utf-8',
        'cache-control': 'no-store',
      });
      response.write('event: ready\ndata: {"project":"demo"}\n\n');
      eventReady.then(() => {
        // Split the event name and JSON payload across three separate TCP chunks.
        response.write('event: ch');
        setTimeout(() => {
          response.write('ange\ndata: {"project":"demo","op":"session.checkpoint",');
          setTimeout(() => {
            response.write('"work_id":"W-1","project_revision":"11"}\n\n');
            response.end();
          }, 10);
        }, 10);
      });
      return;
    }
    if (request.url === '/v1/web/projects/demo/query') {
      const chunks = [];
      request.on('data', (c) => chunks.push(c));
      request.on('end', () => {
        const query = JSON.parse(Buffer.concat(chunks).toString('utf8'));
        response.writeHead(200, { 'content-type': 'application/json' });
        if (query.op === 'workstreams.list') {
          workstreamsReads += 1;
          response.end(JSON.stringify({
            protocol_version: 1,
            scope_id: 'main',
            project_revision: revision,
            source_snapshot_id: 'snap-1',
            coordinator_epoch: 'epoch-1',
            items: [{ id: 'ws-1' }],
            total: 1,
            next_cursor: null,
          }));
          return;
        }
        if (query.op === 'capabilities') {
          response.end(JSON.stringify({ protocol: 'awr-team-workstream', protocol_version: 1, identity: { actor_id: 'member', role: 'reader' } }));
          return;
        }
        response.end(JSON.stringify({
          protocol_version: 1,
          scope_id: 'main',
          project_revision: revision,
          source_snapshot_id: 'snap-1',
          coordinator_epoch: 'epoch-1',
          data: { items: [{ work_id: 'W-1', title: 'Task 1' }], total: 1, next_cursor: null },
        }));
      });
      return;
    }
    response.writeHead(404, { 'content-type': 'application/json' });
    response.end(JSON.stringify({ code: 'NotFound' }));
  });

  const bridge = await startLiveBridge(upstream.base);
  const cookie = 'awr_web_session=ws_sse_1';
  try {
    // Seed overview cache (workstreams + capabilities) and confirm second read hits cache.
    const first = await req(bridge.base, 'GET', '/api/team/overview?project=demo', { cookie });
    assert.equal(first.json.ok, true);
    assert.equal(first.json.server_revision, '10');
    assert.equal(typeof first.json.last_trusted_at_unix_ms, 'number');
    assert.equal(workstreamsReads, 1);
    const cached = await req(bridge.base, 'GET', '/api/team/overview?project=demo', { cookie });
    assert.equal(cached.json.ok, true);
    assert.equal(workstreamsReads, 1, 'second read before SSE should reuse cached workstreams');

    // Open SSE stream, advance server revision, and emit split change event.
    const ssePromise = fetch(`${bridge.base}/api/team/events?project=demo`, { headers: { cookie } })
      .then((res) => res.text());
    revision = '11';
    releaseEvent();
    const sseBody = await ssePromise;
    assert.match(sseBody, /event: ready/);
    assert.match(sseBody, /event: change/);
    assert.match(sseBody, /"project_revision":"11"/);
    assert.match(sseBody, /"work_id":"W-1"/);

    // Next overview read must hit upstream fresh because SSE cleared the cached entries immediately.
    const refreshed = await req(bridge.base, 'GET', '/api/team/overview?project=demo', { cookie });
    assert.equal(refreshed.json.ok, true);
    assert.equal(refreshed.json.server_revision, '11');
    assert.equal(workstreamsReads, 2);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});
