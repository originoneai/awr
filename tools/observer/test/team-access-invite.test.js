'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const crypto = require('node:crypto');
const http = require('node:http');
const { createTeamBridge } = require('../server/team-bridge');
const { server: observerServer, start: startObserver, ARGS: observerArgs } = require('../server.js');

const SAMPLE_HASH = `sha256:${'a'.repeat(64)}`;
const SAMPLE_STATE_DIGEST = '1'.repeat(64);
const SAMPLE_PLAN_DIGEST = '2'.repeat(64);
const RAW_BEARER = `awr1.inv_dave_1234abcd.${'f'.repeat(64)}`;

function samplePlan(overrides = {}) {
  return {
    protocol_version: 1,
    subject: { id: 'dave', kind: 'human', display_name: 'Dave' },
    subject_client_id: 'dave-cli',
    role: 'developer',
    business_roles: ['developer'],
    grants: [
      {
        workstream_id: '01WS0000000000000000000001',
        authority_version: '1',
        read: true,
        write: true,
        manage: false,
        attest_execution: false,
        reconcile_execution: false,
      },
    ],
    credential: {
      id: 'inv_dave_1234abcd',
      secret_hash: SAMPLE_HASH,
      expires_at_unix_ms: null,
    },
    independent_review: false,
    remove_membership: false,
    revoke_tenant_credentials: [],
    credential_project_scoped: true,
    ...overrides,
  };
}

function startMockUpstream(handler) {
  const srv = http.createServer(handler);
  return new Promise((resolve) => {
    srv.listen(0, '127.0.0.1', () => {
      const { port } = srv.address();
      resolve({
        base: `http://127.0.0.1:${port}`,
        close: () => new Promise((done) => {
          srv.close(done);
          srv.closeAllConnections();
        }),
      });
    });
  });
}

function startBridgeHttp(options) {
  const bridge = createTeamBridge({ port: 0, ...options });
  const srv = http.createServer(async (req, res) => {
    const url = new URL(req.url, 'http://127.0.0.1');
    const handler = bridge.routes[`${req.method} ${url.pathname}`];
    if (!handler) {
      res.writeHead(404, { 'content-type': 'application/json' });
      res.end(JSON.stringify({ ok: false, error: { code: 'NoRoute' } }));
      return;
    }
    const chunks = [];
    for await (const chunk of req) chunks.push(chunk);
    const raw = Buffer.concat(chunks).toString('utf8');
    const body = raw ? JSON.parse(raw) : {};
    const json = await handler(url, body, req, res);
    const cookie = res.getHeader('set-cookie');
    const headers = { 'content-type': 'application/json' };
    if (cookie) headers['set-cookie'] = cookie;
    res.writeHead(200, headers);
    res.end(JSON.stringify(json));
  });
  return new Promise((resolve) => {
    srv.listen(0, '127.0.0.1', () => {
      const { port } = srv.address();
      resolve({
        base: `http://127.0.0.1:${port}`,
        bridge,
        close: () => new Promise((done) => {
          srv.close(done);
          srv.closeAllConnections();
        }),
      });
    });
  });
}

async function postJson(base, urlPath, body, { cookie, headers = {} } = {}) {
  const res = await fetch(base + urlPath, {
    method: 'POST',
    headers: {
      'content-type': 'application/json',
      ...(cookie ? { cookie } : {}),
      ...headers,
    },
    body: JSON.stringify(body),
  });
  const setCookie = typeof res.headers.getSetCookie === 'function' ? res.headers.getSetCookie() : [];
  return { status: res.status, json: await res.json(), setCookie };
}

