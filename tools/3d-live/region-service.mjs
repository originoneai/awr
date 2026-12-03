// Multi-project region data service (server side, read-only).
// Reads `awr overview snapshot` per focus project with adaptive polling, keeps a compact copy,
// infers inter-project links (AWR itself refuses cross-project dependencies), and emits diffs.
import { execFile } from 'node:child_process';
import { promisify } from 'node:util';
import fs from 'node:fs';
import path from 'node:path';
import crypto from 'node:crypto';

const execFileAsync = promisify(execFile);

export const projectIdOf = (root) => crypto.createHash('sha1').update(root).digest('hex').slice(0, 10);

function resolveAwrBinary(root) {
  try {
    const binding = path.join(root, '.awr', 'runtime-binding.json');
    if (fs.existsSync(binding)) {
      const cli = JSON.parse(fs.readFileSync(binding, 'utf8')).cli;
      if (typeof cli === 'string' && fs.existsSync(cli)) return cli;
    }
  } catch {
    // fall back to PATH
  }
  return 'awr';
}

async function runAwr(root, args, timeout = 120000) {
  const { stdout } = await execFileAsync(resolveAwrBinary(root), ['--project', root, ...args, '--json'], {
    timeout,
    maxBuffer: 512 * 1024 * 1024,
  });
  return JSON.parse(stdout);
}

function normStatus(n) {
  const s = String(n.status || 'planned').toLowerCase();
  if (['completed', 'in_progress', 'blocked', 'draft', 'cancelled'].includes(s)) return s;
  if (s === 'ready' || n.ready) return 'ready';
  return 'planned';
}

export function compactSnapshot(raw, root) {
  const wg = raw.work_graph || {};
  const nodes = wg.nodes || [];
  const idToKey = new Map(nodes.map((n) => [n.id, n.key]));
  // mainline edges run provider -> consumer and carry the delivered outcome text.
  const outcomes = new Map();
  for (const e of raw.nav?.mainline_graph?.edges || []) {
    if (e.outcome) outcomes.set(`${e.to}>${e.from}`, String(e.outcome).slice(0, 200));
  }
  const tasks = nodes.map((n) => ({
    k: n.key,
    t: n.title || n.key,
    s: normStatus(n),
    m: n.milestone || null,
    p: (n.paths || []).slice(0, 3),
    e: n.last_event_at || null,
    b: n.blocker || null,
    n: n.next_action ? String(n.next_action).slice(0, 240) : null,
    c: (n.active_claims || []).length,
    ca: (n.active_claims || []).map((cl) => cl.agent_id || cl.agent || '').filter(Boolean).slice(0, 3),
  }));
  const keys = new Set(tasks.map((t) => t.k));
  const allEdges = wg.edges || [];
  // work_graph edges: `from` depends on `to`.
  const edges = allEdges
    .filter((e) => keys.has(e.from) && keys.has(e.to))
    .map((e) => [e.from, e.to, e.required === false ? 0 : 1, outcomes.get(`${e.from}>${e.to}`) || null]);
  return {
    revision: raw.project_revision ?? wg.project_revision ?? 0,
    fenced: fs.existsSync(path.join(root, '.awr', 'team-fence.json')),
    tasks,
    edges,
    droppedEdges: allEdges.length - edges.length,
    sessions: (raw.sessions?.sessions || []).map((s) => ({
      a: s.agent_id,
      s: s.status,
      w: idToKey.get(s.work_item_id) || null,
      st: s.started_at || null,
      cp: s.last_checkpoint_id ? 1 : 0,
    })),
    goals: (raw.goals?.hits || []).map((g) => ({ k: g.external_key, t: g.title, s: g.status })),
  };
}

// ---------------------------------------------------------------------------
// Region config
// ---------------------------------------------------------------------------
const isTempRoot = (root) => root.includes('/var/folders/') || root.startsWith('/private/') || root.startsWith('/tmp/');
const isFixtureName = (name) => /fixture/i.test(name || '');

