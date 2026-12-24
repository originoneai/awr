#!/usr/bin/env node
/**
 * AWR Observer: observation workspace server.
 *
 * Serves the built React app (dist/) and mounts every Team bridge route from
 * the Observer-owned server/team-bridge.js — the bridge is the single read
 * adapter plus the login/connect/revoke entries; this process adds nothing
 * business-shaped of its own.
 *
 * Loopback binding alone is insufficient: any browser page can request
 * 127.0.0.1. The /api/* routes enforce the same request-origin boundary as
 * the workspace (Host allowlist, Origin/Sec-Fetch-Site checks, a custom
 * header on mutations).
 *
 * Usage:
 *   node server.js [--port 7390] [--host 127.0.0.1] [--allowed-host <host[:port]>]
 *                  [--demo] [--team-url <url>] [--proxy-team-api] [--team-fixture-dir <dir>]
 *
 * Demo mode (fixture data, no live upstream) is the default unless --team-url
 * is given. Build the app first: npx vite build.
 */

'use strict';

const http = require('http');
const https = require('https');
const fs = require('fs');
const path = require('path');
const crypto = require('crypto');
const { diagnosticRecord } = require('./server/diagnostics');

const PROXY_TEAM_API_PREFIXES = ['/v1/', '/oauth/', '/.well-known/', '/webhooks/'];
const HOP_BY_HOP_HEADERS = new Set([
  'connection',
  'keep-alive',
  'proxy-authenticate',
  'proxy-authorization',
  'te',
  'trailers',
  'transfer-encoding',
  'upgrade',
]);