test('all four /api/team/access/* endpoints enforce observer guard boundary through server.js', async () => {
  const wasListening = observerServer.listening;
  if (!wasListening) {
    observerArgs.port = 0;
    await startObserver();
  }
  const base = `http://127.0.0.1:${observerServer.address().port}`;
  const cases = [
    { path: '/api/team/access/inspect', body: { project: 'demo', protocol_version: 1 } },
    { path: '/api/team/access/preview', body: { project: 'demo', protocol_version: 1, plan: samplePlan() } },
    {
      path: '/api/team/access/apply',
      body: {
        project: 'demo',
        protocol_version: 1,
        request_id: 'req-guard-1',
        expected_state: SAMPLE_STATE_DIGEST,
        expected_plan: SAMPLE_PLAN_DIGEST,
        plan: samplePlan(),
      },
    },
    { path: '/api/team/access/outcome', body: { project: 'demo', protocol_version: 1, request_id: 'req-guard-1' } },
  ];

  try {
    for (const item of cases) {
      const noGuard = await postJson(base, item.path, item.body);
      assert.equal(noGuard.status, 403, `${item.path} must reject missing guard header`);
      assert.equal(noGuard.json.error.code, 'MissingGuardHeader', item.path);

      const foreignOrigin = await postJson(base, item.path, item.body, {
        headers: { 'x-awr-observer': '1', origin: 'https://attacker.example' },
      });
      assert.equal(foreignOrigin.status, 403, `${item.path} must reject foreign Origin`);
      assert.equal(foreignOrigin.json.error.code, 'ForbiddenOrigin', item.path);

      const crossSite = await postJson(base, item.path, item.body, {
        headers: { 'x-awr-observer': '1', 'sec-fetch-site': 'cross-site' },
      });
      assert.equal(crossSite.status, 403, `${item.path} must reject cross-site fetch metadata`);
      assert.equal(crossSite.json.error.code, 'ForbiddenSite', item.path);
    }

    // With guard header in default demo server mode, inspect responds honestly with demo: true.
    const guardedDemo = await postJson(base, '/api/team/access/inspect', {
      project: 'demo',
      protocol_version: 1,
    }, { headers: { 'x-awr-observer': '1' } });
    assert.equal(guardedDemo.status, 200);
    assert.equal(guardedDemo.json.ok, true);
    assert.equal(guardedDemo.json.demo, true);
    assert.equal(guardedDemo.json.persisted, false);
  } finally {
    if (!wasListening && observerServer.listening) {
      await new Promise((done) => {
        observerServer.close(done);
        observerServer.closeAllConnections();
      });
    }
  }
});

