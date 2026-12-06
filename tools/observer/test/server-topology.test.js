'use strict';

const assert = require('node:assert/strict');
const { spawn } = require('node:child_process');
const http = require('node:http');
const path = require('node:path');
const { after, before, test } = require('node:test');

const { parseArgs } = require('../server.js');

const SERVER_SCRIPT = path.resolve(__dirname, '../server.js');

let mockUpstream;
let mockUpstreamPort;
let upstreamHits = [];
let observerProc;
let observerPort;
let observerBase;

function rawHttpRequest({ port, method = 'GET', path: reqPath, headers = {}, body = null }) {
  return new Promise((resolve, reject) => {
    const req = http.request(
      {
        hostname: '127.0.0.1',
        port,
        method,
        path: reqPath,
        headers,
      },
      (res) => {
        const chunks = [];
        res.on('data', (chunk) => chunks.push(chunk));
        res.on('end', () => {
          resolve({
            status: res.statusCode,
            headers: res.headers,
            text: Buffer.concat(chunks).toString('utf8'),
          });
        });
      },
    );
    req.on('error', reject);
    if (body !== null) req.write(body);
    req.end();
  });
}

function startMockUpstream() {
  return new Promise((resolve, reject) => {
    const server = http.createServer((req, res) => {
      const chunks = [];
      req.on('data', (chunk) => chunks.push(chunk));
      req.on('end', () => {
        const rawBody = Buffer.concat(chunks).toString('utf8');
        upstreamHits.push({
          method: req.method,
          url: req.url,
          headers: { ...req.headers },
          body: rawBody,
        });

        if (req.method === 'POST' && req.url === '/v1/web/login') {
          res.writeHead(200, {
            'content-type': 'application/json',
            'set-cookie': 'awr_web_session=sess_topology_1; HttpOnly; Path=/v1/web; SameSite=Strict',
          });
          res.end(JSON.stringify({ ok: true, projects: ['demo'] }));
          return;
        }

        if (req.method === 'GET' && req.url === '/v1/web/session') {
          if (!String(req.headers.cookie || '').includes('awr_web_session=sess_topology_1')) {
            res.writeHead(401, { 'content-type': 'application/json' });
            res.end(JSON.stringify({ code: 'Unauthenticated', message: 'no web session' }));
            return;
          }
          res.writeHead(200, { 'content-type': 'application/json' });
          res.end(JSON.stringify({
            ok: true,
            session_id: 'sess_topology_1',
            expires_at_ms: Date.now() + 3600000,
            projects: ['demo'],
          }));
          return;
        }

        if (req.method === 'GET' && req.url === '/v1/web/projects') {
          if (!String(req.headers.cookie || '').includes('awr_web_session=sess_topology_1')) {
            res.writeHead(401, { 'content-type': 'application/json' });
            res.end(JSON.stringify({ code: 'Unauthorized', message: 'session required' }));
            return;
          }
          res.writeHead(200, { 'content-type': 'application/json' });
          res.end(JSON.stringify({
            ok: true,
            projects: [
              { key: 'demo', title: 'Demo Project', role: 'member' },
            ],
          }));
          return;
        }

        if (req.url && req.url.startsWith('/v1/projects/demo/mcp')) {
          if (req.headers.accept === 'text/event-stream') {
            res.writeHead(200, {
              'content-type': 'text/event-stream; charset=utf-8',
              'cache-control': 'no-store',
              'x-upstream-host': String(req.headers.host || ''),
              'x-upstream-auth': String(req.headers.authorization || ''),
            });
            res.write('event: message\ndata: {"chunk":1}\n\n');
            setTimeout(() => {
              res.write('event: message\ndata: {"chunk":2}\n\n');
              res.end();
            }, 25);
            return;
          }
          res.writeHead(200, {
            'content-type': 'application/json',
            'cache-control': 'no-store',
            'mcp-session-id': 'mcp-sess-42',
            'set-cookie': 'unexpected_cookie=drop_me; Path=/',
          });
          res.end(JSON.stringify({
            jsonrpc: '2.0',
            id: 1,
            result: {
              url: req.url,
              host: req.headers.host || null,
              authorization: req.headers.authorization || null,
              cookie: req.headers.cookie || null,
              echoBody: rawBody,
            },
          }));
          return;
        }

        if (req.method === 'GET' && req.url === '/.well-known/oauth-authorization-server') {
          res.writeHead(200, {
            'content-type': 'application/json',
            'cache-control': 'no-store',
            'x-discovery-host': String(req.headers.host || ''),
          });
          res.end(JSON.stringify({
            issuer: 'https://team.example',
            authorization_endpoint: 'https://team.example/oauth/authorize',
            token_endpoint: 'https://team.example/oauth/token',
            seen_cookie: req.headers.cookie || null,
          }));
          return;
        }

        if (req.method === 'POST' && req.url === '/oauth/consent') {
          res.writeHead(200, {
            'content-type': 'application/json',
            'set-cookie': '__Host-awr_mcp_consent=rotated; HttpOnly; Path=/oauth; SameSite=Lax',
          });
          res.end(JSON.stringify({
            seen_host: req.headers.host || null,
            seen_cookie: req.headers.cookie || null,
            seen_origin: req.headers.origin || null,
          }));
          return;
        }

        if (req.method === 'POST' && req.url === '/webhooks/github') {
          res.writeHead(202, { 'content-type': 'application/json' });
          res.end(JSON.stringify({
            accepted: true,
            signature: req.headers['x-hub-signature-256'] || null,
            cookie: req.headers.cookie || null,
            body: rawBody,
          }));
          return;
        }

        res.writeHead(404, { 'content-type': 'application/json' });
        res.end(JSON.stringify({ code: 'NotFound', path: req.url }));
      });
    });
    server.once('error', reject);
    server.listen(0, '127.0.0.1', () => resolve(server));
  });
}

