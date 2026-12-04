#!/usr/bin/env node
// Standalone read-only HTTP + SSE server for AWR 3D-Live.
// Serves the 3D region visualization under ./public and streams live read-only AWR snapshots.
import http from 'node:http';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { RegionService } from './region-service.mjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const PUBLIC_DIR = path.join(__dirname, 'public');

function parseArgs(argv) {
  const opts = {
    host: process.env.HOST || '127.0.0.1',
    port: Number(process.env.PORT || 4190),
    project: process.env.AWR_PROJECT || '',
    config: process.env.AWR_3D_CONFIG || path.join(__dirname, 'region.json'),
    help: false,
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === '--help' || a === '-h') {
      opts.help = true;
    } else if (a === '--port' || a === '-p') {
      opts.port = Number(argv[++i] || opts.port);
    } else if (a === '--host') {
      opts.host = argv[++i] || opts.host;
    } else if (a === '--project') {
      opts.project = argv[++i] || opts.project;
    } else if (a === '--config' || a === '-c') {
      opts.config = path.resolve(argv[++i] || opts.config);
    } else if (!a.startsWith('-') && !opts.project) {
      opts.project = a;
    }
  }
  if (!opts.project) {
    // Walk up from cwd to find an AWR project root, falling back to repo root or cwd.
    const candidates = [process.cwd(), path.resolve(__dirname, '../..')];
    opts.project = candidates.find((p) => fs.existsSync(path.join(p, '.awr'))) || process.cwd();
  } else {
    opts.project = path.resolve(opts.project);
  }
  return opts;
}

const opts = parseArgs(process.argv.slice(2));
if (opts.help) {
  console.log(`AWR 3D-Live — Real-time multi-project 3D region visualization (read-only)

Usage:
  node server.mjs [options] [project-path]

Options:
  --project <path>   Default AWR project root used for project catalog discovery
  --config <path>    Path to local region.json (auto-created on first run)
  --port, -p <num>   HTTP port (default: 4190, env: PORT)
  --host <addr>      Bind address (default: 127.0.0.1, env: HOST)
  -h, --help         Show this help
`);
  process.exit(0);
}

const region = new RegionService({ configPath: opts.config, catalogRoot: opts.project });
const regionReady = region.init().then(() => {
  region.start();
  return region;
});

const MIME = {
  '.html': 'text/html; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.js': 'application/javascript; charset=utf-8',
  '.mjs': 'application/javascript; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.png': 'image/png',
  '.glb': 'model/gltf-binary',
};

function sendJson(res, status, data) {
  res.writeHead(status, {
    'Content-Type': 'application/json; charset=utf-8',
    'Cache-Control': 'no-store',
  });
  res.end(JSON.stringify(data));
}

const server = http.createServer(async (req, res) => {
  const url = new URL(req.url || '/', `http://${req.headers.host || 'localhost'}`);

  if (url.pathname === '/api/health') {
    return sendJson(res, 200, { ok: true, service: 'awr-3d-live', catalogRoot: opts.project });
  }

  if (url.pathname === '/api/region') {
    await regionReady;
    return sendJson(res, 200, region.getRegion());
  }

  if (url.pathname === '/api/region/stream') {
    await regionReady;
    res.writeHead(200, {
      'Content-Type': 'text/event-stream; charset=utf-8',
      'Cache-Control': 'no-cache, no-transform',
      Connection: 'keep-alive',
    });
    const send = (event, payload) => res.write(`event: ${event}\ndata: ${JSON.stringify(payload)}\n\n`);
    send('region', region.getRegion());
    const unsubscribe = region.subscribe(send);
    const heartbeat = setInterval(() => res.write(': ping\n\n'), 15000);
    req.on('close', () => {
      unsubscribe();
      clearInterval(heartbeat);
    });
    return;
  }

  // Static files served strictly from ./public
  const relPath = url.pathname === '/' ? '/index.html' : url.pathname;
  const safePath = path.normalize(relPath).replace(/^(\.\.[/\\])+/, '');
  const fullPath = path.join(PUBLIC_DIR, safePath);
  if (!fullPath.startsWith(PUBLIC_DIR) || !fs.existsSync(fullPath) || fs.statSync(fullPath).isDirectory()) {
    res.writeHead(404, { 'Content-Type': 'text/plain; charset=utf-8' });
    res.end('Not found');
    return;
  }
  const ext = path.extname(fullPath);
  res.writeHead(200, {
    'Content-Type': MIME[ext] || 'application/octet-stream',
    'Cache-Control': ext === '.glb' ? 'public, max-age=300' : 'no-store',
  });
  fs.createReadStream(fullPath).pipe(res);
});

server.listen(opts.port, opts.host, () => {
  console.log(`[AWR-3D-LIVE] Running at http://${opts.host}:${opts.port}`);
  console.log(`[AWR-3D-LIVE] Catalog project: ${opts.project}`);
  console.log(`[AWR-3D-LIVE] Region config:   ${opts.config}`);
});