test('live mode forwards all four /api/team/access/* endpoints with cookie auth, x-awr-web: 1, and rewritten cookies', async () => {
  const calls = [];
  const upstream = await startMockUpstream((req, res) => {
    const chunks = [];
    req.on('data', (c) => chunks.push(c));
    req.on('end', () => {
      const raw = Buffer.concat(chunks).toString('utf8');
      calls.push({
        method: req.method,
        path: req.url,
        cookie: req.headers.cookie || null,
        webHeader: req.headers['x-awr-web'] || null,
        body: raw ? JSON.parse(raw) : null,
      });
      res.setHeader('content-type', 'application/json');
      if (req.headers.cookie !== 'awr_web_session=admin-cookie') {
        res.writeHead(req.headers.cookie ? 403 : 401);
        res.end(JSON.stringify({ code: req.headers.cookie ? 'Forbidden' : 'Unauthenticated' }));
        return;
      }
      res.setHeader('set-cookie', 'awr_web_session=admin-cookie; HttpOnly; Path=/v1/web; SameSite=Strict');
      if (req.url.endsWith('/access/inspect')) {
        res.end(JSON.stringify({
          items: [],
          next_cursor: null,
          workstreams: [
            { id: '01WS00000000000000000001', external_key: 'main', authority_version: '1', write: true },
          ],
          actor_id: 'admin',
          raw_secrets_in_response: false,
        }));
      } else if (req.url.endsWith('/access/preview')) {
        res.end(JSON.stringify({
          applied: false,
          state_digest: SAMPLE_STATE_DIGEST,
          plan_digest: SAMPLE_PLAN_DIGEST,
          desired: { subject: { id: 'dave', kind: 'human', display_name: 'Dave' }, role: 'developer' },
          raw_secrets_in_response: false,
        }));
      } else if (req.url.endsWith('/access/apply')) {
        res.end(JSON.stringify({
          replayed: false,
          receipt: { request_id: 'req-live-1', subject_actor_id: 'dave', project_revision: '42' },
          raw_secrets_in_response: false,
        }));
      } else if (req.url.endsWith('/access/outcome')) {
        res.end(JSON.stringify({
          outcome: 'committed',
          receipt: { request_id: 'req-live-1', subject_actor_id: 'dave' },
        }));
      } else {
        res.writeHead(404);
        res.end(JSON.stringify({ code: 'NotFound' }));
      }
    });
  });

  const bridge = await startBridgeHttp({ teamUrl: upstream.base, demo: false });
  try {
    const plan = samplePlan();

    const inspect = await postJson(bridge.base, '/api/team/access/inspect', {
      project: 'alpha',
      protocol_version: 1,
      limit: 50,
    }, { cookie: 'awr_web_session=admin-cookie' });
    assert.equal(inspect.json.ok, true);
    assert.equal(inspect.json.data.workstreams.length, 1);
    assert.equal(inspect.setCookie[0], 'awr_web_session=admin-cookie; HttpOnly; Path=/api/team; SameSite=Strict');

    const preview = await postJson(bridge.base, '/api/team/access/preview', {
      project: 'alpha',
      protocol_version: 1,
      plan,
    }, { cookie: 'awr_web_session=admin-cookie' });
    assert.equal(preview.json.ok, true);
    assert.equal(preview.json.data.state_digest, SAMPLE_STATE_DIGEST);
    assert.equal(preview.json.data.plan_digest, SAMPLE_PLAN_DIGEST);

    const apply = await postJson(bridge.base, '/api/team/access/apply', {
      project: 'alpha',
      protocol_version: 1,
      request_id: 'req-live-1',
      expected_state: SAMPLE_STATE_DIGEST,
      expected_plan: SAMPLE_PLAN_DIGEST,
      plan,
    }, { cookie: 'awr_web_session=admin-cookie' });
    assert.equal(apply.json.ok, true);
    assert.equal(apply.json.data.receipt.request_id, 'req-live-1');

    // Also verify wrapped { project, payload } style works on outcome.
    const outcome = await postJson(bridge.base, '/api/team/access/outcome', {
      project: 'alpha',
      payload: { protocol_version: 1, request_id: 'req-live-1' },
    }, { cookie: 'awr_web_session=admin-cookie' });
    assert.equal(outcome.json.ok, true);
    assert.equal(outcome.json.data.outcome, 'committed');

    // Non-admin member receives Forbidden; missing cookie receives Unauthenticated.
    const forbidden = await postJson(bridge.base, '/api/team/access/inspect', {
      project: 'alpha',
      protocol_version: 1,
    }, { cookie: 'awr_web_session=member-cookie' });
    assert.equal(forbidden.json.ok, false);
    assert.equal(forbidden.json.error.code, 'Forbidden');

    const unauth = await postJson(bridge.base, '/api/team/access/inspect', {
      project: 'alpha',
      protocol_version: 1,
    });
    assert.equal(unauth.json.ok, false);
    assert.equal(unauth.json.error.code, 'Unauthenticated');

    assert.deepEqual(
      calls.map((c) => c.path),
      [
        '/v1/web/projects/alpha/access/inspect',
        '/v1/web/projects/alpha/access/preview',
        '/v1/web/projects/alpha/access/apply',
        '/v1/web/projects/alpha/access/outcome',
        '/v1/web/projects/alpha/access/inspect',
        '/v1/web/projects/alpha/access/inspect',
      ],
    );
    for (const call of calls) {
      assert.equal(call.webHeader, '1');
      assert.equal(call.method, 'POST');
      assert.equal(Object.hasOwn(call.body, 'project'), false, 'project wrapper key must not leak to upstream');
    }
    assert.equal(calls[0].cookie, 'awr_web_session=admin-cookie');
    assert.equal(calls[4].cookie, 'awr_web_session=member-cookie');
    assert.equal(calls[5].cookie, null);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('access bridge rejects raw bearer tokens and forged authority fields before contacting upstream', async () => {
  const calls = [];
  const upstream = await startMockUpstream((req, res) => {
    calls.push(req.url);
    res.writeHead(200, { 'content-type': 'application/json' });
    res.end('{}');
  });
  const bridge = await startBridgeHttp({ teamUrl: upstream.base, demo: false });

  try {
    const rawSecretInPlan = await postJson(bridge.base, '/api/team/access/preview', {
      project: 'alpha',
      protocol_version: 1,
      plan: samplePlan({
        subject: { id: 'dave', kind: 'human', display_name: RAW_BEARER },
      }),
    }, { cookie: 'awr_web_session=admin-cookie' });
    assert.equal(rawSecretInPlan.json.ok, false);
    assert.equal(rawSecretInPlan.json.error.code, 'InvalidInput');

    const bearerKeyInPlan = await postJson(bridge.base, '/api/team/access/preview', {
      project: 'alpha',
      protocol_version: 1,
      plan: samplePlan({
        credential: { id: 'inv_dave_1', secret_hash: SAMPLE_HASH, bearer: RAW_BEARER, expires_at_unix_ms: null },
      }),
    }, { cookie: 'awr_web_session=admin-cookie' });
    assert.equal(bearerKeyInPlan.json.ok, false);
    assert.equal(bearerKeyInPlan.json.error.code, 'InvalidInput');

    const forgedTenant = await postJson(bridge.base, '/api/team/access/inspect', {
      project: 'alpha',
      protocol_version: 1,
      tenant_id: 'other-tenant',
    }, { cookie: 'awr_web_session=admin-cookie' });
    assert.equal(forgedTenant.json.ok, false);
    assert.equal(forgedTenant.json.error.code, 'InvalidInput');

    const badApplyDigest = await postJson(bridge.base, '/api/team/access/apply', {
      project: 'alpha',
      protocol_version: 1,
      request_id: 'req-1',
      expected_state: 'not-a-sha256',
      expected_plan: SAMPLE_PLAN_DIGEST,
      plan: samplePlan(),
    }, { cookie: 'awr_web_session=admin-cookie' });
    assert.equal(badApplyDigest.json.ok, false);
    assert.equal(badApplyDigest.json.error.code, 'InvalidInput');

    assert.equal(calls.length, 0, 'invalid or secret-bearing requests must never reach upstream');
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('demo mode returns honest demo: true non-persistent responses and redacts secret_hash', async () => {
  const bridge = await startBridgeHttp({ demo: true });
  try {
    const plan = samplePlan({
      credential: {
        id: 'inv_dave_demo',
        secret_hash: `sha256:${crypto.createHash('sha256').update(`awr-team-credential-v1:${RAW_BEARER}`).digest('hex')}`,
        expires_at_unix_ms: null,
      },
    });

    const inspect = await postJson(bridge.base, '/api/team/access/inspect', {
      project: 'demo',
      protocol_version: 1,
    });
    assert.equal(inspect.json.ok, true);
    assert.equal(inspect.json.demo, true);
    assert.equal(inspect.json.persisted, false);
    assert.ok(Array.isArray(inspect.json.data.workstreams) && inspect.json.data.workstreams.length > 0);

    const preview = await postJson(bridge.base, '/api/team/access/preview', {
      project: 'demo',
      protocol_version: 1,
      plan,
    });
    assert.equal(preview.json.ok, true);
    assert.equal(preview.json.demo, true);
    assert.equal(preview.json.persisted, false);
    assert.equal(preview.json.data.applied, false);
    assert.match(preview.json.data.state_digest, /^[0-9a-f]{64}$/);
    assert.match(preview.json.data.plan_digest, /^[0-9a-f]{64}$/);
    assert.equal(preview.json.data.desired.credential.secret_hash, undefined);

    const conflictApply = await postJson(bridge.base, '/api/team/access/apply', {
      project: 'demo',
      protocol_version: 1,
      request_id: 'req-demo-1',
      expected_state: '0'.repeat(64),
      expected_plan: preview.json.data.plan_digest,
      plan,
    });
    assert.equal(conflictApply.json.ok, false);
    assert.equal(conflictApply.json.error.code, 'PreconditionsChanged');

    const apply = await postJson(bridge.base, '/api/team/access/apply', {
      project: 'demo',
      protocol_version: 1,
      request_id: 'req-demo-1',
      expected_state: preview.json.data.state_digest,
      expected_plan: preview.json.data.plan_digest,
      plan,
    });
    assert.equal(apply.json.ok, true);
    assert.equal(apply.json.demo, true);
    assert.equal(apply.json.persisted, false);
    assert.equal(apply.json.data.receipt.state_basis, 'demo_simulation_only');
    assert.equal(apply.json.data.receipt.desired.credential.secret_hash, undefined);

    const outcome = await postJson(bridge.base, '/api/team/access/outcome', {
      project: 'demo',
      protocol_version: 1,
      request_id: 'req-demo-1',
    });
    assert.equal(outcome.json.ok, true);
    assert.equal(outcome.json.demo, true);
    assert.equal(outcome.json.persisted, false);
    assert.equal(outcome.json.data.outcome, 'unknown');
  } finally {
    await bridge.close();
  }
});

test('non-live non-demo bridge returns DemoDisabled for /api/team/access/*', async () => {
  const bridge = await startBridgeHttp({ demo: false });
  try {
    const inspect = await postJson(bridge.base, '/api/team/access/inspect', {
      project: 'demo',
      protocol_version: 1,
    });
    assert.equal(inspect.json.ok, false);
    assert.equal(inspect.json.error.code, 'DemoDisabled');
  } finally {
    await bridge.close();
  }
});