function spawnObserver(upstreamUrl) {
  return new Promise((resolve, reject) => {
    const child = spawn(
      process.execPath,
      [
        SERVER_SCRIPT,
        '--port',
        '0',
        '--host',
        '127.0.0.1',
        '--allowed-host',
        'team.example',
        '--team-url',
        upstreamUrl,
        '--proxy-team-api',
      ],
      {
        cwd: path.resolve(__dirname, '..'),
        env: { ...process.env, AWR_OBSERVER_ALLOWED_HOSTS: '' },
        stdio: ['ignore', 'pipe', 'pipe'],
      },
    );
    let stdout = '';
    let stderr = '';
    let settled = false;
    const timer = setTimeout(() => {
      if (!settled) {
        settled = true;
        child.kill('SIGTERM');
        reject(new Error(`Timed out waiting for Observer startup.\nstdout:\n${stdout}\nstderr:\n${stderr}`));
      }
    }, 10000);

    child.stdout.on('data', (chunk) => {
      stdout += chunk.toString('utf8');
      const match = stdout.match(/URL\s+http:\/\/127\.0\.0\.1:(\d+)/);
      if (match && !settled) {
        settled = true;
        clearTimeout(timer);
        resolve({ child, port: Number(match[1]) });
      }
    });
    child.stderr.on('data', (chunk) => {
      stderr += chunk.toString('utf8');
    });
    child.once('exit', (code) => {
      if (!settled) {
        settled = true;
        clearTimeout(timer);
        reject(new Error(`Observer exited early with code ${code}.\nstdout:\n${stdout}\nstderr:\n${stderr}`));
      }
    });
  });
}

before(async () => {
  mockUpstream = await startMockUpstream();
  mockUpstreamPort = mockUpstream.address().port;
  const started = await spawnObserver(`http://127.0.0.1:${mockUpstreamPort}`);
  observerProc = started.child;
  observerPort = started.port;
  observerBase = `http://127.0.0.1:${observerPort}`;
});

after(async () => {
  if (observerProc && observerProc.exitCode === null) {
    await new Promise((resolve) => {
      observerProc.once('exit', resolve);
      observerProc.kill('SIGTERM');
    });
  }
  if (mockUpstream && mockUpstream.listening) {
    await new Promise((resolve) => {
      mockUpstream.close(resolve);
      mockUpstream.closeAllConnections();
    });
  }
});

test('parseArgs keeps strict loopback defaults and validates opt-in topology flags', () => {
  const defaults = parseArgs([], {});
  assert.equal(defaults.host, '127.0.0.1');
  assert.equal(defaults.port, 7390);
  assert.deepEqual(defaults.allowedHosts, []);
  assert.equal(defaults.proxyTeamApi, false);

  const configured = parseArgs(
    [
      '--host', '0.0.0.0',
      '--port', '8080',
      '--allowed-host', 'Team.Example',
      '--allowed-host', 'team.example:8443',
      '--team-url', 'http://awr-server:9908',
      '--proxy-team-api',
    ],
    {
      AWR_OBSERVER_ALLOWED_HOSTS: '127.0.0.1:8080, localhost:8080',
      AWR_OBSERVER_TEAM_PUBLIC_URL: 'https://team.example',
    },
  );
  assert.equal(configured.host, '0.0.0.0');
  assert.equal(configured.port, 8080);
  assert.equal(configured.proxyTeamApi, true);
  assert.equal(configured.teamPublicUrl, 'https://team.example');
  assert.deepEqual(configured.allowedHosts, [
    '127.0.0.1:8080',
    'localhost:8080',
    'team.example',
    'team.example:8443',
  ]);

  assert.throws(() => parseArgs(['--proxy-team-api'], {}), /--proxy-team-api requires --team-url/);
  assert.throws(() => parseArgs(['--allowed-host', '*.example'], {}), /Invalid allowed host/);
  assert.throws(() => parseArgs(['--allowed-host', 'https://team.example'], {}), /Invalid allowed host/);
});

