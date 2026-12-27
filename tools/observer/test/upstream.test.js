'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const http = require('node:http');
const https = require('node:https');
const { createTeamBridge } = require('../server/team-bridge');
const { createGithubObserver } = require('../server/team-progress');
const upstream = require('../server/upstream');

async function listen(t, handler) {
  const server = http.createServer(handler);
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => new Promise((resolve) => {
    server.close(resolve);
    server.closeAllConnections();
  }));
  return 'http://127.0.0.1:' + server.address().port;
}

function bridgeAt(baseUrl, { bound = false, readTimeoutMs = 2000 } = {}) {
  const bridge = createTeamBridge({ teamUrl: baseUrl, port: 0, readTimeoutMs });
  if (bound) {
    bridge.TEAM.teamBinding = { baseUrl, projectKey: 'demo', token: 'test-only' };
  }
  return (route, body) => bridge.routes['POST /api/team/' + route](null,
    { project: 'demo', ...body }, { headers: { cookie: 'awr_web_session=test-session' } }, { setHeader() {} });
}

const query = { protocol_version: 1, op: 'capabilities' };
const capabilities = JSON.stringify({
  protocol_version: 1, protocol: 'awr-team-workstream',
  identity: { actor_id: 'reader', client_id: 'local' },
});

test('a TCP reset or an incomplete response fails one browser read and the next read recovers', async (t) => {
  const calls = [];
  const base = await listen(t, (req, res) => {
    calls.push(req.headers.cookie);
    req.resume();
    if (calls.length === 1) return req.socket.resetAndDestroy();
    // Even syntactically valid JSON is untrusted if its framing was truncated.
    if (calls.length === 2) res.setHeader('content-length', Buffer.byteLength(capabilities) + 1);
    res.end(capabilities);
  });
  const call = bridgeAt(base);
  for (let i = 1; i <= 2; i++) {
    const failed = await call('read', { query });
    assert.equal(failed.error.code, 'BadGateway');
    assert.equal(failed.result, undefined);
    assert.equal(calls.length, i);
  }
  assert.equal((await call('read', { query })).ok, true);
  assert.deepEqual(calls, Array(3).fill('awr_web_session=test-session'));
});

test('bound reads retry an interrupted body once and keep the original authorization', async (t) => {
  const calls = [];
  const base = await listen(t, (req, res) => {
    calls.push([req.headers.authorization, req.headers.cookie]);
    req.resume();
    if (calls.length !== 2) res.setHeader('content-length', Buffer.byteLength(capabilities) + 1);
    res.end(capabilities);
  });
  const call = bridgeAt(base, { bound: true });
  assert.equal((await call('read', { query })).ok, true);
  assert.equal(calls.length, 2);
  assert.equal((await call('read', { query })).error.code, 'BadGateway');
  assert.deepEqual(calls, Array(4).fill(['Bearer test-only', undefined]));
});

test('a lost write receipt or 503 never replays access/apply', async (t) => {
  const writes = [];
  const base = await listen(t, async (req, res) => {
    let data = '';
    req.setEncoding('utf8');
    for await (const chunk of req) data += chunk;
    if (req.url === '/v1/projects/demo/query') return res.end(capabilities);
    writes.push([req.url, JSON.parse(data).request_id]);
    if (writes.length === 1) return req.socket.resetAndDestroy();
    res.writeHead(503).end(JSON.stringify({ code: 'Unavailable' }));
  });
  const call = bridgeAt(base, { bound: true });
  const apply = (id) => call('access/apply', {
    protocol_version: 1, request_id: id, expected_state: '1'.repeat(64), expected_plan: '2'.repeat(64),
    plan: { role: 'developer' },
  });
  assert.equal((await apply('lost')).error.code, 'BadGateway');
  assert.equal((await apply('busy')).error.code, 'Unavailable');
  assert.deepEqual(writes, [
    ['/v1/projects/demo/access/apply', 'lost'], ['/v1/projects/demo/access/apply', 'busy'],
  ]);
});

