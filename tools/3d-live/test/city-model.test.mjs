import test from 'node:test';
import assert from 'node:assert/strict';
import { buildRegionModel, classifyZone, agingLevel, obbOverlap, GRID } from '../public/city-model.js';

function makeTasks(prefix, count, { paths = ['src/app.tsx'], statusFn, ageBase = 0 } = {}) {
  const tasks = [];
  for (let i = 0; i < count; i++) {
    tasks.push({
      k: `${prefix}-${i + 1}`,
      t: `Task ${prefix} #${i + 1}`,
      s: statusFn ? statusFn(i) : i % 3 === 0 ? 'completed' : i % 3 === 1 ? 'in_progress' : 'ready',
      m: `M-${Math.floor(i / 12) + 1}`,
      p: Array.isArray(paths) ? paths : paths(i),
      e: ageBase ? ageBase - i * 86400000 : null,
      c: i % 5 === 0 ? 1 : 0,
      ca: i % 5 === 0 ? ['gemini-agent'] : [],
    });
  }
  return tasks;
}

function makeEdges(prefix, count) {
  const edges = [];
  for (let i = 1; i < count; i++) {
    // Give early nodes higher dependent fan-in so levels L1..L5 are all exercised
    const target = i < 10 ? 1 : ((i - 1) % Math.max(1, Math.floor(i / 4))) + 1;
    if (target !== i + 1) edges.push([`${prefix}-${i + 1}`, `${prefix}-${target}`, 1, null]);
  }
  return edges;
}

test('classifyZone skips bookkeeping files and maps code paths accurately', () => {
  assert.equal(classifyZone(['ledger/work-ledger.yaml', 'crates/awr-core/src/store.rs']), 'utility');
  assert.equal(classifyZone(['docs/guide.md']), 'civic');
  assert.equal(classifyZone(['src/components/App.tsx']), 'commercial');
  assert.equal(classifyZone(['crates/awr-server/src/api.rs']), 'office');
  assert.equal(classifyZone(['scripts/verify.py']), 'industrial');
  assert.equal(classifyZone(['packaging/Dockerfile']), 'logistics');
  assert.equal(classifyZone(['.local/scratch.txt']), 'temporary');
});

test('agingLevel increments every 2.5 days, caps at 10, and never ages completed tasks', () => {
  const now = 1_800_000_000_000;
  const DAY = 86400000;
  assert.equal(agingLevel({ s: 'completed', e: now - 100 * DAY }, now), null);
  assert.equal(agingLevel({ s: 'cancelled', e: now - 100 * DAY }, now), null);
  assert.equal(agingLevel({ s: 'in_progress', e: null }, now), null);
  assert.equal(agingLevel({ s: 'in_progress', e: now - 1 * DAY }, now), 0);
  assert.equal(agingLevel({ s: 'in_progress', e: now - 5 * DAY }, now), 2);
  assert.equal(agingLevel({ s: 'blocked', e: now - 60 * DAY }, now), 10);
});