test('single-port topology serves Observer HTML at /', async () => {
  const res = await fetch(`${observerBase}/`);
  assert.equal(res.status, 200);
  assert.match(res.headers.get('content-type') || '', /text\/html/);
  assert.equal(res.headers.get('cache-control'), 'no-store');
  assert.match(await res.text(), /<div id="root"><\/div>/);
});

test('/api/team/login and /api/team/projects work through team-bridge.js (not 404)', async () => {
  const loginRes = await fetch(`${observerBase}/api/team/login`, {
    method: 'POST',
    headers: {
      'content-type': 'application/json',
      'x-awr-observer': '1',
      origin: observerBase,
      'sec-fetch-site': 'same-origin',
    },
    body: JSON.stringify({ bearer: 'awr1.demo.0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef' }),
  });
  assert.equal(loginRes.status, 200);
  const setCookie = loginRes.headers.get('set-cookie') || '';
  assert.match(setCookie, /awr_web_session=sess_topology_1/);
  assert.match(setCookie, /Path=\/api\/team/i);

  const projectsRes = await fetch(`${observerBase}/api/team/projects`, {
    headers: {
      cookie: 'awr_web_session=sess_topology_1',
      origin: observerBase,
      'sec-fetch-site': 'same-origin',
    },
  });
  assert.equal(projectsRes.status, 200);
  const payload = await projectsRes.json();
  assert.equal(payload.ok, true);
  assert.equal(payload.projects[0].key, 'demo');

  const hit = upstreamHits.findLast((h) => h.url === '/v1/web/projects');
  assert.ok(hit, 'team-bridge forwarded /api/team/projects to /v1/web/projects');
  assert.equal(hit.headers['x-awr-web'], '1');
  assert.equal(hit.headers.origin, observerBase);
});

test('/v1/projects/demo/mcp forwards Authorization, Host, query string, body and streams SSE without CORS or cookie leakage', async () => {
  const mcpBody = JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/list' });
  const res = await rawHttpRequest({
    port: observerPort,
    method: 'POST',
    path: '/v1/projects/demo/mcp?catalog=compact',
    headers: {
      host: 'team.example',
      authorization: 'Bearer awr1.agent.deadbeef',
      'content-type': 'application/json',
      'content-length': Buffer.byteLength(mcpBody),
      cookie: 'awr_web_session=sess_topology_1',
    },
    body: mcpBody,
  });

  assert.equal(res.status, 200);
  assert.equal(res.headers['mcp-session-id'], 'mcp-sess-42');
  assert.equal(res.headers['access-control-allow-origin'], undefined);
  assert.equal(res.headers['set-cookie'], undefined);

  const parsed = JSON.parse(res.text);
  assert.equal(parsed.result.url, '/v1/projects/demo/mcp?catalog=compact');
  assert.equal(parsed.result.host, 'team.example');
  assert.equal(parsed.result.authorization, 'Bearer awr1.agent.deadbeef');
  assert.equal(parsed.result.cookie, null, 'Observer browser session cookie must never leak to MCP');
  assert.equal(parsed.result.echoBody, mcpBody);

  // Streaming SSE response passthrough
  const sseRes = await rawHttpRequest({
    port: observerPort,
    method: 'GET',
    path: '/v1/projects/demo/mcp',
    headers: {
      host: `127.0.0.1:${observerPort}`,
      authorization: 'Bearer awr1.agent.stream',
      accept: 'text/event-stream',
    },
  });
  assert.equal(sseRes.status, 200);
  assert.match(sseRes.headers['content-type'] || '', /text\/event-stream/);
  assert.equal(sseRes.headers['x-upstream-auth'], 'Bearer awr1.agent.stream');
  assert.equal(sseRes.headers['x-upstream-host'], `127.0.0.1:${observerPort}`);
  assert.match(sseRes.text, /\{"chunk":1\}/);
  assert.match(sseRes.text, /\{"chunk":2\}/);
});

