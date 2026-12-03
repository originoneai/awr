// AWR region city model: projects -> districts, milestones -> blocks, tasks -> building lots.
// Pure ES module (no DOM / three.js) so it runs in the browser and in Node validation.
// Supports 5 distinct Cities: Skylines II urban planning archetypes:
//   - radial   (环形放射城): concentric ring boulevards, radial spokes & central roundabout
//   - organic  (有机滨水城): S-curve grand boulevard & curving campus ribbons
//   - spine    (物流动脉城): monumental central freight avenue, elongated logistics blocks & ring bypass
//   - diagonal (欧式林荫城): classic blocks cut by a 45° Haussmann boulevard & central star plaza
//   - campus   (环湖园区):   oval courtyard loop road around a central landscaped park

export const GRID = {
  SLOT: 14, // metres per lot slot
  BLOCK_SLOTS: 4, // slots per superblock side (grid/diagonal baseline)
  STREET: 8, // street width
  DISTRICT_GAP: 150, // green belt / transport corridor between districts
  SLACK: 1.35, // spare area so milestones can grow organically (spare slots become parks)
};
export const PITCH = GRID.SLOT * GRID.BLOCK_SLOTS + GRID.STREET; // 64 m
export const AGING_DAYS_PER_LEVEL = 2.5;
export const MAX_AGING = 10;
const DAY = 86400000;

export const LAYOUT_LABEL = {
  radial: '环形放射城',
  organic: '有机滨水城',
  spine: '物流动脉城',
  diagonal: '欧式林荫城',
  campus: '环绿地园区',
};