export async function loadOrCreateConfig(configPath, catalogRoot) {
  if (fs.existsSync(configPath)) return JSON.parse(fs.readFileSync(configPath, 'utf8'));
  const catalog = await runAwr(catalogRoot, ['overview', 'projects'], 30000);
  const projects = (catalog.projects || [])
    .filter((p) => p.root && !isTempRoot(p.root) && !isFixtureName(p.name) && p.available !== false)
    .map((p) => ({ root: p.root, name: p.name || path.basename(p.root) }));
  const config = {
    version: 1,
    note: 'Focus projects for the AWR region map. Edit freely; links declared here override inferred ones.',
    projects,
    links: [],
    inference: { enabled: true, highwayMinMentions: 8 },
  };
  fs.writeFileSync(configPath, JSON.stringify(config, null, 2));
  return config;
}

// ---------------------------------------------------------------------------
// Inter-project link inference
// ---------------------------------------------------------------------------
function tokensFor(project) {
  const tokens = new Set();
  const add = (s) => {
    const v = String(s || '').trim();
    if (!v) return;
    const cjk = /[\u4e00-\u9fff]/.test(v);
    if ((cjk && v.length >= 2) || v.length >= 5) tokens.add(v.toLowerCase());
  };
  add(project.name);
  add(path.basename(project.root));
  // Dominant uppercase key prefix (e.g. AWR) is distinctive even when short.
  const prefixes = new Map();
  for (const t of project.data?.tasks || []) {
    const m = /^([A-Z][A-Z0-9]{2,})-/.exec(t.k);
    if (m) prefixes.set(m[1], (prefixes.get(m[1]) || 0) + 1);
  }
  const top = [...prefixes.entries()].sort((a, b) => b[1] - a[1])[0];
  if (top && top[1] >= 5 && !['WORK', 'TASK'].includes(top[0])) tokens.add(top[0].toLowerCase());
  return [...tokens];
}