test('a slow project write can finish after the observation read deadline without a retry', async (t) => {
  const requests = [];
  const base = await listen(t, (req, res) => {
    requests.push(req.url);
    req.resume();
    setTimeout(() => res.end(JSON.stringify({ ok: true, project: { key: 'books' } })), 60);
  });
  const bridge = createTeamBridge({ teamUrl: base, port: 0, readTimeoutMs: 10 });
  const result = await bridge.routes['POST /api/team/projects/create'](null,
    { key: 'books', title: 'Books' }, { headers: { cookie: 'awr_web_session=test-session' } }, { setHeader() {} });
  assert.equal(result.project.key, 'books');
  assert.deepEqual(requests, ['/v1/web/projects']);
});

test('abort works before dispatch and while receiving the body, closing the socket', { timeout: 5000 }, async (t) => {
  const closed = Promise.withResolvers();
  let calls = 0;
  const base = await listen(t, (req, res) => {
    calls++;
    res.once('close', closed.resolve);
    res.writeHead(200).write('{"protocol_version":');
  });
  await assert.rejects(upstream.request(base, { signal: AbortSignal.abort() }), { name: 'AbortError' });
  assert.equal(calls, 0);
  const timedOut = await bridgeAt(base, { bound: true, readTimeoutMs: 250 })('read', { query });
  assert.equal(timedOut.error.code, 'ReadTimeout');
  await closed.promise;
  assert.equal(calls, 1);
});

test('only manual redirect handling exposes Location and separate cookies, never forwarding the request', async (t) => {
  const cookies = ['a=one; Expires=Wed, 21 Oct 2037 07:28:00 GMT', 'b=two; HttpOnly'];
  const paths = [];
  const base = await listen(t, (req, res) => {
    paths.push(req.url);
    req.resume();
    res.writeHead(307, { location: '/destination', 'set-cookie': cookies }).end();
  });
  const signal = AbortSignal.timeout(2000);
  await assert.rejects(upstream.request(base, { method: 'POST', body: '{}', signal }), upstream.RejectedResponse);
  const manual = await upstream.request(base, { redirect: 'manual', signal });
  assert.equal(manual.status, 307);
  assert.equal(manual.headers.get('location'), '/destination');
  assert.deepEqual(manual.headers.getSetCookie(), cookies);
  assert.deepEqual(paths, ['/', '/']);
});

test('bodyless responses ignore representation length, oversized bodies are rejected before parsing', async (t) => {
  let readAttempts = 0;
  const base = await listen(t, (req, res) => {
    if (req.url === '/v1/projects/demo/query') readAttempts++;
    req.resume();
    if (req.url === '/chunks') {
      res.write(Buffer.alloc(16 * 1024 * 1024));
      return res.end('!');
    }
    res.writeHead(req.url === '/unchanged' ? 304 : 200, { 'content-length': 20000000 }).end();
  });
  const signal = AbortSignal.timeout(5000);
  const unchanged = await upstream.request(base + '/unchanged', { signal });
  assert.equal(unchanged.status, 304);
  assert.equal(unchanged.body, null);
  assert.equal((await upstream.request(base, { method: 'HEAD', signal })).body, null);
  await assert.rejects(upstream.request(base, { signal }), upstream.ResponseTooLarge);
  await assert.rejects(upstream.request(base + '/chunks', { signal }), upstream.ResponseTooLarge);
  const oversized = await bridgeAt(base, { bound: true })('read', { query });
  assert.equal(oversized.error.code, 'ResponseTooLarge');
  assert.equal(readAttempts, 1);
});

test('public observations use native HTTPS with normal certificate checks and no Team credentials', async (t) => {
  t.mock.method(globalThis, 'fetch', () => { throw new Error('Unexpected fetch'); });
  const client = t.mock.method(https, 'request', () => { throw new Error('Offline'); });
  const observed = await createGithubObserver()({
    owner: 'example', repo: 'repo', number: 1, url: 'https://github.com/example/repo/pull/1',
  });
  assert.equal(observed.unavailable, true);
  assert.equal(client.mock.callCount(), 1);
  const [target, options] = client.mock.calls[0].arguments;
  assert.equal(target.href, 'https://api.github.com/repos/example/repo/pulls/1');
  assert.notEqual(options.rejectUnauthorized, false);
  assert.ok(options.signal instanceof AbortSignal);
  assert.equal(options.headers.authorization, undefined);
  assert.equal(options.headers.cookie, undefined);
});