function parseAllowedHostList(value) {
  const hosts = [];
  for (const part of String(value || '').split(',')) {
    const host = part.trim().toLowerCase();
    if (!host) continue;
    if (
      host.length > 255 ||
      /[\s/*@\\]/.test(host) ||
      /[\x00-\x1f\x7f]/.test(host) ||
      host.includes('://')
    ) {
      throw new Error(`Invalid allowed host authority: ${part.trim()}`);
    }
    hosts.push(host);
  }
  return hosts;
}

function parseBindHost(value) {
  const host = String(value || '').trim();
  if (!host || host.length > 255 || /[\s/\\]/.test(host) || /[\x00-\x1f\x7f]/.test(host)) {
    throw new Error(`Invalid bind host: ${value}`);
  }
  return host;
}

function parseBoolEnv(value) {
  const normalized = String(value || '').trim().toLowerCase();
  return normalized === '1' || normalized === 'true' || normalized === 'yes';
}

// Arguments

function parseArgs(argv, env = process.env) {
  const envPort = env.AWR_OBSERVER_PORT !== undefined && env.AWR_OBSERVER_PORT !== ''
    ? Number(env.AWR_OBSERVER_PORT)
    : null;
  const out = {
    port: Number.isInteger(envPort) && envPort >= 0 && envPort <= 65535 ? envPort : 7390,
    host: parseBindHost(env.AWR_OBSERVER_HOST || '127.0.0.1'),
    allowedHosts: parseAllowedHostList(env.AWR_OBSERVER_ALLOWED_HOSTS),
    proxyTeamApi: parseBoolEnv(env.AWR_OBSERVER_PROXY_TEAM_API),
    demo: null, // resolved after parsing: on unless --team-url
    teamUrl: null,
    teamPublicUrl: env.AWR_OBSERVER_TEAM_PUBLIC_URL || null,
    teamBinding: null,
    teamTokenFile: null,
    teamFixtureDir: null,
    demoVariant: env.AWR_OBSERVER_DEMO_VARIANT || 'full',
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === '--port') {
      const n = Number(argv[++i]);
      if (Number.isInteger(n) && n >= 0 && n <= 65535) out.port = n;
    }
    else if (a === '--host') out.host = parseBindHost(argv[++i] || '');
    else if (a === '--allowed-host') {
      const raw = argv[++i];
      const parsed = parseAllowedHostList(raw || '');
      if (parsed.length === 0) throw new Error('--allowed-host requires a host authority');
      out.allowedHosts.push(...parsed);
    }
    else if (a === '--proxy-team-api') out.proxyTeamApi = true;
    else if (a === '--demo') out.demo = true;
    else if (a === '--demo-variant') out.demoVariant = argv[++i] || 'full';
    else if (a === '--team-url') out.teamUrl = argv[++i] || null;
    else if (a === '--team-public-url') out.teamPublicUrl = argv[++i] || null;
    else if (a === '--team-binding') out.teamBinding = path.resolve(argv[++i] || '.awr/team-binding.json');
    else if (a === '--team-token-file') out.teamTokenFile = path.resolve(argv[++i] || '');
    else if (a === '--team-fixture-dir') out.teamFixtureDir = path.resolve(argv[++i] || '.');
    else if (a === '--help' || a === '-h') {
      console.log([
        'Usage: node server.js [options]',
        '',
        '  --port <port>              Listening port (default: 7390; 0 picks a free port)',
        '  --host <addr>              Bind address (default: 127.0.0.1; env: AWR_OBSERVER_HOST)',
        '  --allowed-host <host>      Additional allowed Host authority, repeatable or comma-separated',
        '                             (env: AWR_OBSERVER_ALLOWED_HOSTS)',
        '  --proxy-team-api           Forward /v1/* (excluding /v1/web/*), /oauth/*, /.well-known/*,',
        '                             and /webhooks/* to --team-url for single-port Team deployments',
        '                             (env: AWR_OBSERVER_PROXY_TEAM_API=1)',
        '  --demo                     Serve fixture data (default when --team-url is absent)',
        '  --demo-variant <name>      full, empty, single, restricted, partial or canonical',
        '  --team-url <url>           Proxy Team Web to awr-server /v1/web entry',
        '  --team-public-url <url>    Public Team service base URL for member MCP setup',
        '                             (env: AWR_OBSERVER_TEAM_PUBLIC_URL)',
        '  --team-fixture-dir <dir>   Use on-disk team-web-loop fixtures (demo/tests)',
      ].join('\n'));
      process.exit(0);
    }
  }
  out.allowedHosts = [...new Set(out.allowedHosts)];
  if (out.demo == null) out.demo = !out.teamUrl && !out.teamBinding;
  if (out.proxyTeamApi && !out.teamUrl) {
    throw new Error('--proxy-team-api requires --team-url');
  }
  if (out.teamUrl) {
    const parsed = new URL(out.teamUrl);
    if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') {
      throw new Error('--team-url must use http:// or https://');
    }
  }
  return out;
}

const ARGS = parseArgs(process.argv.slice(2));
const DIST_DIR = path.join(__dirname, 'dist');

const { createTeamBridge } = require('./server/team-bridge');
const teamBridge = createTeamBridge({
  teamUrl: ARGS.teamUrl,
  teamPublicUrl: ARGS.teamPublicUrl,
  teamBinding: ARGS.teamBinding,
  teamTokenFile: ARGS.teamTokenFile,
  teamFixtureDir: ARGS.teamFixtureDir,
  demo: ARGS.demo,
  demoVariant: ARGS.demoVariant,
  port: ARGS.port,
});
const routes = Object.assign({}, teamBridge.routes);

// Request-origin boundary for the local observation workspace.

/** Mutations require this custom header; cross-site form POSTs cannot send it. */
const GUARD_HEADER = 'x-awr-observer';

function allowedHosts() {
  const port = server.address() ? server.address().port : ARGS.port;
  const set = new Set([`127.0.0.1:${port}`, `localhost:${port}`, `[::1]:${port}`]);
  for (const host of ARGS.allowedHosts || []) {
    set.add(host);
  }
  return set;
}

function singleHostHeader(req) {
  if (Array.isArray(req.rawHeaders)) {
    let count = 0;
    for (let i = 0; i < req.rawHeaders.length; i += 2) {
      if (String(req.rawHeaders[i]).toLowerCase() === 'host') count += 1;
    }
    if (count !== 1) return '';
  }
  return String(req.headers.host || '').toLowerCase();
}

/** Match the Observer SSO callback route (query or path-segment provider form). */
function isSsoCallbackPath(pathname) {
  return (
    pathname === '/api/team/auth/sso/callback' ||
    /^\/api\/team\/auth\/sso\/callback\/[a-z0-9][a-z0-9_-]{0,31}$/.test(pathname)
  );
}

/**
 * Check whether an /api/* request comes from an allowlisted Observer host.
 * Return null to allow it, or the error to send to the caller.
 */
function guardRequest(req, pathname = '') {
  // 1) Host blocks DNS rebinding: the attacker-controlled hostname remains in the header.
  const host = singleHostHeader(req);
  if (!allowedHosts().has(host)) {
    return { code: 'ForbiddenHost', message: `Rejected Host: ${host || '(empty)'}` };
  }
  // 2) Origin, when supplied, must match an allowlisted authority.
  const origin = req.headers.origin;
  if (origin !== undefined) {
    const match = /^https?:\/\/([^/?#]+)$/i.exec(String(origin));
    if (!match || !allowedHosts().has(match[1].toLowerCase())) {
      return { code: 'ForbiddenOrigin', message: `Rejected Origin: ${origin}` };
    }
  }
  // 3) Sec-Fetch-Site cannot be changed by page scripts. Same-origin fetches
  //    use same-origin; address-bar navigation uses none. Reject the rest,
  //    except top-level GET navigations returning from an external SSO IdP to
  //    the CSRF-state-protected callback route.
  const site = req.headers['sec-fetch-site'];
  const mode = req.headers['sec-fetch-mode'];
  const allowExternalSsoCallback =
    req.method === 'GET' &&
    isSsoCallbackPath(pathname) &&
    (site === 'cross-site' || site === 'same-site') &&
    (mode === undefined || mode === 'navigate');
  if (site !== undefined && site !== 'same-origin' && site !== 'none' && !allowExternalSsoCallback) {
    return { code: 'ForbiddenSite', message: `Rejected Sec-Fetch-Site: ${site}` };
  }
  // 4) Mutations require a custom header that cross-site form POSTs cannot send.
  if (req.method !== 'GET' && req.headers[GUARD_HEADER] !== '1') {
    return {
      code: 'MissingGuardHeader',
      message: `Mutation requests require the ${GUARD_HEADER}: 1 header`,
    };
  }
  return null;
}

function proxyRouteLabel(pathname) {
  for (const prefix of PROXY_TEAM_API_PREFIXES) {
    if (pathname.startsWith(prefix)) return `${prefix}*`;
  }
  return null;
}

function hopByHopSet(headers) {
  const set = new Set(HOP_BY_HOP_HEADERS);
  const conn = headers && headers.connection;
  if (conn) {
    for (const token of String(conn).split(',')) {
      const name = token.trim().toLowerCase();
      if (name) set.add(name);
    }
  }
  return set;
}

function filterOAuthCookieHeader(rawCookie) {
  if (!rawCookie) return null;
  const kept = String(rawCookie)
    .split(';')
    .map((part) => part.trim())
    .filter((part) => part && !part.toLowerCase().startsWith('awr_web_session='));
  return kept.length > 0 ? kept.join('; ') : null;
}

function filterProxyRequestHeaders(reqHeaders, isOAuthPath) {
  const hop = hopByHopSet(reqHeaders);
  const out = {};
  for (const [name, value] of Object.entries(reqHeaders || {})) {
    const key = name.toLowerCase();
    if (value === undefined || hop.has(key)) continue;
    if (key === 'cookie') {
      if (!isOAuthPath) continue;
      const filtered = filterOAuthCookieHeader(value);
      if (filtered) out.cookie = filtered;
      continue;
    }
    out[key] = value;
  }
  return out;
}

function filterProxyResponseHeaders(resHeaders, isOAuthPath) {
  const hop = hopByHopSet(resHeaders);
  const out = {};
  for (const [name, value] of Object.entries(resHeaders || {})) {
    const key = name.toLowerCase();
    if (value === undefined || hop.has(key)) continue;
    if (key === 'set-cookie' && !isOAuthPath) continue;
    out[key] = value;
  }
  return out;
}

function proxyTeamApiRequest(req, res, url) {
  const rawPathname = String(req.url || '').split('?')[0];
  if (/(?:^|\/)(?:\.\.|%2e%2e|%2e\.|\.%2e)(?:\/|$)/i.test(rawPathname) || /%5c|\\/i.test(rawPathname)) {
    return sendJson(res, 400, {
      ok: false,
      error: { code: 'BadRequestTarget', message: 'Path traversal segments are not allowed.' },
    });
  }
  let decodedPath;
  try {
    decodedPath = decodeURIComponent(url.pathname);
  } catch (_) {
    return sendJson(res, 400, {
      ok: false,
      error: { code: 'BadRequestTarget', message: 'The request target could not be decoded.' },
    });
  }
  if (decodedPath.includes('..') || decodedPath.includes('\\')) {
    return sendJson(res, 400, {
      ok: false,
      error: { code: 'BadRequestTarget', message: 'Path traversal segments are not allowed.' },
    });
  }
  // /v1/web/* stays internal to team-bridge.js (/api/team/*) so browser guards
  // and read-adapter checks cannot be bypassed through the raw Team API proxy.
  const lowerDecoded = decodedPath.toLowerCase();
  if (lowerDecoded === '/v1/web' || lowerDecoded.startsWith('/v1/web/')) {
    return sendJson(res, 404, {
      ok: false,
      error: { code: 'NoRoute', message: `${req.method} ${url.pathname}` },
    });
  }

  const host = singleHostHeader(req);
  if (!allowedHosts().has(host)) {
    return sendJson(res, 403, {
      ok: false,
      error: { code: 'ForbiddenHost', message: `Rejected Host: ${host || '(empty)'}` },
    });
  }

  const upstreamBase = new URL(ARGS.teamUrl);
  const client = upstreamBase.protocol === 'https:' ? https : http;
  const basePath = upstreamBase.pathname.replace(/\/$/, '');
  const targetPath = `${basePath}${url.pathname}${url.search}`;
  const isOAuthPath = decodedPath.startsWith('/oauth/');
  const forwardHeaders = filterProxyRequestHeaders(req.headers, isOAuthPath);
  forwardHeaders.host = req.headers.host;

  return new Promise((resolve) => {
    let settled = false;
    const done = () => {
      if (!settled) {
        settled = true;
        resolve();
      }
    };
    const upstreamReq = client.request(
      {
        protocol: upstreamBase.protocol,
        hostname: upstreamBase.hostname,
        port: upstreamBase.port || (upstreamBase.protocol === 'https:' ? 443 : 80),
        method: req.method,
        path: targetPath,
        headers: forwardHeaders,
      },
      (upstreamRes) => {
        const responseHeaders = filterProxyResponseHeaders(upstreamRes.headers, isOAuthPath);
        res.writeHead(upstreamRes.statusCode || 502, responseHeaders);
        if (typeof res.flushHeaders === 'function') res.flushHeaders();
        upstreamRes.on('error', () => {
          if (!res.writableEnded) res.destroy();
          done();
        });
        res.once('finish', done);
        res.once('close', done);
        upstreamRes.pipe(res);
      },
    );
    upstreamReq.on('error', () => {
      if (!res.headersSent) {
        sendJson(res, 502, {
          ok: false,
          error: { code: 'BadGateway', message: 'Upstream Team service unavailable.' },
        });
      } else if (!res.writableEnded) {
        res.destroy();
      }
      done();
    });
    req.on('aborted', () => {
      upstreamReq.destroy();
      done();
    });
    res.on('close', () => {
      if (!res.writableEnded) upstreamReq.destroy();
    });
    if (req.readableEnded) {
      upstreamReq.end();
    } else {
      req.pipe(upstreamReq);
    }
  });
}

// sirv owns asset lookup, MIME handling and traversal containment. The only
// custom serving path is the SPA index, whose nonce must change per response.
const sirv = require('sirv');

/** The built index.html carries these tokens; each response gets a fresh nonce. */
const NONCE_ATTR_TOKEN = '__CSP_NONCE_ATTR__';
const NONCE_VALUE_TOKEN = '__CSP_NONCE_VALUE__';
const AUTH_MODE_VALUE_TOKEN = '__AWR_AUTH_MODE_VALUE__';

function cspHeader(nonce) {
  return [
    "default-src 'self'",
    `script-src 'self' 'nonce-${nonce}'`,
    `style-src 'self' 'nonce-${nonce}'`,
    "img-src 'self' data:",
    "connect-src 'self'",
    "object-src 'none'",
    "base-uri 'none'",
    "frame-ancestors 'none'",
  ].join('; ');
}

function securityHeaders(nonce) {
  return {
    'cache-control': 'no-store',
    'content-security-policy': cspHeader(nonce),
    'x-content-type-options': 'nosniff',
    'referrer-policy': 'no-referrer',
  };
}

function sendJson(res, status, payload) {
  if (payload?.ok === false) res.observationErrorCode = payload.error?.code || 'ObservationError';
  const headers = {
    'content-type': 'application/json; charset=utf-8',
    'cache-control': 'no-store',
    'x-content-type-options': 'nosniff',
  };
  const cookie = res.getHeader('set-cookie');
  if (cookie) headers['set-cookie'] = cookie;
  res.writeHead(status, headers);
  res.end(JSON.stringify(payload));
}

function serveIndex(res) {
  fs.readFile(path.join(DIST_DIR, 'index.html'), (err, buf) => {
    if (err) {
      res.writeHead(503, { 'content-type': 'text/plain; charset=utf-8' });
      res.end('dist/index.html missing — run `npx vite build` first');
      return;
    }
    const nonce = crypto.randomBytes(16).toString('base64');
    const authMode = teamBridge.TEAM.live ? 'live' : 'demo';
    const html = buf
      .toString('utf8')
      .split(NONCE_ATTR_TOKEN)
      .join(nonce)
      .split(NONCE_VALUE_TOKEN)
      .join(nonce)
      .split(AUTH_MODE_VALUE_TOKEN)
      .join(authMode);
    res.writeHead(200, {
      'content-type': 'text/html; charset=utf-8',
      ...securityHeaders(nonce),
    });
    res.end(html);
  });
}

const serveAsset = sirv(DIST_DIR, {
  etag: true,
  extensions: [],
  onNoMatch(_req, res) {
    res.writeHead(404, { 'content-type': 'text/plain; charset=utf-8' });
    res.end('404');
  },
  setHeaders(res) {
    const nonce = crypto.randomBytes(16).toString('base64');
    for (const [name, value] of Object.entries(securityHeaders(nonce))) {
      res.setHeader(name, value);
    }
  },
});

function serveStatic(req, res, pathname) {
  let decoded;
  try {
    decoded = decodeURIComponent(pathname);
  } catch (_) {
    res.writeHead(400, { 'content-type': 'text/plain; charset=utf-8' });
    res.end('bad path');
    return;
  }
  if (pathname === '/index.html' || !path.extname(decoded)) return serveIndex(res);
  serveAsset(req, res);
}

/** Collect request bodies as Buffers and reject overflow (64 KiB default; 4 MiB for local project import). */
const REQUEST_BYTES = 64 * 1024;
const IMPORT_REQUEST_BYTES = 4 * 1024 * 1024;
const IMPORT_BODY_PATHS = new Set([
  '/api/team/projects/import/preview',
  '/api/team/projects/import/apply',
  '/api/team/projects/import/sync',
]);

function readBody(req, maxBytes = REQUEST_BYTES) {
  return new Promise((resolve) => {
    const chunks = [];
    let bytes = 0;
    let killed = false;
    req.on('data', (chunk) => {
      if (killed) return;
      bytes += chunk.length;
      if (bytes > maxBytes) {
        killed = true;
        req.resume();
        resolve({ tooLarge: true, maxBytes });
        return;
      }
      chunks.push(chunk);
    });
    req.on('end', () => {
      if (killed) return;
      const raw = Buffer.concat(chunks).toString('utf8');
      try {
        resolve({ body: raw ? JSON.parse(raw) : {} });
      } catch (_) {
        resolve({ body: {} });
      }
    });
    req.on('error', () => {
      if (!killed) resolve({ body: {} });
    });
  });
}

// HTTP

const server = http.createServer((req, res) => {
  const requestId = crypto.randomUUID();
  const startedAt = performance.now();
  res.once('finish', () => {
    if (res.statusCode < 400 && !res.observationErrorCode) return;
    let route = 'unrecognized';
    try {
      const pathname = new URL(req.url, 'http://127.0.0.1').pathname;
      if (routes[`${req.method} ${pathname}`]) route = pathname;
      else if (req.method === 'GET' && isSsoCallbackPath(pathname)) route = '/api/team/auth/sso/callback';
      else if (ARGS.proxyTeamApi && proxyRouteLabel(pathname)) route = proxyRouteLabel(pathname);
    } catch (_) { /* Malformed request targets carry no caller-controlled log fields. */ }
    process.stderr.write(`${JSON.stringify(diagnosticRecord({
      requestId, route, method: ['GET', 'POST'].includes(req.method) ? req.method : 'OTHER',
      operation: res.observationOperation,
      status: res.statusCode, code: res.observationErrorCode, durationMs: performance.now() - startedAt,
    }))}\n`);
  });
  handleRequest(req, res).catch((err) => {
    try {
      sendJson(res, 500, {
        ok: false,
        error: { code: 'BridgeError', message: String((err && err.message) || err) },
      });
    } catch (_) {
      // The response has already started; abandon this request while keeping the server alive.
    }
  });
});

async function handleRequest(req, res) {
  let url;
  try {
    url = new URL(req.url, 'http://127.0.0.1');
  } catch (_) {
    return sendJson(res, 400, {
      ok: false,
      error: { code: 'BadRequestTarget', message: 'The request target could not be parsed.' },
    });
  }

  if (url.pathname.startsWith('/api/')) {
    const denial = guardRequest(req, url.pathname);
    if (denial) return sendJson(res, 403, { ok: false, error: denial });
    if (!url.pathname.startsWith('/api/team/')) {
      return sendJson(res, 404, {
        ok: false,
        error: { code: 'NoRoute', message: `${req.method} ${url.pathname}` },
      });
    }
    const handler =
      routes[`${req.method} ${url.pathname}`] ||
      (req.method === 'GET' && isSsoCallbackPath(url.pathname)
        ? routes['GET /api/team/auth/sso/callback']
        : null);
    if (!handler) {
      return sendJson(res, 404, {
        ok: false,
        error: { code: 'NoRoute', message: `${req.method} ${url.pathname}` },
      });
    }
    try {
      let body = null;
      if (req.method === 'POST') {
        const limitBytes = IMPORT_BODY_PATHS.has(url.pathname) ? IMPORT_REQUEST_BYTES : REQUEST_BYTES;
        const read = await readBody(req, limitBytes);
        if (read.tooLarge) {
          return sendJson(res, 413, {
            ok: false,
            error: { code: 'BodyTooLarge', message: `Request body exceeds ${limitBytes} bytes.` },
          });
        }
        body = read.body;
        if (url.pathname === '/api/team/read') res.observationOperation = body?.query?.op;
      }
      const result = await handler(url, body, req, res);
      if (res.writableEnded || res.headersSent) return;
      return sendJson(res, 200, result);
    } catch (err) {
      return sendJson(res, 200, {
        ok: false,
        error: { code: 'BridgeError', message: String(err.message) },
      });
    }
  }

  if (ARGS.proxyTeamApi && proxyRouteLabel(url.pathname)) {
    return proxyTeamApiRequest(req, res, url);
  }

  if (url.pathname === '/') return serveIndex(res);
  serveStatic(req, res, url.pathname);
}

// Startup

function start() {
  return new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(ARGS.port, ARGS.host || '127.0.0.1', () => {
      if (teamBridge.TEAM && (!teamBridge.TEAM.port || teamBridge.TEAM.port === 0)) {
        teamBridge.TEAM.port = server.address().port;
      }
      resolve(server);
    });
  });
}

if (require.main === module) {
  if (!fs.existsSync(path.join(DIST_DIR, 'index.html'))) {
    console.error('dist/index.html missing — run `npx vite build` in tools/observer first.');
    process.exit(1);
  }
  start().then(
    () => {
      const bindHost = ARGS.host || '127.0.0.1';
      const displayHost = bindHost.includes(':') ? `[${bindHost}]` : bindHost;
      const addr = `http://${displayHost}:${server.address().port}`;
      console.log('');
      console.log('  AWR Observer started');
      console.log('  ─────────────────────────────────────────');
      console.log(`  URL     ${addr}`);
      console.log(`  Mode    ${teamBridge.TEAM.live ? `Live (${ARGS.teamUrl})` : 'Demo (fixtures)'}`);
      if (ARGS.proxyTeamApi) {
        console.log('  Proxy   Team API (/v1/*, /oauth/*, /.well-known/*, /webhooks/*)');
      }
      console.log('  ─────────────────────────────────────────');
      console.log('  Press Ctrl+C to stop');
      console.log('');
    },
    (err) => {
      if (err && err.code === 'EADDRINUSE') {
        console.error(`Port ${ARGS.port} is in use. Try: node server.js --port ${ARGS.port + 1}`);
      } else {
        console.error(err && err.message);
      }
      process.exit(1);
    },
  );
}

module.exports = { server, start, ARGS, GUARD_HEADER, parseArgs };