test('/.well-known/*, /oauth/*, and /webhooks/* forward cleanly with strict cookie isolation', async () => {
  const discovery = await rawHttpRequest({
    port: observerPort,
    method: 'GET',
    path: '/.well-known/oauth-authorization-server',
    headers: {
      host: 'team.example',
      cookie: 'awr_web_session=sess_topology_1',
    },
  });
  assert.equal(discovery.status, 200);
  assert.equal(discovery.headers['x-discovery-host'], 'team.example');
  assert.equal(discovery.headers['access-control-allow-origin'], undefined);
  const discoveryJson = JSON.parse(discovery.text);
  assert.equal(discoveryJson.issuer, 'https://team.example');
  assert.equal(discoveryJson.seen_cookie, null);

  const oauthConsent = await rawHttpRequest({
    port: observerPort,
    method: 'POST',
    path: '/oauth/consent',
    headers: {
      host: 'team.example',
      origin: 'https://team.example',
      'content-type': 'application/x-www-form-urlencoded',
      cookie: 'awr_web_session=sess_topology_1; __Host-awr_mcp_consent=csrf_tok',
    },
    body: 'action=allow',
  });
  assert.equal(oauthConsent.status, 200);
  const consentJson = JSON.parse(oauthConsent.text);
  assert.equal(consentJson.seen_host, 'team.example');
  assert.equal(consentJson.seen_origin, 'https://team.example');
  assert.equal(consentJson.seen_cookie, '__Host-awr_mcp_consent=csrf_tok');
  assert.match(String(oauthConsent.headers['set-cookie'] || ''), /__Host-awr_mcp_consent=rotated/);

  const webhookBody = JSON.stringify({ action: 'opened' });
  const webhook = await rawHttpRequest({
    port: observerPort,
    method: 'POST',
    path: '/webhooks/github',
    headers: {
      host: 'team.example',
      'content-type': 'application/json',
      'content-length': Buffer.byteLength(webhookBody),
      'x-hub-signature-256': 'sha256=abc123',
      cookie: 'awr_web_session=sess_topology_1',
    },
    body: webhookBody,
  });
  assert.equal(webhook.status, 202);
  const webhookJson = JSON.parse(webhook.text);
  assert.equal(webhookJson.signature, 'sha256=abc123');
  assert.equal(webhookJson.cookie, null);
  assert.equal(webhookJson.body, webhookBody);
});

test('Host/Origin/Sec-Fetch-Site guards stay strict and /v1/web/* is never exposed via raw proxy', async () => {
  const hitsBefore = upstreamHits.length;

  const badHostApi = await rawHttpRequest({
    port: observerPort,
    method: 'GET',
    path: '/api/team/projects',
    headers: { host: 'attacker.example' },
  });
  assert.equal(badHostApi.status, 403);
  assert.equal(JSON.parse(badHostApi.text).error.code, 'ForbiddenHost');

  const badHostProxy = await rawHttpRequest({
    port: observerPort,
    method: 'POST',
    path: '/v1/projects/demo/mcp',
    headers: { host: 'attacker.example', authorization: 'Bearer awr1.a.b' },
    body: '{}',
  });
  assert.equal(badHostProxy.status, 403);
  assert.equal(JSON.parse(badHostProxy.text).error.code, 'ForbiddenHost');

  const badOriginApi = await rawHttpRequest({
    port: observerPort,
    method: 'GET',
    path: '/api/team/projects',
    headers: { host: 'team.example', origin: 'https://attacker.example' },
  });
  assert.equal(badOriginApi.status, 403);
  assert.equal(JSON.parse(badOriginApi.text).error.code, 'ForbiddenOrigin');

  const badSiteApi = await rawHttpRequest({
    port: observerPort,
    method: 'GET',
    path: '/api/team/projects',
    headers: { host: 'team.example', origin: 'https://team.example', 'sec-fetch-site': 'cross-site' },
  });
  assert.equal(badSiteApi.status, 403);
  assert.equal(JSON.parse(badSiteApi.text).error.code, 'ForbiddenSite');

  const blockedWebDirect = await rawHttpRequest({
    port: observerPort,
    method: 'POST',
    path: '/v1/web/login',
    headers: { host: `127.0.0.1:${observerPort}` },
    body: '{}',
  });
  assert.equal(blockedWebDirect.status, 404);
  assert.equal(JSON.parse(blockedWebDirect.text).error.code, 'NoRoute');

  const blockedTraversal = await rawHttpRequest({
    port: observerPort,
    method: 'POST',
    path: '/v1/projects/%2e%2e/web/login',
    headers: { host: `127.0.0.1:${observerPort}` },
    body: '{}',
  });
  assert.equal(blockedTraversal.status, 400);
  assert.equal(JSON.parse(blockedTraversal.text).error.code, 'BadRequestTarget');

  assert.equal(upstreamHits.length, hitsBefore, 'rejected requests must never reach upstream awr-server');

  // Allowlisted public host + matching Origin passes /api/team/* guard cleanly
  const allowedPublicApi = await rawHttpRequest({
    port: observerPort,
    method: 'GET',
    path: '/api/team/projects',
    headers: {
      host: 'team.example',
      origin: 'https://team.example',
      'sec-fetch-site': 'same-origin',
      cookie: 'awr_web_session=sess_topology_1',
    },
  });
  assert.equal(allowedPublicApi.status, 200);
  assert.equal(JSON.parse(allowedPublicApi.text).ok, true);
});