test('buildRegionModel places all 5 urban layout archetypes with zero OBB overlaps', () => {
  const now = 1_800_000_000_000;
  const region = {
    projects: [
      {
        id: 'hub-core',
        name: 'Runtime Hub',
        root: '/synthetic/runtime-hub',
        ok: true,
        data: {
          revision: 12,
          fenced: false,
          tasks: makeTasks('HUB', 160, { paths: ['crates/awr-core/src/lib.rs'], statusFn: (i) => (i < 110 ? 'completed' : 'in_progress'), ageBase: now }),
          edges: makeEdges('HUB', 160),
          sessions: [{ a: 'claude-code', s: 'active', w: 'HUB-111', st: now, cp: 1 }],
          goals: [],
        },
      },
      {
        id: 'web-docs',
        name: 'Docs Website',
        root: '/synthetic/docs-site',
        ok: true,
        data: {
          revision: 8,
          fenced: false,
          tasks: makeTasks('DOC', 150, { paths: ['docs/chapter.md'], ageBase: now }),
          edges: makeEdges('DOC', 150),
          sessions: [],
          goals: [],
        },
      },
      {
        id: 'freight-mig',
        name: 'Freight Migration',
        root: '/synthetic/freight-mig',
        ok: true,
        data: {
          revision: 5,
          fenced: false,
          tasks: makeTasks('MIG', 450, { paths: ['deploy/release.yaml'], ageBase: now }),
          edges: makeEdges('MIG', 450),
          sessions: [],
          goals: [],
        },
      },
      {
        id: 'mid-euro',
        name: 'Mid Service',
        root: '/synthetic/mid-service',
        ok: true,
        data: {
          revision: 3,
          fenced: false,
          tasks: makeTasks('MID', 60, { paths: ['server/api.ts'], ageBase: now }),
          edges: makeEdges('MID', 60),
          sessions: [],
          goals: [],
        },
      },
      {
        id: 'small-camp',
        name: 'Small Prototype',
        root: '/synthetic/small-proto',
        ok: true,
        data: {
          revision: 1,
          fenced: false,
          tasks: makeTasks('SMP', 24, { paths: ['src/index.ts'], ageBase: now }),
          edges: makeEdges('SMP', 24),
          sessions: [],
          goals: [],
        },
      },
    ],
    links: [
      { from: 'web-docs', to: 'hub-core', mode: 'highway', basis: 'declared', weight: 12, reason: 'Synthetic highway link' },
      { from: 'freight-mig', to: 'hub-core', mode: 'flight', basis: 'declared', weight: 4, reason: 'Synthetic air link' },
    ],
  };

  const model = buildRegionModel(region, { now });
  const expectedTotal = 160 + 150 + 450 + 60 + 24;
  assert.equal(model.lots.length, expectedTotal, 'every synthetic task is placed');

  const layouts = new Set(model.districts.map((d) => d.layoutType));
  for (const expected of ['radial', 'organic', 'spine', 'diagonal', 'campus']) {
    assert.ok(layouts.has(expected), `expected layout archetype "${expected}" to be represented`);
  }

  // Verify 0 OBB overlaps across all placed lots
  const cell = 64;
  const grid = new Map();
  let overlaps = 0;
  for (let i = 0; i < model.lots.length; i++) {
    const l = model.lots[i];
    const r = Math.hypot(l.w / 2, l.d / 2) + 1;
    const tested = new Set();
    for (let cx = Math.floor((l.cx - r) / cell); cx <= Math.floor((l.cx + r) / cell); cx++) {
      for (let cz = Math.floor((l.cz - r) / cell); cz <= Math.floor((l.cz + r) / cell); cz++) {
        const k = `${cx},${cz}`;
        const bucket = grid.get(k) || [];
        for (const j of bucket) {
          if (tested.has(j)) continue;
          tested.add(j);
          if (obbOverlap(l, model.lots[j], 0.05)) overlaps++;
        }
        bucket.push(i);
        grid.set(k, bucket);
      }
    }
  }
  assert.equal(overlaps, 0, 'zero OBB overlaps across all 5 layout archetypes');

  // Verify district separation gap
  for (let a = 0; a < model.districts.length; a++) {
    for (let b = a + 1; b < model.districts.length; b++) {
      const A = model.districts[a];
      const B = model.districts[b];
      const g = GRID.DISTRICT_GAP - 1;
      const tooClose = A.x < B.x + B.size + g && A.x + A.size + g > B.x && A.z < B.z + B.size + g && A.z + A.size + g > B.z;
      assert.equal(tooClose, false, `districts ${A.id} and ${B.id} preserve green belt separation`);
    }
  }

  // Completed lots never age
  assert.ok(model.lots.every((l) => l.status !== 'completed' || l.aging === null));
  assert.equal(model.links.length, 2);
});