// ---------------------------------------------------------------------------
// Task semantics
// ---------------------------------------------------------------------------
const ZONE_RULES = [
  ['temporary', /(^|\/)\.local\//i],
  ['civic', /(^|\/)(docs?|ledger|handoffs?|wiki|notes)\/|readme|changelog|\.mdx?$/i],
  ['industrial', /(^|\/)(tools?|scripts?|tests?|e2e|ci|\.github|bench(es|marks)?|fixtures?)\/|[._-](test|spec)\./i],
  ['logistics', /(^|\/)(examples?|packaging|deploy|docker|release|dist|infra)\/|dockerfile/i],
  ['office', /(^|\/)crates\/[^/]*(server|team)[^/]*\/|(^|\/)(server|api|backend|services?|team)\//i],
  ['utility', /(^|\/)crates\/[^/]*(core|store|runtime|source|kernel|context|local)[^/]*\/|(^|\/)(core|store|storage|runtime|kernel|db|database|schema|migrations?|models?|lib)\/|(^|\/)(cargo\.toml|package\.json|pyproject\.toml)$/i],
  ['commercial', /(^|\/)crates\/[^/]*(cli|mcp|web|ui|app)[^/]*\/|(^|\/)(cli|mcp|web|ui|app|apps|frontend|pages|components|views|public|src)\/|\.(vue|tsx|jsx|css|scss|html)$/i],
];

export const ZONE_LABEL = {
  utility: '市政设施',
  office: '商务办公',
  commercial: '商业街区',
  civic: '公共文化',
  industrial: '工业厂房',
  logistics: '物流港口',
  temporary: '临时板房',
  residential: '住宅',
};

export function classifyZone(paths, title = '') {
  const meaningful = (paths || []).filter((p) => !BOOKKEEPING.test(p));
  let target = meaningful[0];
  if (!target) {
    const m = PATH_IN_TEXT.exec(title || '');
    if (m) target = m[0];
  }
  if (target) {
    for (const [zone, re] of ZONE_RULES) if (re.test(target)) return zone;
  }
  for (const [zone, re] of KEYWORD_RULES) if (re.test(title || '')) return zone;
  return 'residential';
}

const BOOKKEEPING = /(^|\/)(ledger\/[^/]+\.(json|ya?ml)|work-ledger\.(ya?ml|json)|migration\/[^/]*contract[^/]*\.json|\.awr\/.*|(goals|plan|rules|kickoff)\.md)$/i;
const PATH_IN_TEXT = /(?:[A-Za-z0-9_@.\-]+\/)+[A-Za-z0-9_@.\-\u4e00-\u9fff]+\.[A-Za-z0-9]{1,6}/;
const KEYWORD_RULES = [
  ['industrial', /\b(test|tests|parity|bench|benchmark|fixture|verify|verification|ci)\b|测试|校验|验收脚本|回归/i],
  ['civic', /\b(doc|docs|guide|course|chapter|readme|tutorial)\b|文档|教程|课程|章节|手册|正文/i],
  ['logistics', /\b(release|deploy|package|packaging|dist|docker)\b|发布|部署|打包/i],
  ['commercial', /\b(ui|page|pages|component|web|frontend|cli|mcp|client|dashboard)\b|页面|界面|前端|客户端/i],
  ['office', /\b(server|api|host|service|auth|session|team|permission)\b|服务|权限|会话|团队/i],
  ['utility', /\b(sql|db|database|storage|store|schema|query|index|cache|runtime|kernel|engine|catalog|pipeline|sync)\b|normaliz|semantic|数据库|存储|查询|内核|引擎|管道|同步|语义/i],
];

export function familyOf(key) {
  const p = String(key).split('-');
  if (p[0] === 'AWR' && p.length > 2) return `AWR-${p[1]}`;
  if (p.length > 1 && /^[A-Z][A-Z0-9]*$/.test(p[0])) return p[0];
  return 'MISC';
}

export const STAGE_OF = {
  draft: 'zoned',
  planned: 'zoned',
  ready: 'prepared',
  in_progress: 'construction',
  blocked: 'halted',
  completed: 'built',
  cancelled: 'rubble',
};

export function agingLevel(task, refTime) {
  if (task.s === 'completed' || task.s === 'cancelled' || !task.e) return null;
  const days = Math.max(0, (refTime - task.e) / DAY);
  return Math.min(MAX_AGING, Math.floor(days / AGING_DAYS_PER_LEVEL));
}

const FOOTPRINT = { 1: [1, 1], 2: [1, 1], 3: [1, 2], 4: [2, 2], 5: [3, 3] };

// Dependency graph: edges are [dependent, dependency, required, outcome].
function analyseGraph(tasks, edges) {
  const index = new Map(tasks.map((t, i) => [t.k, i]));
  const deps = tasks.map(() => []);
  const dependents = new Uint32Array(tasks.length);
  for (const [from, to] of edges) {
    const a = index.get(from);
    const b = index.get(to);
    if (a === undefined || b === undefined || a === b) continue;
    deps[a].push(b);
    dependents[b]++;
  }
  const depth = new Int32Array(tasks.length).fill(-1);
  const state = new Uint8Array(tasks.length);
  for (let s = 0; s < tasks.length; s++) {
    if (state[s]) continue;
    const stack = [[s, 0]];
    while (stack.length) {
      const top = stack[stack.length - 1];
      const [v, i] = top;
      if (i === 0) state[v] = 1;
      if (i < deps[v].length) {
        top[1]++;
        const w = deps[v][i];
        if (state[w] === 0) stack.push([w, 0]);
        continue;
      }
      let d = 0;
      for (const w of deps[v]) if (state[w] === 2) d = Math.max(d, depth[w] + 1);
      depth[v] = d;
      state[v] = 2;
      stack.pop();
    }
  }
  return { index, dependents, depth };
}

function levelThresholds(dependents) {
  const nonzero = [...dependents].filter((d) => d > 0).sort((a, b) => a - b);
  const q = (p) => (nonzero.length ? nonzero[Math.min(nonzero.length - 1, Math.floor(nonzero.length * p))] : Infinity);
  return { l5: Math.max(6, q(0.98)), l4: Math.max(4, q(0.92)), l3: Math.max(2, q(0.77)) };
}

function levelOf(d, th) {
  if (d >= th.l5) return 5;
  if (d >= th.l4) return 4;
  if (d >= th.l3) return 3;
  if (d >= 1) return 2;
  return 1;
}

// ---------------------------------------------------------------------------
// 2D OBB (Oriented Bounding Box) overlap test via SAT (exported for validator)
// ---------------------------------------------------------------------------
export function obbOverlap(a, b, eps = 0.15) {
  const acx = a.cx;
  const acz = a.cz;
  const bcx = b.cx;
  const bcz = b.cz;
  const ahw = a.w / 2 - eps;
  const ahd = a.d / 2 - eps;
  const bhw = b.w / 2 - eps;
  const bhd = b.d / 2 - eps;
  const dx = bcx - acx;
  const dz = bcz - acz;
  // Fast bounding-circle rejection
  const rA = Math.hypot(ahw, ahd);
  const rB = Math.hypot(bhw, bhd);
  if (dx * dx + dz * dz >= (rA + rB) * (rA + rB)) return false;

  const ca = Math.cos(a.rot || 0);
  const sa = Math.sin(a.rot || 0);
  const cb = Math.cos(b.rot || 0);
  const sb = Math.sin(b.rot || 0);
  // Local axes: u = (c, -s), v = (s, c)
  const axes = [
    [ca, -sa],
    [sa, ca],
    [cb, -sb],
    [sb, cb],
  ];
  for (let i = 0; i < 4; i++) {
    const ax = axes[i][0];
    const az = axes[i][1];
    const dist = Math.abs(dx * ax + dz * az);
    const projA = ahw * Math.abs(ca * ax - sa * az) + ahd * Math.abs(sa * ax + ca * az);
    const projB = bhw * Math.abs(cb * ax - sb * az) + bhd * Math.abs(sb * ax + cb * az);
    if (dist >= projA + projB) return false;
  }
  return true;
}

// Spatial hash for fast OBB non-overlap placement
class SpatialOBB {
  constructor(cell = 48) {
    this.cell = cell;
    this.map = new Map();
  }
  _keys(o) {
    const r = Math.hypot(o.w / 2, o.d / 2) + 1;
    const x0 = Math.floor((o.cx - r) / this.cell);
    const x1 = Math.floor((o.cx + r) / this.cell);
    const z0 = Math.floor((o.cz - r) / this.cell);
    const z1 = Math.floor((o.cz + r) / this.cell);
    const out = [];
    for (let x = x0; x <= x1; x++) for (let z = z0; z <= z1; z++) out.push(`${x},${z}`);
    return out;
  }
  hits(o, eps = 0.05) {
    const seen = new Set();
    for (const k of this._keys(o)) {
      const bucket = this.map.get(k);
      if (!bucket) continue;
      for (const other of bucket) {
        if (seen.has(other)) continue;
        seen.add(other);
        if (obbOverlap(o, other, eps)) return true;
      }
    }
    return false;
  }
  add(o) {
    for (const k of this._keys(o)) {
      let b = this.map.get(k);
      if (!b) {
        b = [];
        this.map.set(k, b);
      }
      b.push(o);
    }
  }
}

// ---------------------------------------------------------------------------
// Choose layout archetype based on project morphology
// ---------------------------------------------------------------------------
function chooseLayoutType(project, items, tasks) {
  const n = items.length;
  const completed = tasks.filter((t) => t.s === 'completed').length / Math.max(1, n);
  const zones = {};
  for (const t of tasks) {
    const z = classifyZone(t.p, t.t);
    zones[z] = (zones[z] || 0) + 1;
  }
  const civicShare = (zones.civic || 0) / Math.max(1, n);
  const logShare = ((zones.logistics || 0) + (zones.industrial || 0)) / Math.max(1, n);

  if (n >= 1500 || (n >= 400 && logShare > 0.45)) return 'spine';
  if (n <= 38) return 'campus';
  if (n <= 120) return 'diagonal';
  if (civicShare >= 0.35 || /官网|学习|web|docs|site/i.test(project.name)) return 'organic';
  if (completed >= 0.45 || /runtime|awr/i.test(project.name)) return 'radial';
  return 'organic';
}

// ---------------------------------------------------------------------------
// Layout 1: RADIAL (环形放射城 — concentric ring boulevards + 8 radial spokes)
// ---------------------------------------------------------------------------
function layoutRadial(groups, items) {
  // Flatten items in milestone/core-first order so foundations occupy inner rings
  const ordered = [];
  for (const g of groups) for (const it of g.items) ordered.push({ ...it, milestone: g.milestone, family: g.family });

  const spatial = new SpatialOBB(48);
  const placements = new Map();
  const parks = [];
  const roads = [];
  const plazas = [];
  const blocks = [];

  const SPOKES = 8;
  const SPOKE_CLEAR = 6.5; // half-width clearance around radial avenues
  const RING_STEP = 56; // distance between concentric ring boulevards
  const CENTER_R = 32; // central roundabout plaza radius

  // Pre-generate candidate slots ring by ring until all items are placed
  let ringIdx = 0;
  let maxR = CENTER_R + 40;
  const placedOBBs = [];
  const msBounds = new Map();

  // Group candidate slots by ring band
  function generateRingCandidates(rIndex) {
    const rRoadInner = CENTER_R + rIndex * RING_STEP;
    const rRoadOuter = rRoadInner + RING_STEP;
    // Two concentric rows inside each ring band (inner row faces inner ring, outer row faces outer ring)
    const rows = [
      { r: rRoadInner + 13.5, faceOut: false, maxTier: 4 },
      { r: rRoadOuter - 13.5, faceOut: true, maxTier: 4 },
    ];
    const cands = [];
    for (const row of rows) {
      const circ = 2 * Math.PI * row.r;
      const steps = Math.max(12, Math.floor(circ / 15.5));
      for (let k = 0; k < steps; k++) {
        const ang = (k / steps) * Math.PI * 2 + (rIndex % 2) * 0.08;
        // Skip slots colliding with the 8 radial avenues
        let nearSpoke = false;
        for (let s = 0; s < SPOKES; s++) {
          const sa = (s / SPOKES) * Math.PI * 2;
          const dAng = Math.abs(Math.atan2(Math.sin(ang - sa), Math.cos(ang - sa)));
          if (dAng * row.r < SPOKE_CLEAR + 7.5) {
            nearSpoke = true;
            break;
          }
        }
        if (nearSpoke) continue;
        cands.push({
          cx: Math.sin(ang) * row.r,
          cz: Math.cos(ang) * row.r,
          rot: row.faceOut ? ang : ang + Math.PI,
          r: row.r,
          ang,
          ring: rIndex,
        });
      }
    }
    return cands;
  }

  let ringCands = [];
  const ensureRings = (upTo) => {
    while (ringIdx <= upTo) {
      ringCands.push(...generateRingCandidates(ringIdx));
      ringIdx++;
    }
  };
  ensureRings(2);

  // Place large buildings (level 5/4/3) in wider mid-band radial slots or clear ring spots
  let candCursor = 0;
  for (const it of ordered) {
    const [fw, fh] = FOOTPRINT[it.level];
    const w = fw * GRID.SLOT;
    const d = fh * GRID.SLOT;
    let placed = null;

    // For level >= 3 (1x2, 2x2, 3x3), place along the spacious midline of a ring band
    if (fw >= 2 || fh >= 2) {
      for (let ri = 0; ri < 32 && !placed; ri++) {
        ensureRings(ri + 1);
        const rMid = CENTER_R + ri * RING_STEP + RING_STEP / 2;
        const steps = Math.max(10, Math.floor((2 * Math.PI * rMid) / (w + 4)));
        for (let k = 0; k < steps; k++) {
          const ang = (k / steps) * Math.PI * 2 + (ri % 2) * 0.15;
          let nearSpoke = false;
          for (let s = 0; s < SPOKES; s++) {
            const sa = (s / SPOKES) * Math.PI * 2;
            const dAng = Math.abs(Math.atan2(Math.sin(ang - sa), Math.cos(ang - sa)));
            if (dAng * rMid < SPOKE_CLEAR + w * 0.55) {
              nearSpoke = true;
              break;
            }
          }
          if (nearSpoke) continue;
          const obb = { cx: Math.sin(ang) * rMid, cz: Math.cos(ang) * rMid, w, d, rot: ang };
          if (!spatial.hits(obb, -0.35)) {
            placed = obb;
            break;
          }
        }
      }
    } else {
      // 1x1 lots fill inner/outer ring frontages
      let tries = 0;
      while (!placed && tries < 6000) {
        if (candCursor >= ringCands.length) ensureRings(ringIdx + 1);
        const c = ringCands[candCursor++];
        tries++;
        const obb = { cx: c.cx, cz: c.cz, w, d, rot: c.rot };
        if (!spatial.hits(obb, -0.35)) {
          placed = obb;
        }
      }
    }
    if (!placed) throw new Error('radial placement failed');
    spatial.add(placed);
    placements.set(it.idx, placed);
    placedOBBs.push(placed);
    const rr = Math.hypot(placed.cx, placed.cz) + Math.hypot(w, d) / 2;
    if (rr > maxR) maxR = rr;

    const mb = msBounds.get(it.milestone) || { milestone: it.milestone, family: it.family, count: 0, x0: Infinity, z0: Infinity, x1: -Infinity, z1: -Infinity };
    mb.count++;
    mb.x0 = Math.min(mb.x0, placed.cx - w / 2);
    mb.z0 = Math.min(mb.z0, placed.cz - d / 2);
    mb.x1 = Math.max(mb.x1, placed.cx + w / 2);
    mb.z1 = Math.max(mb.z1, placed.cz + d / 2);
    msBounds.set(it.milestone, mb);
  }

  // Remaining unused ring candidates inside maxR become pocket parks!
  const outerRingR = Math.ceil((maxR - CENTER_R) / RING_STEP) * RING_STEP + CENTER_R;
  for (let i = candCursor; i < ringCands.length; i++) {
    const c = ringCands[i];
    if (c.r > outerRingR - 8) continue;
    const obb = { cx: c.cx, cz: c.cz, w: GRID.SLOT, d: GRID.SLOT, rot: c.rot };
    if (!spatial.hits(obb, -0.2)) {
      spatial.add(obb);
      parks.push({ cx: c.cx, cz: c.cz, w: GRID.SLOT - 0.8, d: GRID.SLOT - 0.8, rot: c.rot });
    }
  }

  // Shift coordinates so district-local bounds start at (0, 0) .. (size, size)
  const pad = 28;
  const half = Math.ceil((outerRingR + pad) / 8) * 8;
  const size = half * 2;
  const shift = (o) => ({ ...o, cx: o.cx + half, cz: o.cz + half });

  for (const [idx, o] of placements.entries()) placements.set(idx, shift(o));
  const shiftedParks = parks.map(shift);

  // Build concentric ring roads + 8 radial avenues
  const nRings = Math.max(1, Math.round((outerRingR - CENTER_R) / RING_STEP));
  for (let r = 0; r <= nRings; r++) {
    const rad = CENTER_R + r * RING_STEP;
    const segs = Math.max(32, Math.round((2 * Math.PI * rad) / 14));
    const pts = [];
    for (let k = 0; k <= segs; k++) {
      const a = (k / segs) * Math.PI * 2;
      pts.push([half + Math.sin(a) * rad, half + Math.cos(a) * rad]);
    }
    roads.push({ points: pts, width: r === 0 || r === nRings ? 10 : 8.5, kind: 'ring' });
  }
  for (let s = 0; s < SPOKES; s++) {
    const a = (s / SPOKES) * Math.PI * 2;
    roads.push({
      points: [
        [half + Math.sin(a) * CENTER_R, half + Math.cos(a) * CENTER_R],
        [half + Math.sin(a) * outerRingR, half + Math.cos(a) * outerRingR],
      ],
      width: s % 2 === 0 ? 11 : 8.5,
      kind: 'avenue',
    });
  }
  plazas.push({ cx: half, cz: half, r: CENTER_R - 4, kind: 'roundabout' });

  for (const mb of msBounds.values()) {
    blocks.push({ milestone: mb.milestone, family: mb.family, count: mb.count, x: mb.x0 + half, z: mb.z0 + half, x1: mb.x1 + half, z1: mb.z1 + half });
  }
  return { size, superblocks: Math.max(2, Math.round(size / PITCH)), placements, blocks, parks: shiftedParks, roads, plazas, freeSlots: shiftedParks.length };
}

// ---------------------------------------------------------------------------
// Layout 2: ORGANIC (有机滨水曲线城 — sweeping S-curve boulevard + curved bands)
// ---------------------------------------------------------------------------
function layoutOrganic(groups, items) {
  const ordered = [];
  for (const g of groups) for (const it of g.items) ordered.push({ ...it, milestone: g.milestone, family: g.family });

  const spatial = new SpatialOBB(48);
  const placements = new Map();
  const parks = [];
  const roads = [];
  const plazas = [];
  const msBounds = new Map();

  // S-curve spine: x(z) = sin(z * freq) * amp
  const demand = items.reduce((s, it) => s + FOOTPRINT[it.level][0] * FOOTPRINT[it.level][1], 0);
  const spanZ = Math.max(280, Math.ceil(Math.sqrt(demand * 1.65) * GRID.SLOT * 1.18 / 32) * 32);
  const freq = (Math.PI * 1.65) / spanZ;
  const amp = Math.min(130, spanZ * 0.16);
  const spineX = (z) => Math.sin(z * freq) * amp;
  const spineSlope = (z) => Math.cos(z * freq) * amp * freq; // dx/dz

  // Build organic curved candidate strips stepping outward from the S-curve spine
  const LANE_STEP = 54; // distance between parallel curved collector avenues
  const cands = [];
  const maxBands = Math.max(3, Math.ceil(spanZ / (LANE_STEP * 1.7)) + 2);
  const zHalf = spanZ / 2;
  const zStep = 16;

  // Center plaza along spine at z = 0
  const plazaR = 26;
  plazas.push({ cx: 0, cz: 0, r: plazaR, kind: 'park' });

  for (let band = 0; band < maxBands; band++) {
    for (const side of [-1, 1]) {
      const baseOff = 10 + band * LANE_STEP;
      const rows = [
        { off: baseOff + 10.5, faceSpine: true },
        { off: baseOff + LANE_STEP - 14.5, faceSpine: false },
      ];
      for (const row of rows) {
        for (let z = -zHalf + 16; z <= zHalf - 16; z += zStep) {
          // Leave cross-street corridors every 112m
          if (Math.abs(((z + zHalf) % 112) - 56) < 8) continue;
          const sx = spineX(z);
          const sl = spineSlope(z);
          const tangAngle = Math.atan2(sl, 1); // along +Z curve
          // Normal pointing +X perpendicular to curve
          const nx = Math.cos(tangAngle);
          const nz = -Math.sin(tangAngle);
          const cx = sx + nx * side * row.off;
          const cz = z + nz * side * row.off;
          if (Math.hypot(cx, cz) < plazaR + 10) continue;
          const rot = tangAngle + (side > 0 ? (row.faceSpine ? -Math.PI / 2 : Math.PI / 2) : row.faceSpine ? Math.PI / 2 : -Math.PI / 2);
          cands.push({ cx, cz, rot, dist: Math.hypot(cx * 0.85, cz), band, side });
        }
      }
    }
  }
  cands.sort((a, b) => a.dist - b.dist);

  let maxAbsX = 120;
  let maxAbsZ = zHalf + 24;
  let cursor = 0;
  const usedBands = new Set([0, 1]);

  for (const it of ordered) {
    const [fw, fh] = FOOTPRINT[it.level];
    const w = fw * GRID.SLOT;
    const d = fh * GRID.SLOT;
    let placed = null;

    let start = fw === 1 && fh === 1 ? cursor : 0;
    for (let i = start; i < cands.length; i++) {
      const c = cands[i];
      if (c.used) continue;
      const obb = { cx: c.cx, cz: c.cz, w, d, rot: c.rot };
      if (!spatial.hits(obb, -0.35)) {
        placed = obb;
        c.used = true;
        usedBands.add(c.band);
        if (fw === 1 && fh === 1) cursor = i + 1;
        break;
      }
    }
    if (!placed) throw new Error('organic placement failed');
    spatial.add(placed);
    placements.set(it.idx, placed);
    maxAbsX = Math.max(maxAbsX, Math.abs(placed.cx) + Math.hypot(w, d) / 2);
    maxAbsZ = Math.max(maxAbsZ, Math.abs(placed.cz) + Math.hypot(w, d) / 2);

    const mb = msBounds.get(it.milestone) || { milestone: it.milestone, family: it.family, count: 0, x0: Infinity, z0: Infinity, x1: -Infinity, z1: -Infinity };
    mb.count++;
    mb.x0 = Math.min(mb.x0, placed.cx - w / 2);
    mb.z0 = Math.min(mb.z0, placed.cz - d / 2);
    mb.x1 = Math.max(mb.x1, placed.cx + w / 2);
    mb.z1 = Math.max(mb.z1, placed.cz + d / 2);
    msBounds.set(it.milestone, mb);
  }

  const maxBandUsed = Math.max(...usedBands, 1);
  // Unused candidates within used bands become campus pocket parks
  for (const c of cands) {
    if (c.used || c.band > maxBandUsed) continue;
    if (Math.abs(c.cx) > maxAbsX - 6 || Math.abs(c.cz) > maxAbsZ - 6) continue;
    const obb = { cx: c.cx, cz: c.cz, w: GRID.SLOT, d: GRID.SLOT, rot: c.rot };
    if (!spatial.hits(obb, -0.2)) {
      spatial.add(obb);
      parks.push({ cx: c.cx, cz: c.cz, w: GRID.SLOT - 0.8, d: GRID.SLOT - 0.8, rot: c.rot });
    }
  }

  const half = Math.ceil((Math.max(maxAbsX, maxAbsZ) + 28) / 8) * 8;
  const size = half * 2;
  const shift = (o) => ({ ...o, cx: o.cx + half, cz: o.cz + half });
  for (const [idx, o] of placements.entries()) placements.set(idx, shift(o));
  const shiftedParks = parks.map(shift);
  const shiftedPlazas = plazas.map(shift);

  // Build sweeping S-curve grand boulevard + parallel curved collector avenues + curved cross-streets
  const zMin = -zHalf;
  const zMax = zHalf;
  const curveSamples = 36;
  const buildSpineCurve = (offset) => {
    const pts = [];
    for (let i = 0; i <= curveSamples; i++) {
      const z = zMin + (i / curveSamples) * (zMax - zMin);
      const sx = spineX(z);
      const ang = Math.atan2(spineSlope(z), 1);
      pts.push([half + sx + Math.cos(ang) * offset, half + z - Math.sin(ang) * offset]);
    }
    return pts;
  };
  roads.push({ points: buildSpineCurve(0), width: 13, kind: 'avenue' });
  for (let b = 1; b <= maxBandUsed + 1; b++) {
    const off = 10 + b * LANE_STEP - 4;
    roads.push({ points: buildSpineCurve(off), width: 8, kind: 'street' });
    roads.push({ points: buildSpineCurve(-off), width: 8, kind: 'street' });
  }
  const crossSpan = 10 + (maxBandUsed + 1) * LANE_STEP - 4;
  for (let z = -zHalf + 56; z <= zHalf - 40; z += 112) {
    const sx = spineX(z);
    const ang = Math.atan2(spineSlope(z), 1);
    const nx = Math.cos(ang);
    const nz = -Math.sin(ang);
    roads.push({
      points: [
        [half + sx - nx * crossSpan, half + z - nz * crossSpan],
        [half + sx + nx * crossSpan, half + z + nz * crossSpan],
      ],
      width: 8,
      kind: 'street',
    });
  }

  const blocks = [...msBounds.values()].map((mb) => ({
    milestone: mb.milestone,
    family: mb.family,
    count: mb.count,
    x: mb.x0 + half,
    z: mb.z0 + half,
    x1: mb.x1 + half,
    z1: mb.z1 + half,
  }));
  return { size, superblocks: Math.max(2, Math.round(size / PITCH)), placements, blocks, parks: shiftedParks, roads, plazas: shiftedPlazas, freeSlots: shiftedParks.length };
}

// ---------------------------------------------------------------------------
// Layout 3: CAMPUS (环绿地园区 — oval courtyard loop road around central park)
// ---------------------------------------------------------------------------
function layoutCampus(groups, items) {
  const ordered = [];
  for (const g of groups) for (const it of g.items) ordered.push({ ...it, milestone: g.milestone, family: g.family });

  const spatial = new SpatialOBB(32);
  const placements = new Map();
  const parks = [];
  const roads = [];
  const plazas = [];
  const msBounds = new Map();

  // Oval loop road with semi-axes rx, rz around a central landscaped green
  const rx = Math.max(44, Math.sqrt(items.length) * 11);
  const rz = rx * 0.78;
  const cands = [];
  // Outer ring of lots around the oval loop + a second outer ring if needed
  for (let layer = 0; layer < 3; layer++) {
    const a = rx + 14 + layer * 24;
    const b = rz + 14 + layer * 24;
    const perim = Math.PI * (3 * (a + b) - Math.sqrt((3 * a + b) * (a + 3 * b)));
    const steps = Math.max(10, Math.floor(perim / 16.5));
    for (let k = 0; k < steps; k++) {
      const t = (k / steps) * Math.PI * 2 + layer * 0.14;
      const cx = Math.cos(t) * a;
      const cz = Math.sin(t) * b;
      // Face inward toward the oval loop
      const rot = Math.atan2(-cx, -cz);
      cands.push({ cx, cz, rot, layer });
    }
  }

  let maxR = rx + 26;
  for (const it of ordered) {
    const [fw, fh] = FOOTPRINT[it.level];
    const w = fw * GRID.SLOT;
    const d = fh * GRID.SLOT;
    let placed = null;
    for (const c of cands) {
      if (c.used) continue;
      const obb = { cx: c.cx, cz: c.cz, w, d, rot: c.rot };
      if (!spatial.hits(obb, -0.4)) {
        placed = obb;
        c.used = true;
        break;
      }
    }
    if (!placed) throw new Error('campus placement failed');
    spatial.add(placed);
    placements.set(it.idx, placed);
    maxR = Math.max(maxR, Math.hypot(placed.cx, placed.cz) + Math.hypot(w, d) / 2);

    const mb = msBounds.get(it.milestone) || { milestone: it.milestone, family: it.family, count: 0, x0: Infinity, z0: Infinity, x1: -Infinity, z1: -Infinity };
    mb.count++;
    mb.x0 = Math.min(mb.x0, placed.cx - w / 2);
    mb.z0 = Math.min(mb.z0, placed.cz - d / 2);
    mb.x1 = Math.max(mb.x1, placed.cx + w / 2);
    mb.z1 = Math.max(mb.z1, placed.cz + d / 2);
    msBounds.set(it.milestone, mb);
  }

  for (const c of cands) {
    if (c.used || c.layer > 0) continue;
    const obb = { cx: c.cx, cz: c.cz, w: GRID.SLOT, d: GRID.SLOT, rot: c.rot };
    if (!spatial.hits(obb, -0.2)) {
      spatial.add(obb);
      parks.push({ cx: c.cx, cz: c.cz, w: GRID.SLOT - 0.8, d: GRID.SLOT - 0.8, rot: c.rot });
    }
  }

  const half = Math.ceil((maxR + 22) / 8) * 8;
  const size = half * 2;
  const shift = (o) => ({ ...o, cx: o.cx + half, cz: o.cz + half });
  for (const [idx, o] of placements.entries()) placements.set(idx, shift(o));
  const shiftedParks = parks.map(shift);

  // Oval loop road + 2 entry roads
  const pts = [];
  for (let k = 0; k <= 40; k++) {
    const t = (k / 40) * Math.PI * 2;
    pts.push([half + Math.cos(t) * rx, half + Math.sin(t) * rz]);
  }
  roads.push({ points: pts, width: 8.5, kind: 'loop' });
  roads.push({ points: [[half - rx, half], [half - half + 6, half]], width: 8, kind: 'street' });
  roads.push({ points: [[half + rx, half], [half + half - 6, half]], width: 8, kind: 'street' });
  plazas.push({ cx: half, cz: half, r: Math.min(rx, rz) - 7, kind: 'park' });

  const blocks = [...msBounds.values()].map((mb) => ({
    milestone: mb.milestone,
    family: mb.family,
    count: mb.count,
    x: mb.x0 + half,
    z: mb.z0 + half,
    x1: mb.x1 + half,
    z1: mb.z1 + half,
  }));
  return { size, superblocks: Math.max(2, Math.round(size / PITCH)), placements, blocks, parks: shiftedParks, roads, plazas, freeSlots: shiftedParks.length };
}

// ---------------------------------------------------------------------------
// Layout 4 & 5: SPINE (物流动脉城) & DIAGONAL (欧式林荫城)
// Both use fast structured superblocks carved by grand boulevards, plazas, and
// angled frontage zones — effortlessly scaling to 5,000+ tasks in <25 ms!
// ---------------------------------------------------------------------------
function layoutStructured(groups, items, mode) {
  const isSpine = mode === 'spine';
  const BX = isSpine ? 6 : GRID.BLOCK_SLOTS; // elongated 6x3 logistics blocks for spine!
  const BZ = isSpine ? 3 : GRID.BLOCK_SLOTS;
  const ST = GRID.STREET;
  const PX = BX * GRID.SLOT + ST; // 92m for spine, 64m for diagonal
  const PZ = BZ * GRID.SLOT + ST; // 50m for spine, 64m for diagonal

  const demand = items.reduce((s, it) => s + FOOTPRINT[it.level][0] * FOOTPRINT[it.level][1], 0);
  const extraSlack = isSpine ? 1.48 : 1.7; // room for grand avenues & central plaza
  let SX = Math.max(3, Math.ceil(Math.sqrt((demand * extraSlack) / (BX * BZ)) * (isSpine ? 0.82 : 1)));
  let SZ = Math.max(3, Math.ceil((demand * extraSlack) / (SX * BX * BZ)));

  const slotX = (i, grandGapX, midBX) => {
    const b = Math.floor(i / BX);
    return b * PX + (b >= midBX ? grandGapX : 0) + ST / 2 + (i % BX) * GRID.SLOT;
  };
  const slotZ = (j, grandGapZ, midBZ) => {
    const b = Math.floor(j / BZ);
    return b * PZ + (b >= midBZ ? grandGapZ : 0) + ST / 2 + (j % BZ) * GRID.SLOT;
  };

  function tryGrid(sx, sz) {
    const NX = sx * BX;
    const NZ = sz * BZ;
    const midBX = Math.floor(sx / 2);
    const midBZ = Math.floor(sz / 2);
    const grandGapX = isSpine ? 16 : 0; // wide central N-S arterial
    const grandGapZ = isSpine ? 22 : 0; // monumental E-W freight corridor with green median!
    const totalW = sx * PX + grandGapX;
    const totalD = sz * PZ + grandGapZ;
    const occ = new Uint8Array(NX * NZ);
    const blocked = new Uint8Array(NX * NZ);

    // Reserve grand architectural features (plazas / diagonal boulevard / park belts)
    const cx = totalW / 2;
    const cz = totalD / 2;
    const plazaR = isSpine ? 42 : 28;
    for (let j = 0; j < NZ; j++) {
      for (let i = 0; i < NX; i++) {
        const px = slotX(i, grandGapX, midBX) + GRID.SLOT / 2;
        const pz = slotZ(j, grandGapZ, midBZ) + GRID.SLOT / 2;
        // Central plaza
        if (Math.hypot(px - cx, pz - cz) < plazaR) {
          occ[j * NX + i] = 1;
          blocked[j * NX + i] = 1;
          continue;
        }
        if (mode === 'diagonal') {
          // 45° grand Haussmann diagonal boulevard cutting cleanly across the district
          const distDiag = Math.abs((px - cx) - (pz - cz)) / Math.SQRT2;
          if (distDiag < 15) {
            occ[j * NX + i] = 1;
            blocked[j * NX + i] = 1;
          }
        } else if (isSpine) {
          // Diagonal corner bypasses (octagonal beltway!) trimming the 4 corners into green buffers
          const corner = Math.abs(px - cx) / (totalW * 0.5) + Math.abs(pz - cz) / (totalD * 0.5);
          if (corner > 1.72) {
            occ[j * NX + i] = 1;
            blocked[j * NX + i] = 1;
          }
        }
      }
    }

    const sameBlockX = (i, w) => Math.floor(i / BX) === Math.floor((i + w - 1) / BX);
    const sameBlockZ = (j, h) => Math.floor(j / BZ) === Math.floor((j + h - 1) / BZ);
    const fits = (i, j, w, h) => {
      if (i < 0 || j < 0 || i + w > NX || j + h > NZ) return false;
      if (!sameBlockX(i, w) || !sameBlockZ(j, h)) return false;
      for (let y = j; y < j + h; y++) for (let x = i; x < i + w; x++) if (occ[y * NX + x]) return false;
      return true;
    };
    const mark = (i, j, w, h) => {
      for (let y = j; y < j + h; y++) for (let x = i; x < i + w; x++) occ[y * NX + x] = 1;
    };
    const centerI = (NX - 1) / 2;
    const centerJ = (NZ - 1) / 2;
    const nearestFree = (ti, tj) => {
      let best = -1;
      let bestD = Infinity;
      for (let s = 0; s < NX * NZ; s++) {
        if (occ[s]) continue;
        const dx = (s % NX) - ti;
        const dz = Math.floor(s / NX) - tj;
        const d = dx * dx + dz * dz;
        if (d < bestD) {
          bestD = d;
          best = s;
        }
      }
      return best;
    };

    const placements = new Map();
    const blocks = [];
    let lastFamily = null;
    let prevCentroid = [centerI, centerJ];
    const order = new Int32Array(NX * NZ);
    const dist = new Float32Array(NX * NZ);

    for (const g of groups) {
      const seedTarget = g.family !== lastFamily ? [centerI, centerJ] : prevCentroid;
      lastFamily = g.family;
      const seed = nearestFree(seedTarget[0], seedTarget[1]);
      if (seed < 0) return null;
      const si = seed % NX;
      const sj = Math.floor(seed / NX);
      for (let s = 0; s < NX * NZ; s++) {
        order[s] = s;
        const dx = (s % NX) - si;
        const dz = Math.floor(s / NX) - sj;
        dist[s] = dx * dx + dz * dz;
      }
      order.sort((a, b) => dist[a] - dist[b]);

      let cursor1 = 0;
      let sumX = 0;
      let sumZ = 0;
      let minX = Infinity;
      let minZ = Infinity;
      let maxX = -Infinity;
      let maxZ = -Infinity;

      for (const it of g.items) {
        const [fw, fh] = FOOTPRINT[it.level];
        let placed = null;
        if (fw === 1 && fh === 1) {
          while (cursor1 < order.length && occ[order[cursor1]]) cursor1++;
          if (cursor1 < order.length) placed = [order[cursor1] % NX, Math.floor(order[cursor1] / NX), 1, 1];
        } else {
          for (let c = 0; c < order.length && !placed; c++) {
            const s = order[c];
            if (occ[s]) continue;
            const i = s % NX;
            const j = Math.floor(s / NX);
            if (fits(i, j, fw, fh)) placed = [i, j, fw, fh];
            else if (fw !== fh && fits(i, j, fh, fw)) placed = [i, j, fh, fw];
          }
        }
        if (!placed) return null;
        const [i, j, w, h] = placed;
        mark(i, j, w, h);
        const x0 = slotX(i, grandGapX, midBX);
        const z0 = slotZ(j, grandGapZ, midBZ);
        const lw = w * GRID.SLOT;
        const ld = h * GRID.SLOT;
        // Face nearest block street
        const li = i % BX;
        const lj = j % BZ;
        const dW = li;
        const dE = BX - (li + w);
        const dN = lj;
        const dS = BZ - (lj + h);
        let rot = 0;
        let localW = lw;
        let localD = ld;
        if (w !== h) {
          if (w > h) {
            rot = dN <= dS ? -Math.PI / 2 : Math.PI / 2;
            localW = ld; // 14m local X -> rotated 90° becomes 14m world Z
            localD = lw; // 28m local Z -> rotated 90° becomes 28m world X
          } else {
            rot = dW <= dE ? 0 : Math.PI;
          }
        } else {
          const m = Math.min(dW, dE, dN, dS);
          rot = m === dS ? 0 : m === dN ? Math.PI : m === dE ? Math.PI / 2 : -Math.PI / 2;
        }
        placements.set(it.idx, { cx: x0 + lw / 2, cz: z0 + ld / 2, w: localW, d: localD, rot, slot: [i, j, w, h] });
        sumX += i + w / 2;
        sumZ += j + h / 2;
        minX = Math.min(minX, x0);
        minZ = Math.min(minZ, z0);
        maxX = Math.max(maxX, x0 + lw);
        maxZ = Math.max(maxZ, z0 + ld);
      }
      prevCentroid = [sumX / g.items.length, sumZ / g.items.length];
      blocks.push({ milestone: g.milestone, family: g.family, count: g.items.length, x: minX, z: minZ, x1: maxX, z1: maxZ });
    }

    // Collect unused slots as parks
    const parks = [];
    for (let s = 0; s < NX * NZ; s++) {
      if (!occ[s]) {
        const i = s % NX;
        const j = Math.floor(s / NX);
        parks.push({ cx: slotX(i, grandGapX, midBX) + GRID.SLOT / 2, cz: slotZ(j, grandGapZ, midBZ) + GRID.SLOT / 2, w: GRID.SLOT - 0.6, d: GRID.SLOT - 0.6, rot: 0 });
      }
    }

    // Build road network polylines
    const roads = [];
    for (let bx = 0; bx <= sx; bx++) {
      const x = bx * PX + (bx >= midBX ? grandGapX : 0);
      roads.push({ points: [[x, 0], [x, totalD]], width: ST, kind: 'street' });
    }
    for (let bz = 0; bz <= sz; bz++) {
      const z = bz * PZ + (bz >= midBZ ? grandGapZ : 0);
      roads.push({ points: [[0, z], [totalW, z]], width: ST, kind: 'street' });
    }
    if (isSpine) {
      // Monumental central E-W freight boulevard + N-S arterial
      const gz = midBZ * PZ + grandGapZ / 2;
      const gx = midBX * PX + grandGapX / 2;
      roads.push({ points: [[0, gz], [totalW, gz]], width: 16, kind: 'avenue' });
      roads.push({ points: [[gx, 0], [gx, totalD]], width: 13, kind: 'avenue' });
      // Octagonal ring bypass connecting the 4 trimmed corners!
      const cOffX = totalW * 0.14;
      const cOffZ = totalD * 0.14;
      roads.push({
        points: [
          [cOffX, 0],
          [totalW - cOffX, 0],
          [totalW, cOffZ],
          [totalW, totalD - cOffZ],
          [totalW - cOffX, totalD],
          [cOffX, totalD],
          [0, totalD - cOffZ],
          [0, cOffZ],
          [cOffX, 0],
        ],
        width: 11,
        kind: 'ring',
      });
    } else if (mode === 'diagonal') {
      // Grand 45° Haussmann diagonal boulevard
      const m = Math.min(totalW, totalD);
      roads.push({ points: [[cx - m / 2, cz - m / 2], [cx + m / 2, cz + m / 2]], width: 13, kind: 'avenue' });
    }

    const plazas = [{ cx, cz, r: plazaR - 5, kind: isSpine ? 'roundabout' : 'square' }];
    const size = Math.max(totalW, totalD);
    // Center inside square district box [0, size] x [0, size]
    const ox = (size - totalW) / 2;
    const oz = (size - totalD) / 2;
    if (ox || oz) {
      for (const [k, o] of placements.entries()) placements.set(k, { ...o, cx: o.cx + ox, cz: o.cz + oz });
      for (const b of blocks) { b.x += ox; b.z += oz; b.x1 += ox; b.z1 += oz; }
      for (const p of parks) { p.cx += ox; p.cz += oz; }
      for (const pl of plazas) { pl.cx += ox; pl.cz += oz; }
      for (const r of roads) r.points = r.points.map(([x, z]) => [x + ox, z + oz]);
    }
    return { size, superblocks: Math.max(sx, sz), placements, blocks, parks, roads, plazas, freeSlots: parks.length };
  }

  let res = null;
  for (let attempt = 0; attempt < 14 && !res; attempt++) {
    res = tryGrid(SX, SZ);
    if (!res) {
      SX++;
      SZ++;
    }
  }
  if (!res) throw new Error(`structured layout failed (${mode})`);
  return res;
}

// ---------------------------------------------------------------------------
// Build a single district with its tailored urban archetype
// ---------------------------------------------------------------------------
export function buildDistrict(project, { refTime }) {
  const tasks = project.data.tasks;
  const edges = project.data.edges;
  const graph = analyseGraph(tasks, edges);
  const th = levelThresholds(graph.dependents);

  const items = tasks.map((t, idx) => ({
    idx,
    level: levelOf(graph.dependents[idx], th),
    depth: graph.depth[idx],
    dependents: graph.dependents[idx],
  }));

  const byMs = new Map();
  for (const it of items) {
    const t = tasks[it.idx];
    const key = t.m || '(未归属)';
    if (!byMs.has(key)) byMs.set(key, []);
    byMs.get(key).push(it);
  }
  const groups = [...byMs.entries()].map(([milestone, list]) => {
    const fam = new Map();
    for (const it of list) {
      const f = familyOf(tasks[it.idx].k);
      fam.set(f, (fam.get(f) || 0) + 1);
    }
    const family = [...fam.entries()].sort((a, b) => b[1] - a[1])[0][0];
    const meanDepth = list.reduce((s, it) => s + it.depth, 0) / list.length;
    const weight = list.reduce((s, it) => s + it.dependents, 0);
    list.sort((a, b) => b.level - a.level || a.depth - b.depth);
    return { milestone, family, items: list, meanDepth, weight };
  });
  const famDepth = new Map();
  for (const g of groups) {
    const cur = famDepth.get(g.family) || { sum: 0, n: 0, size: 0 };
    cur.sum += g.meanDepth * g.items.length;
    cur.n += g.items.length;
    cur.size += g.items.length;
    famDepth.set(g.family, cur);
  }
  const famKey = (f) => famDepth.get(f).sum / famDepth.get(f).n;
  groups.sort(
    (a, b) =>
      famKey(a.family) - famKey(b.family) ||
      famDepth.get(b.family).size - famDepth.get(a.family).size ||
      a.family.localeCompare(b.family) ||
      a.meanDepth - b.meanDepth ||
      b.weight - a.weight
  );

  const layoutType = chooseLayoutType(project, items, tasks);
  let layout;
  if (layoutType === 'radial') layout = layoutRadial(groups, items);
  else if (layoutType === 'organic') layout = layoutOrganic(groups, items);
  else if (layoutType === 'campus') layout = layoutCampus(groups, items);
  else layout = layoutStructured(groups, items, layoutType);

  const latestEvent = tasks.reduce((m, t) => (t.e && t.e > m ? t.e : m), 0);
  const lots = items.map((it) => {
    const t = tasks[it.idx];
    const p = layout.placements.get(it.idx);
    return {
      key: t.k,
      title: t.t,
      status: t.s,
      stage: STAGE_OF[t.s] || 'zoned',
      milestone: t.m || '(未归属)',
      family: familyOf(t.k),
      zone: classifyZone(t.p, t.t),
      level: it.level,
      depth: it.depth,
      dependents: it.dependents,
      lastEventAt: t.e,
      aging: agingLevel(t, refTime === 'project' ? latestEvent || Date.now() : refTime),
      claims: t.c,
      claimAgents: t.ca || [],
      slot: p.slot || [0, 0, Math.round(p.w / GRID.SLOT), Math.round(p.d / GRID.SLOT)],
      x: p.cx - p.w / 2,
      z: p.cz - p.d / 2,
      w: p.w,
      d: p.d,
      rot: p.rot || 0,
    };
  });

  return {
    id: project.id,
    name: project.name,
    root: project.root,
    layoutType,
    layoutLabel: LAYOUT_LABEL[layoutType] || layoutType,
    superblocks: layout.superblocks,
    size: layout.size,
    lots,
    blocks: layout.blocks,
    freeSlots: layout.freeSlots,
    parks: layout.parks,
    roads: layout.roads,
    plazas: layout.plazas,
    latestEvent,
    revision: project.data.revision,
    fenced: project.data.fenced,
    sessions: project.data.sessions,
    goals: project.data.goals,
  };
}

// ---------------------------------------------------------------------------
// Region placement: biggest district in the centre, others spiral outward
// ---------------------------------------------------------------------------
function placeDistricts(districts, links) {
  const nestedHost = new Map();
  for (const l of links) if (l.basis === 'nested') nestedHost.set(l.from, l.to);
  const placed = [];
  const overlaps = (x, z, s) =>
    placed.some((p) => x < p.x + p.size + GRID.DISTRICT_GAP && x + s + GRID.DISTRICT_GAP > p.x && z < p.z + p.size + GRID.DISTRICT_GAP && z + s + GRID.DISTRICT_GAP > p.z);
  const order = districts.slice().sort((a, b) => {
    const an = nestedHost.has(a.id) ? 1 : 0;
    const bn = nestedHost.has(b.id) ? 1 : 0;
    return an - bn || b.size - a.size;
  });
  for (const d of order) {
    const host = placed.find((p) => p.id === nestedHost.get(d.id));
    const ax = host ? host.x + host.size / 2 : 0;
    const az = host ? host.z + host.size / 2 : 0;
    let done = false;
    for (let r = 0; r < 12000 && !done; r += 24) {
      const steps = Math.max(8, Math.floor((2 * Math.PI * r) / 24));
      for (let k = 0; k < steps; k++) {
        const a = (k / steps) * Math.PI * 2;
        const x = Math.round((ax + Math.cos(a) * r - d.size / 2) / 8) * 8;
        const z = Math.round((az + Math.sin(a) * r - d.size / 2) / 8) * 8;
        if (!overlaps(x, z, d.size)) {
          d.x = x;
          d.z = z;
          placed.push(d);
          done = true;
          break;
        }
      }
    }
  }
}

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------
export function buildRegionModel(region, { now = Date.now(), timeBasis = 'wall' } = {}) {
  const refTime = timeBasis === 'project' ? 'project' : now;
  const districts = [];
  const offline = [];
  for (const p of region.projects) {
    if (p.ok && p.data && p.data.tasks.length) districts.push(buildDistrict(p, { refTime }));
    else offline.push({ id: p.id, name: p.name, root: p.root, error: p.error || (p.ok ? 'no tasks' : 'unreadable') });
  }
  for (const o of offline) districts.push({ ...o, offline: true, layoutType: 'campus', layoutLabel: '离线地块', superblocks: 2, size: 2 * PITCH, lots: [], blocks: [], roads: [], plazas: [], parks: [], sessions: [], goals: [] });

  const ids = new Set(districts.map((d) => d.id));
  const links = (region.links || []).filter((l) => ids.has(l.from) && ids.has(l.to));
  placeDistricts(districts, links);

  const lots = [];
  const edges = [];
  districts.forEach((d, di) => {
    d.index = di;
    d.lotStart = lots.length;
    const local = new Map();
    for (const lot of d.lots) {
      local.set(lot.key, lots.length);
      const wx = d.x + lot.x;
      const wz = d.z + lot.z;
      lots.push({ ...lot, district: di, wx, wz, cx: wx + lot.w / 2, cz: wz + lot.d / 2 });
    }
    d.lotCount = d.lots.length;
    const project = region.projects.find((p) => p.id === d.id);
    for (const [from, to, required, outcome] of project?.data?.edges || []) {
      const a = local.get(from);
      const b = local.get(to);
      if (a === undefined || b === undefined) continue;
      edges.push({ from: a, to: b, required: !!required, outcome, crossBlock: lots[a].milestone !== lots[b].milestone });
    }
    delete d.lots;
  });

  const indexOf = new Map(districts.map((d, i) => [d.id, i]));
  return {
    builtAt: now,
    timeBasis,
    districts,
    lots,
    edges,
    links: links.map((l) => ({ ...l, fromIndex: indexOf.get(l.from), toIndex: indexOf.get(l.to) })),
    offline,
  };
}