function escapeRe(s) {
  return s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

export function inferLinks(projects, inference = {}) {
  const links = [];
  const highwayMin = inference.highwayMinMentions ?? 8;
  const ready = projects.filter((p) => p.data);
  for (const a of projects) {
    for (const b of projects) {
      if (a === b) continue;
      if (b.root.startsWith(`${a.root}/`)) {
        links.push({
          from: b.id,
          to: a.id,
          mode: 'metro',
          basis: 'nested',
          inferred: true,
          weight: 1,
          reason: `${b.name} 位于 ${a.name} 的仓库目录内`,
          samples: [],
        });
      }
    }
  }
  for (const consumer of ready) {
    for (const provider of ready) {
      if (consumer === provider) continue;
      if (provider.root.startsWith(`${consumer.root}/`) || consumer.root.startsWith(`${provider.root}/`)) continue;
      const tokens = tokensFor(provider).filter((tok) => !consumer.root.toLowerCase().endsWith(`/${tok}`));
      if (!tokens.length) continue;
      const re = new RegExp(tokens.map((t) => (/^[a-z0-9]+$/.test(t) ? `\\b${escapeRe(t)}\\b` : escapeRe(t))).join('|'), 'i');
      const samples = [];
      let count = 0;
      for (const t of consumer.data.tasks) {
        const text = `${t.t} ${t.p.join(' ')} ${t.n || ''}`;
        if (re.test(text)) {
          count++;
          if (samples.length < 5) samples.push(t.k);
        }
      }
      if (!count) continue;
      links.push({
        from: consumer.id,
        to: provider.id,
        mode: count >= highwayMin ? 'highway' : 'flight',
        basis: 'mentions',
        inferred: true,
        weight: count,
        reason: `${consumer.name} 有 ${count} 个任务提到 ${provider.name}（${tokens.join(' / ')}）`,
        samples,
      });
    }
  }
  return links;
}

export function resolveDeclaredLinks(declared, projects) {
  const byRef = new Map();
  for (const p of projects) {
    byRef.set(p.root, p.id);
    byRef.set(p.name, p.id);
    byRef.set(p.id, p.id);
  }
  return (declared || [])
    .map((l) => ({
      from: byRef.get(l.from),
      to: byRef.get(l.to),
      mode: l.mode || (l.kind === 'hard' ? 'rail' : l.kind === 'remote' ? 'flight' : 'highway'),
      basis: 'declared',
      inferred: false,
      weight: l.weight ?? 1,
      reason: l.reason || '',
      samples: [],
    }))
    .filter((l) => l.from && l.to);
}

// ---------------------------------------------------------------------------
// Live service
// ---------------------------------------------------------------------------
export class RegionService {
  constructor({ configPath, catalogRoot, minIntervalMs = 5000, maxIntervalMs = 60000 }) {
    this.configPath = configPath;
    this.catalogRoot = catalogRoot;
    this.minIntervalMs = minIntervalMs;
    this.maxIntervalMs = maxIntervalMs;
    this.projects = [];
    this.links = [];
    this.listeners = new Set();
    this.started = false;
  }

  async init() {
    this.config = await loadOrCreateConfig(this.configPath, this.catalogRoot);
    this.projects = this.config.projects.map((p) => ({
      id: projectIdOf(p.root),
      name: p.name || path.basename(p.root),
      root: p.root,
      data: null,
      error: null,
      readMs: null,
      updatedAt: null,
      reading: false,
    }));
    return this;
  }

  subscribe(fn) {
    this.listeners.add(fn);
    return () => this.listeners.delete(fn);
  }

  emit(type, payload) {
    for (const fn of this.listeners) fn(type, payload);
  }

  recomputeLinks() {
    const declared = resolveDeclaredLinks(this.config.links, this.projects);
    const declaredPairs = new Set(declared.map((l) => [l.from, l.to].sort().join('|')));
    const inferred = this.config.inference?.enabled === false
      ? []
      : inferLinks(this.projects, this.config.inference).filter((l) => !declaredPairs.has([l.from, l.to].sort().join('|')));
    this.links = [...declared, ...inferred];
    return this.links;
  }

  publicProject(p) {
    return { id: p.id, name: p.name, root: p.root, ok: !!p.data, error: p.error, readMs: p.readMs, updatedAt: p.updatedAt, data: p.data };
  }

  getRegion() {
    return {
      generatedAt: Date.now(),
      projects: this.projects.map((p) => this.publicProject(p)),
      links: this.links,
    };
  }

  async readOnce(p) {
    if (p.reading) return;
    p.reading = true;
    const t0 = Date.now();
    try {
      const raw = await runAwr(p.root, ['overview', 'snapshot']);
      const next = compactSnapshot(raw, p.root);
      const prev = p.data;
      p.data = next;
      p.error = null;
      p.readMs = Date.now() - t0;
      p.updatedAt = Date.now();
      this.emitDiff(p, prev, next);
    } catch (err) {
      p.readMs = Date.now() - t0;
      const msg = String(err.stderr || err.message || err).trim();
      const changed = p.error !== msg;
      p.error = msg.slice(0, 300);
      if (changed) this.emit('project', { project: this.publicProject(p), full: true });
    } finally {
      p.reading = false;
    }
  }

  emitDiff(p, prev, next) {
    const structural =
      !prev ||
      prev.tasks.length !== next.tasks.length ||
      prev.edges.length !== next.edges.length ||
      prev.tasks.some((t, i) => t.k !== next.tasks[i].k);
    if (structural) {
      this.recomputeLinks();
      this.emit('project', { project: this.publicProject(p), full: true });
      this.emit('links', { links: this.links });
      return;
    }
    const changed = [];
    for (let i = 0; i < next.tasks.length; i++) {
      const a = prev.tasks[i];
      const b = next.tasks[i];
      if (a.s !== b.s || a.e !== b.e || a.b !== b.b || a.t !== b.t || a.c !== b.c) changed.push(b);
    }
    if (changed.length || prev.revision !== next.revision) {
      this.emit('tasks', { id: p.id, revision: next.revision, tasks: changed, sessions: next.sessions });
    }
  }

  async refreshAll(concurrency = 2) {
    const queue = [...this.projects];
    const workers = Array.from({ length: concurrency }, async () => {
      while (queue.length) await this.readOnce(queue.shift());
    });
    await Promise.all(workers);
    this.recomputeLinks();
    return this.getRegion();
  }

  start() {
    if (this.started) return;
    this.started = true;
    for (const p of this.projects) {
      const loop = async () => {
        await this.readOnce(p);
        const delay = p.error
          ? 30000
          : Math.min(this.maxIntervalMs, Math.max(this.minIntervalMs, (p.readMs || 0) * 4));
        setTimeout(loop, delay);
      };
      loop();
    }
  }
}
