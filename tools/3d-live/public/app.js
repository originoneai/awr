import * as THREE from 'three';
import { OrbitControls } from 'three/addons/controls/OrbitControls.js';
import { GLTFLoader } from 'three/addons/loaders/GLTFLoader.js';
import { mergeGeometries } from 'three/addons/utils/BufferGeometryUtils.js';
import {
  TIME_PRESETS,
  QUALITY_LEVELS,
  cityUniforms,
  SkySystem,
  createLights,
  applyLights,
  RenderPipeline,
  setNightFactor,
  createGrassTexture,
  createRoadTexture,
  createCrosswalkTexture,
  createPavingTexture,
  createWaterMaterial,
  createBuildingMaterial,
  materialClassOf,
} from './engine.js';
import { buildRegionModel, agingLevel, ZONE_LABEL, GRID, PITCH, MAX_AGING } from './city-model.js';
import { createTerrainField } from './terrain.js';

// ============================================================================
// Constants & semantic tables
// ============================================================================
const ZONE_COLOR = {
  residential: 0x43a047,
  commercial: 0x1e88e5,
  office: 0x00acc1,
  industrial: 0xfbc02d,
  utility: 0xf4511e,
  civic: 0x8e24aa,
  logistics: 0x8d6e63,
  temporary: 0x9e9e9e,
};
const ZONE_PREFIX = { residential: 'res', commercial: 'com', office: 'off', industrial: 'ind', utility: 'utl', civic: 'civ', logistics: 'log', temporary: 'tmp' };
const TIER_OF_LEVEL = { 1: 's', 2: 's', 3: 'm', 4: 'l', 5: 'xl' };
const VARIANTS = { s: 3, m: 2, l: 2, xl: 1 };
const STATUS_LABEL = { completed: '已竣工', in_progress: '施工中', blocked: '停工', ready: '待开工', planned: '规划中', draft: '草稿', cancelled: '已取消' };
const STAGE_LABEL = { built: '竣工建筑', construction: '工地施工', halted: '停工工地', prepared: '平整待建', zoned: '规划地块', rubble: '拆除瓦砾' };
const MODE_LABEL = { highway: '高速公路', rail: '高铁', metro: '🚇 地铁', flight: '航线' };
const AGENT_PROFILES = {
  claude: { key: 'claude', label: 'Claude 工程师', pool: 'agent_claude', arm: 'arm_claude', color: '#ea580c' },
  gemini: { key: 'gemini', label: 'Gemini 工程师', pool: 'agent_gemini', arm: 'arm_gemini', color: '#2563eb' },
  codex: { key: 'codex', label: 'Codex 工程师', pool: 'agent_codex', arm: 'arm_codex', color: '#059669' },
  generic: { key: 'generic', label: 'Agent 施工员', pool: 'worker', arm: 'arm_generic', color: '#d97706' },
};

function agentProfileFor(lot, dist) {
  // Check real AWR claimAgents and active district sessions for this task
  let raw = (lot.claimAgents || [])[0] || '';
  if (!raw && dist?.sessions?.length) {
    const match = dist.sessions.find((s) => s.w === lot.key && s.a) || dist.sessions.find((s) => s.s === 'active' && s.a);
    if (match) raw = match.a;
  }
  const low = String(raw).toLowerCase();
  if (/claude|anthropic|sonnet|opus/i.test(low)) return { ...AGENT_PROFILES.claude, rawAgent: raw };
  if (/gemini|antigravity|agy|google/i.test(low)) return { ...AGENT_PROFILES.gemini, rawAgent: raw };
  if (/codex|openai|gpt|o1|o3/i.test(low)) return { ...AGENT_PROFILES.codex, rawAgent: raw };
  // Deterministic model team assignment when task has no explicit agent_id
  const h = hashN(lot.uid, 91);
  const pick = h < 0.34 ? AGENT_PROFILES.gemini : h < 0.67 ? AGENT_PROFILES.claude : AGENT_PROFILES.codex;
  return { ...pick, rawAgent: raw || `${pick.key}-agent` };
}
const MODE_COLOR = { highway: '#d97706', rail: '#2563eb', metro: '#7c3aed', flight: '#0891b2' };
const AGING_COLORS = ['#22c55e', '#4ade80', '#a3e635', '#facc15', '#fbbf24', '#f59e0b', '#f97316', '#ef4444', '#dc2626', '#b91c1c', '#7f1d1d'];
const BASE_Y = 0.13;
const LOT_Y = 0.16;
const HOT_AGING = 2;

const hash = (str) => {
  let h = 2166136261;
  for (let i = 0; i < str.length; i++) {
    h ^= str.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  return (h >>> 0) / 4294967295;
};
const hashN = (str, n) => hash(`${str}#${n}`);

const $ = (id) => document.getElementById(id);
const dom = {
  canvas: $('scene-canvas'),
  labels: $('label-layer'),
  tip: $('hover-tip'),
  hud: $('hud-layer'),
  livePill: $('live-pill'),
  livePillText: $('live-pill-text'),
  subtitle: $('region-subtitle'),
  regionMeta: $('region-meta'),
  ring: $('ring-progress'),
  pct: $('completion-pct'),
  totalTasks: $('total-tasks'),
  totalSub: $('total-sub'),
  totalLinks: $('total-links'),
  cntConstruction: $('cnt-construction'),
  cntBuilt: $('cnt-built'),
  cntPending: $('cnt-pending'),
  cntHalted: $('cnt-halted'),
  districtList: $('district-list'),
  districtMeta: $('district-meta'),
  hiddenStrip: $('hidden-strip'),
  btnManageProjects: $('btn-manage-projects'),
  projectModal: $('project-modal'),
  btnCloseModal: $('btn-close-modal'),
  btnDoneModal: $('btn-done-modal'),
  btnFilterAll: $('btn-filter-all'),
  btnFilterOnline: $('btn-filter-online'),
  btnFilterMajor: $('btn-filter-major'),
  modalProjectCount: $('modal-project-count'),
  modalProjectList: $('modal-project-list'),
  spotlight: $('spotlight-banner'),
  spotlightTag: $('spotlight-tag'),
  spotlightText: $('spotlight-text'),
  buildProgress: $('build-progress'),
  inspectorMeta: $('inspector-meta'),
  inspector: $('inspector-body'),
  feed: $('event-feed'),
  streamMeta: $('stream-meta'),
  search: $('node-search'),
  searchResults: $('search-results'),
  legend: $('legend'),
  fps: $('fps-counter'),
  fence: $('fence-indicator'),
  btnDemo: $('btn-demo'),
  btnTour: $('btn-tour'),
  btnClean: $('btn-clean'),
  btnReset: $('btn-reset'),
};

const esc = (s) =>
  String(s ?? '')
    .replaceAll('&', '&amp;')
    .replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;')
    .replaceAll('"', '&quot;');

function pushFeed(msg, kind = 'info') {
  const el = document.createElement('div');
  el.className = `feed-item ev-${kind}`;
  el.innerHTML = `<div class="feed-time">${new Date().toTimeString().slice(0, 8)}</div><div class="feed-msg">${esc(msg)}</div>`;
  dom.feed.prepend(el);
  while (dom.feed.children.length > 40) dom.feed.lastElementChild.remove();
}

const HIDDEN_STORAGE_KEY = 'awr_region_hidden_projects';
function loadHiddenProjects() {
  try {
    const arr = JSON.parse(localStorage.getItem(HIDDEN_STORAGE_KEY) || '[]');
    return new Set(Array.isArray(arr) ? arr : []);
  } catch {
    return new Set();
  }
}

const state = {
  region: null,
  model: null,
  layer: 'normal',
  basis: 'wall',
  timeOfDay: 'day',
  selected: null, // { type: 'lot'|'link'|'district', index }
  tour: false,
  clean: false,
  demo: null,
  motionPaused: window.matchMedia('(prefers-reduced-motion: reduce)').matches,
  lastAgingRefresh: Date.now(),
  hiddenProjects: loadHiddenProjects(),
};

function saveHiddenProjects() {
  try {
    localStorage.setItem(HIDDEN_STORAGE_KEY, JSON.stringify([...state.hiddenProjects]));
  } catch {
    /* ignore storage quota errors */
  }
}

function visibleRegionData() {
  if (!state.region) return null;
  const all = state.region.projects || [];
  let visible = all.filter((p) => !state.hiddenProjects.has(p.id));
  // Safety guard: if stored filter hid every project, show all so the canvas is never blank.
  if (!visible.length && all.length) {
    state.hiddenProjects.clear();
    saveHiddenProjects();
    visible = all;
  }
  const visibleIds = new Set(visible.map((p) => p.id));
  const links = (state.region.links || []).filter((l) => visibleIds.has(l.from) && visibleIds.has(l.to));
  return { ...state.region, projects: visible, links };
}

// ============================================================================
// Renderer, camera, pipeline
// ============================================================================
const renderer = new THREE.WebGLRenderer({ canvas: dom.canvas, antialias: false, powerPreference: 'high-performance' });
renderer.shadowMap.enabled = true;
renderer.shadowMap.type = THREE.PCFSoftShadowMap;
renderer.shadowMap.autoUpdate = false;
renderer.toneMapping = THREE.ACESFilmicToneMapping;
renderer.outputColorSpace = THREE.SRGBColorSpace;
const MAX_ANISO = Math.min(16, renderer.capabilities.getMaxAnisotropy());

const scene = new THREE.Scene();
const camera = new THREE.PerspectiveCamera(42, window.innerWidth / window.innerHeight, 6, 32000);
camera.position.set(0, 1800, 2200);
const controls = new OrbitControls(camera, renderer.domElement);
controls.enableDamping = true;
controls.dampingFactor = 0.07;
controls.minDistance = 25;
controls.maxDistance = 8500;
controls.maxPolarAngle = Math.PI / 2 - 0.06;
controls.zoomToCursor = true;
controls.screenSpacePanning = false;
controls.autoRotateSpeed = 0.15;

const pipeline = new RenderPipeline(renderer, scene, camera);
pipeline.gtao.updateGtaoMaterial({ radius: 5.0, thickness: 3.0, distanceExponent: 1.4, scale: 1.0 });
const skySystem = new SkySystem(renderer, scene);
const lights = createLights(scene);
const sunDir = new THREE.Vector3(0, 1, 0);

function applyTimeOfDay(key) {
  const p = TIME_PRESETS[key] || TIME_PRESETS.day;
  state.timeOfDay = key;
  document.body.classList.toggle('theme-night', key === 'night');
  document.querySelectorAll('[data-time]').forEach((b) => b.classList.toggle('active', b.dataset.time === key));
  sunDir.copy(skySystem.apply(p));
  applyLights(lights, p, sunDir);
  scene.fog = new THREE.FogExp2(p.fog, p.fogDensity * 0.17);
  renderer.toneMappingExposure = p.exposure;
  pipeline.setBloom(p.bloom);
  setNightFactor(p.night);
  renderer.shadowMap.needsUpdate = true;
}

// Shadows follow the view so a 2.5 km region still gets crisp local shadows.
let shadowSize = 0;
const _lastShadowTarget = new THREE.Vector3(1e9, 0, 1e9);
function updateShadowFollow() {
  const dist = camera.position.distanceTo(controls.target);
  const size = THREE.MathUtils.clamp(dist * 0.7, 120, 1100);
  const sun = lights.sun;
  let moved = false;
  if (_lastShadowTarget.distanceToSquared(controls.target) > 4) {
    _lastShadowTarget.copy(controls.target);
    sun.target.position.copy(controls.target);
    sun.position.copy(controls.target).addScaledVector(sunDir, 1600);
    moved = true;
  }
  if (Math.abs(size - shadowSize) > size * 0.08) {
    shadowSize = size;
    Object.assign(sun.shadow.camera, { left: -size, right: size, top: size, bottom: -size, near: 10, far: 3600 });
    sun.shadow.camera.updateProjectionMatrix();
    moved = true;
  }
  if (moved) renderer.shadowMap.needsUpdate = true;
}

// ============================================================================
// Textures
// ============================================================================
function canvasTex(size, draw, repeat = 1) {
  const c = document.createElement('canvas');
  c.width = c.height = size;
  draw(c.getContext('2d'), size);
  const t = new THREE.CanvasTexture(c);
  t.colorSpace = THREE.SRGBColorSpace;
  t.wrapS = t.wrapT = THREE.RepeatWrapping;
  t.anisotropy = MAX_ANISO;
  t.repeat.set(repeat, repeat);
  return t;
}

const TEX = {};
function buildTextures() {
  TEX.grass = createGrassTexture(MAX_ANISO);
  TEX.road = createRoadTexture(MAX_ANISO);
  TEX.cross = createCrosswalkTexture(MAX_ANISO);
  TEX.paving = createPavingTexture(MAX_ANISO);
  TEX.dirt = canvasTex(256, (g, s) => {
    g.fillStyle = '#8a7356';
    g.fillRect(0, 0, s, s);
    for (let i = 0; i < 160; i++) {
      const x = Math.random() * s;
      const y = Math.random() * s;
      const r = 6 + Math.random() * 22;
      const grd = g.createRadialGradient(x, y, 0, x, y, r);
      const tone = Math.random() < 0.5 ? '110,92,68' : '150,128,96';
      grd.addColorStop(0, `rgba(${tone},0.45)`);
      grd.addColorStop(1, `rgba(${tone},0)`);
      g.fillStyle = grd;
      g.fillRect(x - r, y - r, r * 2, r * 2);
    }
  });
  TEX.outline = canvasTex(256, (g, s) => {
    g.clearRect(0, 0, s, s);
    g.strokeStyle = '#ffffff';
    g.lineWidth = 10;
    g.setLineDash([22, 14]);
    g.strokeRect(9, 9, s - 18, s - 18);
    g.fillStyle = 'rgba(255,255,255,0.16)';
    g.fillRect(14, 14, s - 28, s - 28);
  });
  TEX.highway = canvasTex(512, (g, s) => {
    g.fillStyle = '#3a3d42';
    g.fillRect(0, 0, s, s);
    g.fillStyle = '#e8b234';
    g.fillRect(s / 2 - 7, 0, 4, s);
    g.fillRect(s / 2 + 3, 0, 4, s);
    g.fillStyle = '#e6e9ec';
    g.fillRect(14, 0, 5, s);
    g.fillRect(s - 19, 0, 5, s);
    for (let y = 0; y < s; y += 64) {
      g.fillRect(s * 0.25 - 2, y, 4, 34);
      g.fillRect(s * 0.75 - 2, y, 4, 34);
    }
  });
  TEX.runway = canvasTex(512, (g, s) => {
    g.fillStyle = '#2f3236';
    g.fillRect(0, 0, s, s);
    g.fillStyle = '#eef1f4';
    for (let y = 0; y < s; y += 48) g.fillRect(s / 2 - 3, y, 6, 26);
    for (let x = 40; x < s - 40; x += 34) {
      g.fillRect(x, 6, 18, 40);
      g.fillRect(x, s - 46, 18, 40);
    }
  });
  // Lush mowed residential lawn with subtle stone garden border
  TEX.lawn = canvasTex(256, (g, s) => {
    g.fillStyle = '#5c8244';
    g.fillRect(0, 0, s, s);
    for (let y = 0; y < s; y += 32) {
      g.fillStyle = y % 64 === 0 ? 'rgba(130,175,85,0.22)' : 'rgba(40,65,28,0.12)';
      g.fillRect(0, y, s, 32);
    }
    for (let i = 0; i < 120; i++) {
      g.fillStyle = Math.random() < 0.5 ? 'rgba(145,185,95,0.18)' : 'rgba(55,85,38,0.18)';
      g.fillRect(Math.random() * s, Math.random() * s, 8 + Math.random() * 14, 8 + Math.random() * 14);
    }
    g.strokeStyle = 'rgba(205,198,180,0.45)';
    g.lineWidth = 8;
    g.strokeRect(4, 4, s - 8, s - 8);
  });
  // Warm European sandstone / brick plaza paving for civic & commercial zones
  TEX.warmPlaza = canvasTex(256, (g, s) => {
    g.fillStyle = '#cfc1ab';
    g.fillRect(0, 0, s, s);
    const step = 32;
    for (let y = 0; y < s; y += step) {
      const off = (y / step) % 2 === 0 ? 0 : step / 2;
      for (let x = -step; x < s + step; x += step) {
        const v = (Math.random() - 0.5) * 16;
        g.fillStyle = `rgb(${208 + v},${192 + v},${168 + v})`;
        g.fillRect(x + off + 1, y + 1, step - 2, step - 2);
      }
    }
  });
  // Dark industrial asphalt / gravel freight yard with subtle bay markings
  TEX.asphaltYard = canvasTex(256, (g, s) => {
    g.fillStyle = '#575c63';
    g.fillRect(0, 0, s, s);
    for (let i = 0; i < 240; i++) {
      const c = 72 + Math.floor(Math.random() * 34);
      g.fillStyle = `rgba(${c},${c + 2},${c + 5},0.35)`;
      g.fillRect(Math.random() * s, Math.random() * s, 6 + Math.random() * 10, 6 + Math.random() * 10);
    }
    g.strokeStyle = 'rgba(225,182,62,0.35)';
    g.lineWidth = 4;
    g.strokeRect(10, 10, s - 20, s - 20);
  });
}

// ============================================================================
// City kit (Blender) -> one merged geometry per archetype with material attributes
// ============================================================================
const KIT = new Map();
const buildingMaterial = createBuildingMaterial();

async function loadKit() {
  const gltf = await new GLTFLoader().loadAsync('/assets/city_kit.glb?v=5');
  gltf.scene.updateMatrixWorld(true);
  for (const node of gltf.scene.children) {
    const parts = [];
    node.traverse((m) => {
      if (!m.isMesh) return;
      const src = m.geometry;
      const g = new THREE.BufferGeometry();
      g.setAttribute('position', src.attributes.position.clone());
      g.setAttribute('normal', src.attributes.normal.clone());
      g.setIndex(src.index ? src.index.clone() : [...Array(src.attributes.position.count).keys()]);
      g.applyMatrix4(m.matrixWorld);
      const n = g.attributes.position.count;
      const col = new Float32Array(n * 3);
      const rm = new Float32Array(n * 2);
      const cls = new Float32Array(n).fill(materialClassOf(m.material.name));
      const c = m.material.color;
      for (let i = 0; i < n; i++) {
        col.set([c.r, c.g, c.b], i * 3);
        rm.set([m.material.roughness ?? 0.8, m.material.metalness ?? 0], i * 2);
      }
      g.setAttribute('color', new THREE.BufferAttribute(col, 3));
      g.setAttribute('aRM', new THREE.BufferAttribute(rm, 2));
      g.setAttribute('aMat', new THREE.BufferAttribute(cls, 1));
      parts.push(g);
    });
    if (!parts.length) continue;
    const geometry = mergeGeometries(parts, false);
    parts.forEach((p) => p.dispose());
    geometry.computeBoundingBox();
    KIT.set(node.name, { geometry, height: geometry.boundingBox.max.y });
  }
}

// ============================================================================
// Instance pools (one InstancedMesh per archetype; swap-remove; auto-grow)
// ============================================================================
const WHITE = new THREE.Color(1, 1, 1);
const _m4 = new THREE.Matrix4();
const _q = new THREE.Quaternion();
const _p = new THREE.Vector3();
const _s = new THREE.Vector3();
const _e = new THREE.Euler();
const Y_AXIS = new THREE.Vector3(0, 1, 0);

class Pool {
  constructor(name, geometry, material, { kind = 'building', capacity = 32, castShadow = true, parent } = {}) {
    this.name = name;
    this.geometry = geometry;
    this.material = material;
    this.kind = kind;
    this.castShadow = castShadow;
    this.parent = parent;
    this.count = 0;
    this.owner = [];
    this.capacity = 0;
    this.alloc(Math.max(16, capacity));
  }

  alloc(cap) {
    const old = this.mesh;
    const mesh = new THREE.InstancedMesh(this.geometry, this.material, cap);
    mesh.instanceMatrix.setUsage(THREE.DynamicDrawUsage);
    mesh.frustumCulled = false;
    mesh.castShadow = this.castShadow;
    mesh.receiveShadow = true;
    mesh.name = this.name;
    if (old) mesh.instanceMatrix.array.set(old.instanceMatrix.array.subarray(0, this.count * 16));
    if (this.kind === 'building') {
      const ag = new THREE.InstancedBufferAttribute(new Float32Array(cap), 1);
      const tint = new THREE.InstancedBufferAttribute(new Float32Array(cap * 3).fill(1), 3);
      const ov = new THREE.InstancedBufferAttribute(new Float32Array(cap * 4), 4);
      if (old) {
        ag.array.set(this.aging.array.subarray(0, this.count));
        tint.array.set(this.tint.array.subarray(0, this.count * 3));
        ov.array.set(this.overlay.array.subarray(0, this.count * 4));
      }
      for (const a of [ag, tint, ov]) a.setUsage(THREE.DynamicDrawUsage);
      this.geometry.setAttribute('aAging', ag);
      this.geometry.setAttribute('aTint', tint);
      this.geometry.setAttribute('aOverlay', ov);
      this.aging = ag;
      this.tint = tint;
      this.overlay = ov;
    } else {
      mesh.instanceColor = new THREE.InstancedBufferAttribute(new Float32Array(cap * 3).fill(1), 3);
      mesh.instanceColor.setUsage(THREE.DynamicDrawUsage);
      if (old) mesh.instanceColor.array.set(old.instanceColor.array.subarray(0, this.count * 3));
    }
    mesh.count = this.count;
    this.capacity = cap;
    this.parent.add(mesh);
    if (old) {
      this.parent.remove(old);
      old.dispose();
    }
    this.mesh = mesh;
    this.dirty = true;
  }

  add(ref, matrix, { aging = 0, tint = null, color = null } = {}) {
    if (this.count >= this.capacity) this.alloc(this.capacity * 2);
    const i = this.count++;
    this.mesh.count = this.count;
    this.mesh.setMatrixAt(i, matrix);
    if (this.kind === 'building') {
      this.aging.setX(i, aging);
      if (tint) this.tint.setXYZ(i, tint[0], tint[1], tint[2]);
      else this.tint.setXYZ(i, 1, 1, 1);
      this.overlay.setXYZW(i, 0, 0, 0, 0);
    } else {
      this.mesh.setColorAt(i, color || WHITE);
    }
    this.owner[i] = ref;
    ref.pool = this;
    ref.idx = i;
    this.dirty = true;
    return i;
  }

  remove(ref) {
    const i = ref.idx;
    const last = this.count - 1;
    if (i < 0 || i > last) return;
    if (i !== last) {
      const a = this.mesh.instanceMatrix.array;
      a.copyWithin(i * 16, last * 16, last * 16 + 16);
      if (this.kind === 'building') {
        this.aging.array[i] = this.aging.array[last];
        this.tint.array.copyWithin(i * 3, last * 3, last * 3 + 3);
        this.overlay.array.copyWithin(i * 4, last * 4, last * 4 + 4);
      } else {
        this.mesh.instanceColor.array.copyWithin(i * 3, last * 3, last * 3 + 3);
      }
      const moved = this.owner[last];
      this.owner[i] = moved;
      moved.idx = i;
    }
    this.owner.length = last;
    this.count = last;
    this.mesh.count = last;
    ref.idx = -1;
    this.dirty = true;
  }

  setMatrix(i, m) {
    this.mesh.setMatrixAt(i, m);
    this.dirty = true;
  }

  commit() {
    if (!this.dirty) return;
    this.mesh.instanceMatrix.needsUpdate = true;
    if (this.kind === 'building') {
      this.aging.needsUpdate = true;
      this.tint.needsUpdate = true;
      this.overlay.needsUpdate = true;
    } else if (this.mesh.instanceColor) {
      this.mesh.instanceColor.needsUpdate = true;
    }
    this.dirty = false;
  }

  reset() {
    this.count = 0;
    this.owner.length = 0;
    this.mesh.count = 0;
    this.dirty = true;
  }
}

const cityRoot = new THREE.Group();
scene.add(cityRoot);
const pools = new Map();

function kitPool(name, { castShadow = true } = {}) {
  let p = pools.get(name);
  if (!p) {
    const arch = KIT.get(name);
    if (!arch) throw new Error(`missing kit archetype ${name}`);
    p = new Pool(name, arch.geometry, buildingMaterial, { castShadow, parent: cityRoot });
    pools.set(name, p);
  }
  return p;
}

const plane1 = () => new THREE.PlaneGeometry(1, 1).rotateX(-Math.PI / 2);
function basicPool(name, material, { castShadow = false } = {}) {
  let p = pools.get(name);
  if (!p) {
    p = new Pool(name, plane1(), material, { kind: 'basic', castShadow, parent: cityRoot });
    pools.set(name, p);
  }
  return p;
}

const SPARK_COLOR = new THREE.Color(0xffd54f);
let _sparkMat = null;
function sparkPool() {
  let p = pools.get('crew_spark');
  if (!p) {
    if (!_sparkMat) _sparkMat = new THREE.MeshBasicMaterial({ color: 0xffe066 });
    p = new Pool('crew_spark', new THREE.OctahedronGeometry(0.45, 0), _sparkMat, { kind: 'basic', castShadow: false, parent: cityRoot });
    pools.set('crew_spark', p);
  }
  return p;
}

const BASE_MATS = {};
function buildBaseMaterials() {
  const decal = (m, f) => Object.assign(m, { polygonOffset: true, polygonOffsetFactor: f, polygonOffsetUnits: f });
  const paving = TEX.paving.clone();
  paving.repeat.set(1, 1);
  paving.needsUpdate = true;
  BASE_MATS.block = decal(new THREE.MeshStandardMaterial({ map: paving, roughness: 0.82 }), -1);
  BASE_MATS.paved = decal(new THREE.MeshStandardMaterial({ map: TEX.paving, roughness: 0.8 }), -2);
  BASE_MATS.lawn = decal(new THREE.MeshStandardMaterial({ map: TEX.lawn, roughness: 0.94 }), -2);
  BASE_MATS.warm = decal(new THREE.MeshStandardMaterial({ map: TEX.warmPlaza, roughness: 0.86 }), -2);
  BASE_MATS.yard = decal(new THREE.MeshStandardMaterial({ map: TEX.asphaltYard, roughness: 0.9 }), -2);
  BASE_MATS.dirt = decal(new THREE.MeshStandardMaterial({ map: TEX.dirt, roughness: 0.95 }), -2);
  BASE_MATS.park = decal(new THREE.MeshStandardMaterial({ map: TEX.grass, roughness: 0.95 }), -2);
  BASE_MATS.zoned = decal(new THREE.MeshStandardMaterial({ map: TEX.outline, transparent: true, alphaTest: 0.05, roughness: 0.9, depthWrite: false }), -3);
}

// Zero-GC reusable matrix builder for 60fps animation loops (avoids 200k Matrix4.clone() allocs/sec!)
function trsRef(x, y, z, ry = 0, sx = 1, sy = 1, sz = 1, rx = 0, rz = 0) {
  _p.set(x, y, z);
  _e.set(rx, ry, rz, 'YXZ');
  _q.setFromEuler(_e);
  _s.set(sx, sy, sz);
  return _m4.compose(_p, _q, _s);
}

function trsMatrix(x, y, z, ry = 0, sx = 1, sy = 1, sz = 1, rx = 0, rz = 0) {
  return trsRef(x, y, z, ry, sx, sy, sz, rx, rz).clone();
}

// ============================================================================
// Lot visuals (stage + aging) — the core AWR -> city mapping
// ============================================================================
const lotRefs = []; // per lot: array of { pool, idx, pos, ry, scale, grow, kind }
const cranes = []; // { jib ref, lot, angle, speed }
const workers = []; // { ref, lot, x, z, phase }

function archetypeFor(lot) {
  const zone = ZONE_PREFIX[lot.zone] || 'res';
  const tier = TIER_OF_LEVEL[lot.level];
  const n = zone === 'tmp' && tier !== 's' ? (tier === 'm' ? 2 : 1) : VARIANTS[tier];
  const v = Math.floor(hash(lot.uid) * n) % n;
  return `${zone}_${tier}_${v}`;
}

function lotRotation(lot) {
  const [i, j, w, h] = lot.slot;
  const B = GRID.BLOCK_SLOTS;
  const li = i % B;
  const lj = j % B;
  const dW = li;
  const dE = B - (li + w);
  const dN = lj;
  const dS = B - (lj + h);
  if (w !== h) {
    if (w > h) return dN <= dS ? -Math.PI / 2 : Math.PI / 2;
    return dW <= dE ? 0 : Math.PI;
  }
  const m = Math.min(dW, dE, dN, dS);
  if (m === dS) return 0;
  if (m === dN) return Math.PI;
  if (m === dE) return Math.PI / 2;
  return -Math.PI / 2;
}

function tintFor(lot) {
  const h = hashN(lot.uid, 7);
  const k = 0.86 + h * 0.26;
  return [k * (0.97 + hashN(lot.uid, 8) * 0.06), k, k * (0.95 + hashN(lot.uid, 9) * 0.08)];
}

function dirtColor(aging) {
  const a = Math.min(1, (aging ?? 0) / MAX_AGING);
  // fresh dirt -> weathered, weed-green
  return new THREE.Color().setRGB(1.0 - a * 0.25, 1.0 - a * 0.05, 1.0 - a * 0.45);
}

function addRef(li, pool, pos, ry, scale, opts = {}, extra = {}) {
  const ref = { pos: pos.clone(), ry, scale: scale.clone(), grow: !!extra.grow, kind: extra.kind || 'part', pool: null, idx: -1 };
  pool.add(ref, trsMatrix(pos.x, pos.y, pos.z, ry, scale.x, scale.y, scale.z), opts);
  lotRefs[li].push(ref);
  return ref;
}

function clearLot(li) {
  for (const ref of lotRefs[li] || []) ref.pool?.remove(ref);
  lotRefs[li] = [];
  for (let k = cranes.length - 1; k >= 0; k--) if (cranes[k].lot === li) cranes.splice(k, 1);
  for (let k = workers.length - 1; k >= 0; k--) if (workers[k].lot === li) workers.splice(k, 1);
}

const V = (x, y, z) => new THREE.Vector3(x, y, z);

function maxNeighborBuildingHeight(li, cx, cz, radius = 32) {
  let maxH = 0;
  const x0 = Math.floor((cx - radius) / 64);
  const x1 = Math.floor((cx + radius) / 64);
  const z0 = Math.floor((cz - radius) / 64);
  const z1 = Math.floor((cz + radius) / 64);
  for (let gx = x0; gx <= x1; gx++) {
    for (let gz = z0; gz <= z1; gz++) {
      for (const oi of lotGrid.get(`${gx},${gz}`) || []) {
        if (oi === li) continue;
        const o = state.model.lots[oi];
        const ox = o.cx ?? o.wx + o.w / 2;
        const oz = o.cz ?? o.wz + o.d / 2;
        if (Math.hypot(ox - cx, oz - cz) <= radius) {
          const oh = o.baseH || o.h || 0;
          if (oh > maxH) maxH = oh;
        }
      }
    }
  }
  return maxH;
}

function buildLot(li) {
  clearLot(li);
  const lot = state.model.lots[li];
  const dist = state.model.districts[lot.district];
  const y0 = districtElev(dist);
  const cx = lot.cx ?? lot.wx + lot.w / 2;
  const cz = lot.cz ?? lot.wz + lot.d / 2;
  const tier = TIER_OF_LEVEL[lot.level];
  const ry = lot.rot !== undefined ? lot.rot : lotRotation(lot);
  // Sites with no recorded event can't be called busy or abandoned: show a neutral pace (level 3).
  const known = lot.aging !== null && lot.aging !== undefined;
  const aging = known ? lot.aging : lot.stage === 'construction' || lot.stage === 'halted' ? 3 : 0;
  const hot = known && lot.aging <= HOT_AGING;
  const h1 = hashN(lot.uid, 1);
  const h2 = hashN(lot.uid, 2);
  const h3 = hashN(lot.uid, 3);

  // Varied ground surface per zone & stage: green garden lawns, warm sandstone plazas,
  // architectural slate/concrete, dark industrial asphalt yards, and construction soil!
  const inset = 0.8;
  const builtSurface =
    lot.zone === 'residential'
      ? 'lawn'
      : lot.zone === 'civic' || lot.zone === 'commercial'
        ? 'warm'
        : lot.zone === 'industrial' || lot.zone === 'logistics' || lot.zone === 'temporary'
          ? 'yard'
          : 'paved';
  const baseKind = lot.stage === 'built' ? builtSurface : lot.stage === 'zoned' ? 'zoned' : 'dirt';
  const baseColor =
    baseKind === 'zoned'
      ? new THREE.Color(ZONE_COLOR[lot.zone])
      : baseKind === 'lawn'
        ? new THREE.Color(0xdff2d2)
        : baseKind === 'warm'
          ? new THREE.Color(0xf7efe2)
          : baseKind === 'yard'
            ? new THREE.Color(0xcbd0d6)
            : baseKind === 'paved'
              ? new THREE.Color(ZONE_COLOR[lot.zone]).lerp(WHITE, 0.86)
              : dirtColor(aging);
  addRef(li, basicPool(`base_${baseKind}`, BASE_MATS[baseKind]), V(cx, y0 + BASE_Y + (baseKind === 'zoned' ? 0.02 : 0), cz), ry, V(lot.w - inset, 1, lot.d - inset), { color: baseColor }, { kind: 'base' });

  const target = archetypeFor(lot);
  const targetH = KIT.get(target)?.height || 12;
  lot.h = 1.2;

  if (lot.stage === 'built') {
    const sy = tier === 's' ? 0.85 + h1 * 0.4 : 0.92 + h1 * 0.2;
    addRef(li, kitPool(target), V(cx, y0 + LOT_Y, cz), ry, V(1, sy, 1), { aging: 0, tint: tintFor(lot) }, { grow: true, kind: 'building' });
    lot.h = targetH * sy;
  } else if (lot.stage === 'construction' || lot.stage === 'halted') {
    const progress = lot.stage === 'halted' ? 0.2 + h1 * 0.3 : 0.3 + h1 * 0.55;
    const frameH = Math.max(6, targetH * progress);
    addRef(li, kitPool(`con_${tier}`), V(cx, y0 + LOT_Y, cz), ry, V(1, frameH / 30, 1), { aging }, { grow: true, kind: 'frame' });
    addRef(li, kitPool(`fence_${tier}`, { castShadow: false }), V(cx, y0 + LOT_Y, cz), ry, V(1, 1, 1), { aging });
    lot.h = frameH + 2;
    if (lot.stage === 'halted') {
      const off = Math.min(lot.w, lot.d) / 2 - 1.2;
      addRef(li, kitPool('halt_sign', { castShadow: false }), V(cx + Math.sin(ry) * off, y0 + LOT_Y, cz + Math.cos(ry) * off), ry, V(1, 1, 1), { aging });
    }
    if (tier !== 's' || h2 < 0.28) {
      // Physical clearance: tower crane mast ALWAYS rises cleanly above every neighboring building within its swing radius!
      const jibScale = tier === 's' ? 0.5 : tier === 'm' ? 0.72 : tier === 'l' ? 0.88 : 1.0;
      const swingR = 26 * jibScale + 6;
      const neighborH = maxNeighborBuildingHeight(li, cx, cz, swingR);
      const stagger = (li % 3) * 4.5;
      const craneH = Math.max(26, frameH + 11, neighborH + 8 + stagger);
      const mx = cx + Math.cos(ry) * (lot.w / 2 - 3.2);
      const mz = cz - Math.sin(ry) * (lot.d / 2 - 3.2);
      addRef(li, kitPool('crane_mast'), V(mx, y0 + LOT_Y, mz), 0, V(1, craneH / 40, 1), { aging });
      const angle = h3 * Math.PI * 2;
      const jib = addRef(li, kitPool('crane_jib'), V(mx, y0 + LOT_Y + craneH, mz), angle, V(jibScale, 1, jibScale), { aging });
      cranes.push({ ref: jib, lot: li, angle, jibScale, speed: hot && lot.stage === 'construction' ? 0.12 + h2 * 0.15 : 0 });
      lot.h = Math.max(lot.h, craneH);
    }
    if (lot.stage === 'construction') {
      const profile = agentProfileFor(lot, dist);
      lot.agentProfile = profile;
      const activeCrew = hot || (known && lot.aging <= 6) || (known && lot.claims > 0) || (!known && h2 < 0.65);
      if (activeCrew) {
        // Place Boss & AI Agent workers RIGHT ON THE OPEN TOP CONSTRUCTION DECK (90% of frameH, above the top slab!)
        // so they are 100% unobstructed by the building core and hoarding fence, clearly visible from any camera angle!
        const deckY = y0 + LOT_Y + frameH * 0.9;
        const deckHalfW = (tier === 's' ? 5.0 : tier === 'm' ? 5.0 : tier === 'l' ? 11.0 : 17.0) - 1.1;
        const deckHalfD = (tier === 's' ? 5.0 : tier === 'm' ? 12.0 : tier === 'l' ? 11.0 : 17.0) - 1.1;
        const cosR = Math.cos(ry);
        const sinR = Math.sin(ry);
        const toWorld = (lx, lz) => [cx + lx * cosR + lz * sinR, cz - lx * sinR + lz * cosR];

        // 1) Human Boss (navy suit, red tie, white VIP helmet, glowing blueprint tablet) on the open front deck corner supervising the Agents!
        const [bx, bz] = toWorld(-deckHalfW * 0.72, deckHalfD * 0.72);
        const bossFace = Math.atan2(cx - bx, cz - bz);
        const bossRef = addRef(li, kitPool('boss_owner', { castShadow: false }), V(bx, deckY, bz), bossFace, V(2.4, 2.4, 2.4), { aging: 0 }, { kind: 'crew' });
        workers.push({ ref: bossRef, lot: li, role: 'boss', phase: h1 * 6.28, baseScale: 2.4 });

        // 2) Distinct AI Model Agent construction workers hammering around the open top floor steel core + sparks!
        const n = tier === 's' ? 3 : tier === 'm' ? 4 : 6;
        const coreClearX = tier === 's' ? 2.4 : tier === 'm' ? 2.5 : 4.5;
        const coreClearZ = tier === 's' ? 2.4 : tier === 'm' ? 5.2 : 4.5;
        for (let k = 0; k < n; k++) {
          const ang = (k / n) * Math.PI * 2 + 0.55;
          const lx = Math.max(-deckHalfW, Math.min(deckHalfW, Math.cos(ang) * (coreClearX + 1.0)));
          const lz = Math.max(-deckHalfD, Math.min(deckHalfD, Math.sin(ang) * (coreClearZ + 1.0)));
          const [wx, wz] = toWorld(lx, lz);
          // Face inward toward the central core to hammer it!
          const faceCore = Math.atan2(cx - wx, cz - wz);
          const sc = 2.3;
          const ref = addRef(li, kitPool(profile.pool, { castShadow: false }), V(wx, deckY, wz), faceCore, V(sc, sc, sc), { aging: 0 }, { kind: 'crew' });
          // Articulated right shoulder hammer arm (origin = exact right shoulder joint!)
          const shX = wx + 0.28 * Math.cos(faceCore) * sc;
          const shY = deckY + 1.32 * sc;
          const shZ = wz - 0.28 * Math.sin(faceCore) * sc;
          const armRef = addRef(li, kitPool(profile.arm || 'arm_generic', { castShadow: false }), V(shX, shY, shZ), faceCore, V(sc, sc, sc), { aging: 0 }, { kind: 'crew' });
          // 2 smooth parabolic spark motes per worker for fluid hammer-impact shower
          const sp1 = addRef(li, sparkPool(), V(wx, deckY + 2.4, wz), 0, V(0.001, 0.001, 0.001), { color: SPARK_COLOR }, { kind: 'spark' });
          const sp2 = addRef(li, sparkPool(), V(wx, deckY + 2.4, wz), 0, V(0.001, 0.001, 0.001), { color: SPARK_COLOR }, { kind: 'spark' });
          workers.push({
            ref,
            armRef,
            sparks: [sp1, sp2],
            lot: li,
            role: 'agent',
            phase: hashN(lot.uid, 80 + k) * 6.28,
            rate: 1.15 + hashN(lot.uid, 95 + k) * 0.35, // natural varied hammering tempo (1.15-1.5 Hz)
            baseScale: sc,
          });
        }
        if (h3 < 0.45) addRef(li, kitPool('excavator'), V(cx - Math.cos(ry) * (lot.w / 2 - 3), y0 + LOT_Y, cz + Math.sin(ry) * (lot.d / 2 - 3)), ry + 0.6, V(1, 1, 1), { aging });
      }
    }
  } else if (lot.stage === 'prepared') {
    addRef(li, kitPool(`stakes_${tier}`, { castShadow: false }), V(cx, y0 + LOT_Y, cz), ry, V(1, 1, 1), { aging });
    if (h2 < 0.45) addRef(li, kitPool('pile'), V(cx + (h3 - 0.5) * (lot.w - 6), y0 + LOT_Y, cz + (h1 - 0.5) * (lot.d - 6)), h1 * 6, V(1, 1, 1), { aging });
    if (hot && h3 < 0.3) addRef(li, kitPool('excavator'), V(cx, y0 + LOT_Y, cz), ry, V(1, 1, 1), { aging });
  } else if (lot.stage === 'rubble') {
    addRef(li, kitPool('rubble'), V(cx, y0 + LOT_Y, cz), h1 * 6.28, V(lot.w / 14, 1, lot.d / 14), { aging: 6 });
  }
}

function buildAllLots() {
  for (const p of pools.values()) if (p.name.startsWith('base_') || p.name === 'crew_spark' || KIT.has(p.name)) if (!STATIC_POOLS.has(p.name)) p.reset();
  cranes.length = 0;
  workers.length = 0;
  lotRefs.length = 0;
  // Pass 1: pre-compute building roofline heights so every tower crane clears all neighboring roofs!
  for (let i = 0; i < state.model.lots.length; i++) {
    const lot = state.model.lots[i];
    const targetH = KIT.get(archetypeFor(lot))?.height || 12;
    const h1 = hashN(lot.uid, 1);
    const tier = TIER_OF_LEVEL[lot.level];
    if (lot.stage === 'built') lot.baseH = targetH * (tier === 's' ? 0.85 + h1 * 0.4 : 0.92 + h1 * 0.2);
    else if (lot.stage === 'construction' || lot.stage === 'halted') lot.baseH = Math.max(6, targetH * (0.3 + h1 * 0.55)) + 2;
    else lot.baseH = 1.2;
  }
  for (let i = 0; i < state.model.lots.length; i++) {
    lotRefs[i] = [];
    buildLot(i);
  }
  buildCrewPins();
  applyOverlays();
}

// ============================================================================
// Static world: land, water, streets, blocks, parks, lamps, district labels
// ============================================================================
const STATIC_POOLS = new Set(['block_plate', 'park_plate', 'tree_round', 'tree_cone', 'tree_poplar', 'street_lamp', 'terminal', 'metro_entrance', 'metro_car', 'viaduct_pier', 'catenary_mast', 'car', 'truck', 'hsr_head', 'hsr_mid', 'airplane']);
const staticGroup = new THREE.Group();
scene.add(staticGroup);
let landMesh = null;
let waterMesh = null;
let terrain = null;
const districtElev = (d) => (d && d.elev !== undefined ? d.elev : 0);
const groundY = (x, z) => (terrain ? terrain.heightAt(x, z) : 0);

function regionExtent() {
  const ds = state.model.districts;
  const e = { x0: Infinity, z0: Infinity, x1: -Infinity, z1: -Infinity };
  for (const d of ds) {
    e.x0 = Math.min(e.x0, d.x);
    e.z0 = Math.min(e.z0, d.z);
    e.x1 = Math.max(e.x1, d.x + d.size);
    e.z1 = Math.max(e.z1, d.z + d.size);
  }
  e.cx = (e.x0 + e.x1) / 2;
  e.cz = (e.z0 + e.z1) / 2;
  e.w = e.x1 - e.x0;
  e.d = e.z1 - e.z0;
  return e;
}

function disposeGroup(g) {
  g.traverse((o) => {
    if (o.isMesh || o.isLine || o.isLineSegments) {
      o.geometry?.dispose();
    }
  });
  g.clear();
}

// Build a road ribbon from a 2D polyline [[x,z], ...] at height y (CCW upward +Y normal!)
function polylineRoadGeo(pts, ox, oz, width, y, uvScale = 7) {
  if (!pts || pts.length < 2) return null;
  const pos = [];
  const uv = [];
  const idx = [];
  const halfW = width / 2;
  let acc = 0;
  for (let i = 0; i < pts.length; i++) {
    const px = ox + pts[i][0];
    const pz = oz + pts[i][1];
    if (i > 0) acc += Math.hypot(pts[i][0] - pts[i - 1][0], pts[i][1] - pts[i - 1][1]);
    // Smooth miter tangent from neighbors
    const prev = pts[Math.max(0, i - 1)];
    const next = pts[Math.min(pts.length - 1, i + 1)];
    let tx = next[0] - prev[0];
    let tz = next[1] - prev[1];
    const tl = Math.hypot(tx, tz) || 1;
    tx /= tl;
    tz /= tl;
    const sx = -tz * halfW;
    const sz = tx * halfW;
    pos.push(px + sx, y, pz + sz, px - sx, y, pz - sz);
    uv.push(0, acc / uvScale, 1, acc / uvScale);
    if (i > 0) {
      const a = (i - 1) * 2;
      // Upward (+Y) CCW winding: (a, a+2, a+1) and (a+1, a+2, a+3)
      idx.push(a, a + 2, a + 1, a + 1, a + 2, a + 3);
    }
  }
  const g = new THREE.BufferGeometry();
  g.setAttribute('position', new THREE.Float32BufferAttribute(pos, 3));
  g.setAttribute('uv', new THREE.Float32BufferAttribute(uv, 2));
  g.setIndex(idx);
  g.computeVertexNormals();
  return g;
}

function buildStaticWorld() {
  disposeGroup(staticGroup);
  for (const name of STATIC_POOLS) pools.get(name)?.reset();
  const e = regionExtent();

  // Initialize sculpted Cities: Skylines II terrain & assign district terrace elevations
  terrain = createTerrainField(state.model.districts, e);

  // Subdivided water plane (64x64) eliminates float32 depth & UV jitter across 52km span!
  waterMesh = new THREE.Mesh(new THREE.PlaneGeometry(52000, 52000, 64, 64), createWaterMaterial());
  waterMesh.rotation.x = -Math.PI / 2;
  waterMesh.position.set(e.cx, 0.0, e.cz);
  staticGroup.add(waterMesh);

  // District road networks: crisp Cities: Skylines II sidewalks + dark asphalt carriageways + medians!
  const sidewalkGeos = [];
  const roadGeos = [];
  const avenueGeos = [];
  const plazaPaveGeos = [];
  const plazaGreenGeos = [];
  const lampPool = kitPool('street_lamp');
  const parkPool = basicPool('park_plate', BASE_MATS.park);

  for (const d of state.model.districts) {
    const y0 = districtElev(d);
    if (d.offline) {
      const fog = new THREE.Mesh(
        new THREE.PlaneGeometry(d.size, d.size).rotateX(-Math.PI / 2),
        new THREE.MeshStandardMaterial({ color: 0x8a9099, roughness: 1, transparent: true, opacity: 0.85 })
      );
      fog.position.set(d.x + d.size / 2, y0 + 0.4, d.z + d.size / 2);
      staticGroup.add(fog);
      continue;
    }

    // Build all district roads with non-coplanar Y layering by road class & orientation (ZERO intersection Z-fighting!)
    for (let ri = 0; ri < (d.roads || []).length; ri++) {
      const rd = d.roads[ri];
      const isAve = rd.kind === 'avenue' || rd.kind === 'ring' || rd.kind === 'loop';
      const p0 = rd.points[0];
      const pLast = rd.points[rd.points.length - 1];
      const isHoriz = Math.abs(pLast[0] - p0[0]) >= Math.abs(pLast[1] - p0[1]);
      // Strict vertical layer hierarchy: N-S sidewalk < E-W sidewalk < Ring sidewalk < N-S street < E-W street < Avenue < Ring
      const swY = y0 + (rd.kind === 'ring' || rd.kind === 'loop' ? 0.145 : isAve ? 0.13 : isHoriz ? 0.118 : 0.105);
      const rdY = y0 + (rd.kind === 'ring' || rd.kind === 'loop' ? 0.235 : isAve ? (isHoriz ? 0.22 : 0.205) : isHoriz ? 0.188 : 0.168);
      const sw = polylineRoadGeo(rd.points, d.x, d.z, rd.width + 4.8, swY, 10);
      if (sw) sidewalkGeos.push(sw);
      const g = polylineRoadGeo(rd.points, d.x, d.z, rd.width, rdY, isAve ? 9 : 7);
      if (g) (isAve ? avenueGeos : roadGeos).push(g);
      if (rd.kind === 'avenue' && rd.width >= 13) {
        const med = polylineRoadGeo(rd.points, d.x, d.z, 2.4, rdY + 0.04, 10);
        if (med) plazaGreenGeos.push(med);
      }

      // Street lamps spaced every ~52m along sidewalks
      let lampDist = 22;
      for (let k = 1; k < rd.points.length; k++) {
        const ax = rd.points[k - 1][0];
        const az = rd.points[k - 1][1];
        const bx = rd.points[k][0];
        const bz = rd.points[k][1];
        const seg = Math.hypot(bx - ax, bz - az);
        if (seg < 1) continue;
        const tx = (bx - ax) / seg;
        const tz = (bz - az) / seg;
        const nx = -tz;
        const nz = tx;
        const off = rd.width / 2 + 1.4;
        while (lampDist < seg) {
          const lx = d.x + ax + tx * lampDist + nx * off;
          const lz = d.z + az + tz * lampDist + nz * off;
          lampPool.add({}, trsMatrix(lx, y0 + 0.12, lz, Math.atan2(-nx, -nz)));
          lampDist += 56;
        }
        lampDist -= seg;
      }
    }

    // Build central roundabouts / star plazas / landscaped parks
    for (const pl of d.plazas || []) {
      const px = d.x + pl.cx;
      const pz = d.z + pl.cz;
      const outer = new THREE.CircleGeometry(pl.r, 32).rotateX(-Math.PI / 2).translate(px, y0 + 0.22, pz);
      plazaPaveGeos.push(outer);
      const inner = new THREE.CircleGeometry(Math.max(4, pl.r * 0.72), 32).rotateX(-Math.PI / 2).translate(px, y0 + 0.26, pz);
      plazaGreenGeos.push(inner);
      // Plant a lush ring of trees inside the central plaza!
      const nTrees = Math.max(4, Math.min(18, Math.round(pl.r * 0.45)));
      for (let t = 0; t < nTrees; t++) {
        const a = (t / nTrees) * Math.PI * 2;
        const tr = pl.r * (0.28 + hashN(`${d.id}pl${t}`, 1) * 0.36);
        const hk = hashN(`${d.id}pl${t}`, 2);
        const species = hk < 0.5 ? 'tree_round' : hk < 0.8 ? 'tree_cone' : 'tree_poplar';
        kitPool(species).add({}, trsMatrix(px + Math.cos(a) * tr, y0 + LOT_Y + 0.1, pz + Math.sin(a) * tr, hk * 6.28, 1.15, 1.0 + hk * 0.6, 1.15), { aging: 0, tint: [0.88 + hk * 0.18, 0.96, 0.88] });
      }
    }

    // Pocket parks on unused slots (supports rotated parks in radial/organic/campus districts!)
    for (let pi = 0; pi < (d.parks || []).length; pi++) {
      const pk = d.parks[pi];
      const px = d.x + (pk.cx !== undefined ? pk.cx : pk[0] + GRID.SLOT / 2);
      const pz = d.z + (pk.cz !== undefined ? pk.cz : pk[1] + GRID.SLOT / 2);
      const pw = pk.w || GRID.SLOT - 0.6;
      const pd = pk.d || GRID.SLOT - 0.6;
      const prot = pk.rot || 0;
      parkPool.add({}, trsMatrix(px, y0 + BASE_Y, pz, prot, pw, 1, pd), { color: WHITE });
      const n = 1 + Math.floor(hash(`${d.id}pk${pi}`) * 2.1);
      for (let k = 0; k < n; k++) {
        const hk = hash(`${d.id}pk${pi}#${k}`);
        const species = hk < 0.5 ? 'tree_round' : hk < 0.8 ? 'tree_cone' : 'tree_poplar';
        kitPool(species).add({}, trsMatrix(px + (hashN(`pkx${pi}`, k) - 0.5) * (pw * 0.65), y0 + LOT_Y, pz + (hashN(`pkz${pi}`, k) - 0.5) * (pd * 0.65), hk * 6.28, 1, 0.8 + hk * 0.5, 1), { aging: 0, tint: [0.9 + hk * 0.2, 0.95 + hk * 0.1, 0.9] });
      }
    }
  }

  const sidewalkMat = new THREE.MeshStandardMaterial({ map: TEX.paving, color: 0xcbd0d6, roughness: 0.86, polygonOffset: true, polygonOffsetFactor: -1, polygonOffsetUnits: -1 });
  const roadMat = new THREE.MeshStandardMaterial({ map: TEX.road, roughness: 0.82, polygonOffset: true, polygonOffsetFactor: -2, polygonOffsetUnits: -2 });
  const aveMat = new THREE.MeshStandardMaterial({ map: TEX.highway, roughness: 0.8, polygonOffset: true, polygonOffsetFactor: -3, polygonOffsetUnits: -3 });
  const paveMat = new THREE.MeshStandardMaterial({ map: TEX.warmPlaza, color: 0xe8dfd0, roughness: 0.86, polygonOffset: true, polygonOffsetFactor: -2, polygonOffsetUnits: -2 });
  const greenMat = new THREE.MeshStandardMaterial({ map: TEX.grass, color: 0x6f9952, roughness: 0.94, polygonOffset: true, polygonOffsetFactor: -4, polygonOffsetUnits: -4 });

  if (sidewalkGeos.length) {
    const sw = new THREE.Mesh(mergeGeometries(sidewalkGeos, false), sidewalkMat);
    sw.receiveShadow = true;
    staticGroup.add(sw);
  }
  if (plazaPaveGeos.length) {
    const m = new THREE.Mesh(mergeGeometries(plazaPaveGeos, false), paveMat);
    m.receiveShadow = true;
    staticGroup.add(m);
  }
  if (plazaGreenGeos.length) {
    const m = new THREE.Mesh(mergeGeometries(plazaGreenGeos, false), greenMat);
    m.receiveShadow = true;
    staticGroup.add(m);
  }
  if (roadGeos.length) {
    const roads = new THREE.Mesh(mergeGeometries(roadGeos, false), roadMat);
    roads.receiveShadow = true;
    staticGroup.add(roads);
  }
  if (avenueGeos.length) {
    const aves = new THREE.Mesh(mergeGeometries(avenueGeos, false), aveMat);
    aves.receiveShadow = true;
    staticGroup.add(aves);
  }
  sidewalkGeos.forEach((g) => g.dispose());
  roadGeos.forEach((g) => g.dispose());
  avenueGeos.forEach((g) => g.dispose());
  plazaPaveGeos.forEach((g) => g.dispose());
  plazaGreenGeos.forEach((g) => g.dispose());
  buildDistrictPins();
}

// Called right after buildTransport() so airport flat pads are baked into the sculpted terrain!
function finalizeTerrain() {
  if (!terrain) return;
  if (landMesh) {
    staticGroup.remove(landMesh);
    landMesh.geometry.dispose();
  }
  landMesh = terrain.buildTerrainMesh(TEX.grass);
  staticGroup.add(landMesh);
  terrain.scatterForest(kitPool, trsMatrix, hash, hashN);
}

// ============================================================================
// Dependency network (intra-district) and selection focus lines
// ============================================================================
const lineMaterial = new THREE.ShaderMaterial({
  vertexColors: true,
  transparent: true,
  depthWrite: false,
  uniforms: { uTime: cityUniforms.uTime, uOpacity: { value: 0.7 } },
  vertexShader: /* glsl */ `
    attribute float aT;
    varying vec3 vC;
    varying float vT;
    void main() {
      vC = color;
      vT = aT;
      gl_Position = projectionMatrix * modelViewMatrix * vec4(position, 1.0);
    }
  `,
  fragmentShader: /* glsl */ `
    uniform float uTime;
    uniform float uOpacity;
    varying vec3 vC;
    varying float vT;
    void main() {
      float pulse = smoothstep(0.0, 0.18, fract(vT * 2.5 - uTime * 0.55));
      gl_FragColor = vec4(vC * (0.7 + 0.9 * pulse), uOpacity * (0.35 + 0.65 * pulse));
    }
  `,
});
let depLines = null;
let focusLines = null;
let up = [];
let down = [];

const STATUS_RGB = {
  completed: new THREE.Color(0x22c55e),
  in_progress: new THREE.Color(0x0ea5e9),
  blocked: new THREE.Color(0xef4444),
  ready: new THREE.Color(0xf59e0b),
  planned: new THREE.Color(0x94a3b8),
  draft: new THREE.Color(0x94a3b8),
  cancelled: new THREE.Color(0x64748b),
};

function lotTop(li) {
  const l = state.model.lots[li];
  const y0 = districtElev(state.model.districts[l.district]);
  return V(l.cx ?? l.wx + l.w / 2, y0 + LOT_Y + (l.h || 2) + 2, l.cz ?? l.wz + l.d / 2);
}

function arcGeometry(pairs, colorFor) {
  const SEG = 12;
  const pos = new Float32Array(pairs.length * SEG * 2 * 3);
  const col = new Float32Array(pairs.length * SEG * 2 * 3);
  const ts = new Float32Array(pairs.length * SEG * 2);
  let o = 0;
  for (const [provider, consumer] of pairs) {
    const a = lotTop(provider);
    const b = lotTop(consumer);
    const dist = a.distanceTo(b);
    const lift = 8 + dist * 0.28;
    const c = colorFor(provider, consumer);
    let prev = a;
    for (let s = 1; s <= SEG; s++) {
      const t = s / SEG;
      const p = a.clone().lerp(b, t);
      p.y += Math.sin(Math.PI * t) * lift;
      for (const [pt, tt] of [
        [prev, (s - 1) / SEG],
        [p, t],
      ]) {
        pos.set([pt.x, pt.y, pt.z], o * 3);
        col.set([c.r, c.g, c.b], o * 3);
        ts[o] = tt;
        o++;
      }
      prev = p;
    }
  }
  const g = new THREE.BufferGeometry();
  g.setAttribute('position', new THREE.BufferAttribute(pos, 3));
  g.setAttribute('color', new THREE.BufferAttribute(col, 3));
  g.setAttribute('aT', new THREE.BufferAttribute(ts, 1));
  return g;
}

function buildDependencyNetwork() {
  const n = state.model.lots.length;
  up = Array.from({ length: n }, () => []);
  down = Array.from({ length: n }, () => []);
  for (const e of state.model.edges) {
    up[e.from].push(e.to);
    down[e.to].push(e.from);
  }
  if (depLines) {
    scene.remove(depLines);
    depLines.geometry.dispose();
  }
  const pairs = state.model.edges.map((e) => [e.to, e.from]);
  depLines = new THREE.LineSegments(arcGeometry(pairs, (p) => STATUS_RGB[state.model.lots[p].status] || STATUS_RGB.planned), lineMaterial);
  depLines.frustumCulled = false;
  depLines.visible = state.layer === 'deps';
  scene.add(depLines);
}

function transitive(start, adj, limit = 400) {
  const seen = new Map([[start, 0]]);
  const queue = [start];
  while (queue.length && seen.size < limit) {
    const v = queue.shift();
    for (const w of adj[v]) {
      if (!seen.has(w)) {
        seen.set(w, seen.get(v) + 1);
        queue.push(w);
      }
    }
  }
  seen.delete(start);
  return seen;
}

function updateFocusLines() {
  if (focusLines) {
    scene.remove(focusLines);
    focusLines.geometry.dispose();
    focusLines = null;
  }
  const sel = state.selected;
  if (!sel || sel.type !== 'lot') return;
  const li = sel.index;
  const pairs = [];
  const ups = transitive(li, up, 120);
  const downs = transitive(li, down, 120);
  for (const [v] of ups) for (const w of up[v]) if (ups.has(w)) pairs.push([w, v]);
  for (const w of up[li]) pairs.push([w, li]);
  for (const [v] of downs) for (const w of down[v]) if (downs.has(w)) pairs.push([v, w]);
  for (const w of down[li]) pairs.push([li, w]);
  if (!pairs.length) return;
  const green = new THREE.Color(0x22c55e);
  const amber = new THREE.Color(0xf59e0b);
  focusLines = new THREE.LineSegments(
    arcGeometry(pairs, (p, c) => (c === li || ups.has(c) ? green : amber)),
    lineMaterial.clone()
  );
  focusLines.material.uniforms.uOpacity.value = 0.95;
  focusLines.material.uniforms.uTime = cityUniforms.uTime;
  focusLines.frustumCulled = false;
  scene.add(focusLines);
}

// ============================================================================
// Inter-project transport: highways, high-speed rail, metro, flights
// ============================================================================
const transportGroup = new THREE.Group();
scene.add(transportGroup);
const linkRuntime = []; // per link: { curve, mode, heightAt(t), length, samples[] }
const vehicles = []; // { pool, ref, link, t, speed, dir, lane, kind, cars }

function districtCenter(d) {
  return V(d.x + d.size / 2, districtElev(d), d.z + d.size / 2);
}

function rectExit(d, toward, push) {
  const c = districtCenter(d);
  const dir = toward.clone().sub(c).setY(0).normalize();
  const half = d.size / 2;
  if (d.layoutType === 'radial' || d.layoutType === 'campus') {
    const r = Math.max(24, half - 26);
    return c.addScaledVector(dir, r + push).setY(0);
  }
  const t = Math.min(Math.abs(dir.x) > 1e-6 ? half / Math.abs(dir.x) : Infinity, Math.abs(dir.z) > 1e-6 ? half / Math.abs(dir.z) : Infinity);
  return c.addScaledVector(dir, t + push).setY(0);
}

// Find the exact point on an actual city road in district d closest to `toward`.
// Guarantees highways, rail, and airport access roads dock millimeter-flush onto real city streets!
function nearestRoadAnchor(d, toward) {
  if (!d || d.offline || !d.roads?.length) {
    return { point: rectExit(d, toward, 0), road: null, ptIdx: 0 };
  }
  let bestDist = Infinity;
  let bestPt = null;
  let bestRoad = null;
  let bestIdx = 0;
  for (const rd of d.roads) {
    const pts = rd.points;
    for (let i = 0; i < pts.length; i++) {
      const wx = d.x + pts[i][0];
      const wz = d.z + pts[i][1];
      const dist = Math.hypot(wx - toward.x, wz - toward.z);
      if (dist < bestDist) {
        bestDist = dist;
        bestPt = V(wx, 0, wz);
        bestRoad = rd;
        bestIdx = i;
      }
    }
  }
  return { point: bestPt || rectExit(d, toward, 0), road: bestRoad, ptIdx: bestIdx };
}

// Extract a ~180m city-street continuation polyline starting at `anchor` going INTO district `d`
// so highway trucks & cars drive seamlessly onto real city streets instead of disappearing at the border!
function extractCityStreetTail(d, anchor, maxLen = 220) {
  const y = districtElev(d) + 0.19;
  if (!anchor?.road || !anchor.road.points || anchor.road.points.length < 2) return [];
  const pts = anchor.road.points;
  const i0 = anchor.ptIdx;
  const c = districtCenter(d);
  // Choose direction along the road that goes deeper into the district (or the longer branch)
  const walk = (step) => {
    const out = [];
    let acc = 0;
    let prevX = d.x + pts[i0][0];
    let prevZ = d.z + pts[i0][1];
    for (let i = i0 + step; i >= 0 && i < pts.length; i += step) {
      const wx = d.x + pts[i][0];
      const wz = d.z + pts[i][1];
      const seg = Math.hypot(wx - prevX, wz - prevZ);
      if (seg < 0.5) continue;
      if (acc + seg > maxLen) {
        const f = (maxLen - acc) / seg;
        out.push(V(prevX + (wx - prevX) * f, y, prevZ + (wz - prevZ) * f));
        acc = maxLen;
        break;
      }
      out.push(V(wx, y, wz));
      acc += seg;
      prevX = wx;
      prevZ = wz;
    }
    return { pts: out, len: acc };
  };
  const fwd = walk(1);
  const bwd = walk(-1);
  if (fwd.len < 20 && bwd.len < 20) return [];
  // Prefer the longer branch; if both are long, prefer the one heading closer to district center
  if (fwd.len >= 60 && bwd.len >= 60) {
    const df = fwd.pts[0].distanceTo(c);
    const db = bwd.pts[0].distanceTo(c);
    return df <= db ? fwd.pts : bwd.pts;
  }
  return fwd.len >= bwd.len ? fwd.pts : bwd.pts;
}

// Build a unified continuous 3D polyline: District A city street -> Highway bridge -> District B city street
function buildUnifiedHighwayTrip(A, B, anchorA, anchorB, curve, heightAt, samples) {
  const tailA = extractCityStreetTail(A, anchorA, 220).reverse(); // leads INTO pa
  const tailB = extractCityStreetTail(B, anchorB, 220); // leads OUT OF pb into B
  const pts = [];
  for (const p of tailA) pts.push(p);
  for (let i = 0; i <= samples; i++) {
    const t = i / samples;
    const p = curve.getPointAt(t);
    pts.push(V(p.x, heightAt(t) + 0.22, p.z));
  }
  for (const p of tailB) pts.push(p);

  // Deduplicate near-identical points & build cumulative arc-length table
  const clean = [pts[0]];
  const cum = [0];
  let total = 0;
  for (let i = 1; i < pts.length; i++) {
    const d = pts[i].distanceTo(clean[clean.length - 1]);
    if (d < 0.5) continue;
    total += d;
    clean.push(pts[i]);
    cum.push(total);
  }
  return { pts: clean, cum, total };
}

function sampleTrip(trip, s, dir) {
  const sc = ((s % trip.total) + trip.total) % trip.total;
  let k = 1;
  while (k < trip.cum.length - 1 && trip.cum[k] < sc) k++;
  const segLen = Math.max(0.001, trip.cum[k] - trip.cum[k - 1]);
  const f = (sc - trip.cum[k - 1]) / segLen;
  const a = trip.pts[k - 1];
  const b = trip.pts[k];
  const x = a.x + (b.x - a.x) * f;
  const y = a.y + (b.y - a.y) * f;
  const z = a.z + (b.z - a.z) * f;
  let dx = (b.x - a.x) / segLen;
  let dy = (b.y - a.y) / segLen;
  let dz = (b.z - a.z) / segLen;
  if (dir < 0) {
    dx = -dx;
    dy = -dy;
    dz = -dz;
  }
  const horiz = Math.hypot(dx, dz) || 1;
  const yaw = Math.atan2(dx, dz);
  const pitch = -Math.atan2(dy, horiz); // nose (+Z) tilts smoothly with ramp incline!
  const sideX = -dz / horiz;
  const sideZ = dx / horiz;
  return { x, y, z, yaw, pitch, sideX, sideZ };
}

// Smoothstep helper for aviation altitude/pitch profiles
const _sstep = (t) => {
  const x = Math.max(0, Math.min(1, t));
  return x * x * (3 - 2 * x);
};

// Build a realistic 5-phase aviation flight leg from airport ra -> airport rb:
// 1) Straight takeoff roll on runway A (pitch 0 -> +11° rotation)
// 2) Continuous shallow climb (~8-10°, zero vertical jump)
// 3) Banked cruise arc at cruise altitude
// 4) Aligned shallow final approach (~4.5-5.5° glide slope) + +4.5° nose-up flare
// 5) Soft main-gear touchdown & deceleration rollout on runway B
function buildFlightLeg(ra, rb, lateralOff) {
  const toB = rb.arrCenter.clone().sub(ra.depCenter).setY(0);
  const straightDist = toB.length();
  const dirAB = toB.clone().normalize();
  const perpAB = V(-dirAB.z, 0, dirAB.x);

  // Real aviation one-way prevailing-wind operations:
  // ALWAYS depart from dedicated Departure Runway (ra.depCenter) along +ra.along,
  // and ALWAYS land on dedicated Arrival Runway (rb.arrCenter) along +rb.along!
  // This makes head-on runway collisions physically impossible.
  const depDir = ra.along.clone();
  const arrDir = rb.along.clone();

  const p0 = ra.depCenter.clone().addScaledVector(depDir, -145).setY(0);
  const p1 = ra.depCenter.clone().addScaledVector(depDir, 100).setY(0);
  const p2 = ra.depCenter.clone().addScaledVector(depDir, 440).setY(0);
  const mid = ra.depCenter.clone().lerp(rb.arrCenter, 0.5).addScaledVector(perpAB, lateralOff).setY(0);
  const p4 = rb.arrCenter.clone().addScaledVector(arrDir, -480).setY(0);
  const p5 = rb.arrCenter.clone().addScaledVector(arrDir, -110).setY(0);
  const p6 = rb.arrCenter.clone().addScaledVector(arrDir, 140).setY(0);

  const curve = new THREE.CatmullRomCurve3([p0, p1, p2, mid, p4, p5, p6], false, 'centripetal', 0.5);
  const length = curve.getLength();
  const cruiseY = Math.max(ra.y, rb.y) + 165 + Math.min(115, straightDist * 0.045);

  const rollDep = 240; // straight takeoff roll distance (m)
  const climbEnd = Math.min(length * 0.44, rollDep + Math.max(480, (cruiseY - ra.y) * 5.8));
  const touchS = length - 245; // touchdown point on arrival runway
  const descStart = Math.max(climbEnd + 60, touchS - Math.max(560, (cruiseY - rb.y) * 7.2));
  const flareLen = 150;

  function heightAt(t) {
    const s = Math.max(0, Math.min(1, t)) * length;
    if (s <= rollDep) return ra.y;
    if (s < climbEnd) {
      const u = (s - rollDep) / (climbEnd - rollDep);
      return ra.y + (cruiseY - ra.y) * _sstep(u);
    }
    if (s <= descStart) return cruiseY;
    if (s < touchS) {
      const u = (s - descStart) / (touchS - descStart);
      return rb.y + (cruiseY - rb.y) * (1 - _sstep(u));
    }
    return rb.y;
  }

  function evalState(t) {
    const tc = Math.max(0, Math.min(1, t));
    const s = tc * length;
    const pos = curve.getPointAt(tc);
    const tan = curve.getTangentAt(tc).setY(0).normalize();
    const y = heightAt(tc);

    // Note: airplane nose points along +Z; in YXZ Euler, rx < 0 pitches NOSE UP, rx > 0 pitches NOSE DOWN!
    let pitch = 0;
    let speedMul = 1.0;

    if (s < rollDep) {
      // Phase 1: Takeoff roll -> accelerate & rotate nose UP smoothly in last 65m
      const rollFrac = s / rollDep;
      speedMul = 0.36 + rollFrac * 0.56;
      const rotU = _sstep((s - (rollDep - 65)) / 65);
      pitch = -0.19 * rotU; // 0° -> +11° nose UP!
    } else if (s < climbEnd) {
      // Phase 2: Continuous shallow climb (~8-10°, max 12° nose UP)
      const eps = 12 / length;
      const dy = (heightAt(Math.min(1, tc + eps)) - heightAt(Math.max(0, tc - eps))) / (2 * eps * length);
      const climbAngle = Math.atan(Math.max(0, dy));
      // Blend smoothly from rotation (+11°) to natural climb angle + 2° AoA
      const blendOut = _sstep((s - rollDep) / 140);
      pitch = -(0.19 * (1 - blendOut) + Math.min(0.21, climbAngle + 0.035) * blendOut);
      speedMul = 0.94 + ((s - rollDep) / (climbEnd - rollDep)) * 0.16;
    } else if (s <= descStart) {
      // Phase 3: Level cruise
      pitch = 0;
      speedMul = 1.12;
    } else if (s < touchS) {
      // Phase 4: Shallow glide slope + NOSE-UP landing flare right before touchdown!
      const eps = 12 / length;
      const dy = (heightAt(Math.min(1, tc + eps)) - heightAt(Math.max(0, tc - eps))) / (2 * eps * length);
      // Slight gentle nose-down on upper descent (max +2.5°), transitioning to +4.5° nose-UP flare near runway!
      const approachPitch = THREE.MathUtils.clamp(-Math.atan(dy) * 0.35, -0.02, 0.045);
      const flareU = _sstep((s - (touchS - flareLen)) / flareLen);
      pitch = approachPitch * (1 - flareU) + -0.085 * flareU; // flares to +4.9° NOSE UP!
      speedMul = 1.05 - ((s - descStart) / (touchS - descStart)) * 0.42;
    } else {
      // Phase 5: Touchdown & rollout -> smoothly lower nose from flare to 0° & decelerate
      const afterTouch = s - touchS;
      const noseDownU = _sstep(afterTouch / 55);
      pitch = -0.085 * (1 - noseDownU);
      const decelU = Math.min(1, afterTouch / Math.max(1, length - touchS));
      speedMul = 0.63 * (1 - decelU * 0.55);
    }

    // Realistic wing bank (roll) proportional to horizontal turn curvature when airborne
    let roll = 0;
    const agl = Math.min(y - ra.y, y - rb.y);
    if (agl > 16) {
      const dtT = Math.min(0.025, 35 / length);
      const tPrev = curve.getTangentAt(Math.max(0, tc - dtT)).setY(0).normalize();
      const tNext = curve.getTangentAt(Math.min(1, tc + dtT)).setY(0).normalize();
      const crossY = tPrev.x * tNext.z - tPrev.z * tNext.x; // positive = turning right
      const bankFade = _sstep((agl - 16) / 30);
      roll = THREE.MathUtils.clamp(crossY * 2.4, -0.34, 0.34) * bankFade;
    }

    return { pos, tan, y: y + 2.2, pitch, roll, speedMul };
  }

  return { curve, length, heightAt, evalState };
}

function ribbon(curve, widthOf, heightAt, samples, uvScale, yOff = 0) {
  const pos = [];
  const uv = [];
  const idx = [];
  let acc = 0;
  let prev = null;
  for (let i = 0; i <= samples; i++) {
    const t = i / samples;
    const p = curve.getPointAt(t);
    const tan = curve.getTangentAt(t).setY(0).normalize();
    const side = V(-tan.z, 0, tan.x);
    if (prev) acc += p.distanceTo(prev);
    prev = p;
    const y = heightAt(t) + yOff;
    const w = widthOf(t) / 2;
    pos.push(p.x + side.x * w, y, p.z + side.z * w, p.x - side.x * w, y, p.z - side.z * w);
    uv.push(0, acc / uvScale, 1, acc / uvScale);
    if (i > 0) {
      const a = (i - 1) * 2;
      idx.push(a, a + 1, a + 2, a + 1, a + 3, a + 2);
    }
  }
  const g = new THREE.BufferGeometry();
  g.setAttribute('position', new THREE.Float32BufferAttribute(pos, 3));
  g.setAttribute('uv', new THREE.Float32BufferAttribute(uv, 2));
  g.setIndex(idx);
  g.computeVertexNormals();
  return g;
}

// Obstacle-avoiding regional highway/rail router (48m-cell A* through green belts + smooth CatmullRom).
// Guarantees highways & rail NEVER cut through intermediate districts, buildings, or airports!
function routeAroundObstacles(pa, pb, fromIdx, toIdx, ds, airports, lateralOff) {
  const e = regionExtent();
  const CELL = 48;
  const PAD = 320;
  const minX = Math.floor((e.x0 - PAD) / CELL) * CELL;
  const minZ = Math.floor((e.z0 - PAD) / CELL) * CELL;
  const W = Math.ceil((e.w + PAD * 2) / CELL) + 1;
  const H = Math.ceil((e.d + PAD * 2) / CELL) + 1;

  // Build list of impassable obstacle boxes (all other districts + all airports + interiors of A & B)
  const boxes = [];
  for (let i = 0; i < ds.length; i++) {
    const d = ds[i];
    if (i === fromIdx || i === toIdx) {
      // Keep interior of source/dest districts impassable so ramps exit cleanly outward
      const inset = 16;
      if (d.size > inset * 2) boxes.push({ x0: d.x + inset, z0: d.z + inset, x1: d.x + d.size - inset, z1: d.z + d.size - inset, isEnd: true });
    } else {
      const clear = 42;
      boxes.push({ x0: d.x - clear, z0: d.z - clear, x1: d.x + d.size + clear, z1: d.z + d.size + clear, isEnd: false });
    }
  }
  for (const ap of airports.values()) {
    const hx = Math.abs(ap.along.x) * 205 + Math.abs(ap.along.z) * 115;
    const hz = Math.abs(ap.along.z) * 205 + Math.abs(ap.along.x) * 115;
    boxes.push({ x0: ap.center.x - hx, z0: ap.center.z - hz, x1: ap.center.x + hx, z1: ap.center.z + hz, isEnd: false });
  }

  const hitsObstacle = (wx, wz, skipEnds = false) => {
    for (let i = 0; i < boxes.length; i++) {
      const b = boxes[i];
      if (skipEnds && b.isEnd) continue;
      if (wx >= b.x0 && wx <= b.x1 && wz >= b.z0 && wz <= b.z1) return true;
    }
    return false;
  };

  // Fast path: if a gentle direct Bezier already clears EVERY obstacle, use it!
  const dir = pb.clone().sub(pa).setY(0);
  const len = dir.length();
  dir.normalize();
  const perp = V(-dir.z, 0, dir.x);
  const direct = new THREE.CubicBezierCurve3(
    pa,
    pa.clone().addScaledVector(dir, len * 0.3).addScaledVector(perp, lateralOff),
    pb.clone().addScaledVector(dir, -len * 0.3).addScaledVector(perp, lateralOff),
    pb
  );
  let directClear = true;
  for (let i = 2; i <= 46; i++) {
    const pt = direct.getPointAt(i / 48);
    if (hitsObstacle(pt.x, pt.z, false)) {
      directClear = false;
      break;
    }
  }
  if (directClear) return direct;

  // Otherwise run fast 8-connected A* through the green belts!
  const blocked = new Uint8Array(W * H);
  for (let gz = 0; gz < H; gz++) {
    const wz = minZ + (gz + 0.5) * CELL;
    for (let gx = 0; gx < W; gx++) {
      const wx = minX + (gx + 0.5) * CELL;
      if (hitsObstacle(wx, wz, false)) blocked[gz * W + gx] = 1;
    }
  }

  // Exit points 40m outward from A and B so start/goal cells are guaranteed open
  const outA = pa.clone().sub(districtCenter(ds[fromIdx])).setY(0).normalize();
  const outB = pb.clone().sub(districtCenter(ds[toIdx])).setY(0).normalize();
  const sPt = pa.clone().addScaledVector(outA, 40).setY(0);
  const gPt = pb.clone().addScaledVector(outB, 40).setY(0);

  const toGrid = (p) => [
    THREE.MathUtils.clamp(Math.floor((p.x - minX) / CELL), 0, W - 1),
    THREE.MathUtils.clamp(Math.floor((p.z - minZ) / CELL), 0, H - 1),
  ];
  const [sx, sz] = toGrid(sPt);
  const [gx, gz] = toGrid(gPt);
  blocked[sz * W + sx] = 0;
  blocked[gz * W + gx] = 0;

  const total = W * H;
  const gScore = new Float32Array(total).fill(Infinity);
  const parent = new Int32Array(total).fill(-1);
  const closed = new Uint8Array(total);
  const startId = sz * W + sx;
  const goalId = gz * W + gx;
  gScore[startId] = 0;

  // Binary min-heap for fast A*
  const heapIdx = [startId];
  const heapF = [Math.hypot(gx - sx, gz - sz)];
  const push = (id, f) => {
    let i = heapIdx.length;
    heapIdx.push(id);
    heapF.push(f);
    while (i > 0) {
      const p = (i - 1) >> 1;
      if (heapF[p] <= heapF[i]) break;
      [heapIdx[p], heapIdx[i]] = [heapIdx[i], heapIdx[p]];
      [heapF[p], heapF[i]] = [heapF[i], heapF[p]];
      i = p;
    }
  };
  const pop = () => {
    const top = heapIdx[0];
    const lastI = heapIdx.pop();
    const lastF = heapF.pop();
    if (heapIdx.length) {
      heapIdx[0] = lastI;
      heapF[0] = lastF;
      let i = 0;
      const n = heapIdx.length;
      while (true) {
        let m = i;
        const l = i * 2 + 1;
        const r = l + 1;
        if (l < n && heapF[l] < heapF[m]) m = l;
        if (r < n && heapF[r] < heapF[m]) m = r;
        if (m === i) break;
        [heapIdx[i], heapIdx[m]] = [heapIdx[m], heapIdx[i]];
        [heapF[i], heapF[m]] = [heapF[m], heapF[i]];
        i = m;
      }
    }
    return top;
  };

  const dirs = [
    [1, 0, 1],
    [-1, 0, 1],
    [0, 1, 1],
    [0, -1, 1],
    [1, 1, 1.414],
    [1, -1, 1.414],
    [-1, 1, 1.414],
    [-1, -1, 1.414],
  ];

  let found = false;
  while (heapIdx.length) {
    const cur = pop();
    if (cur === goalId) {
      found = true;
      break;
    }
    if (closed[cur]) continue;
    closed[cur] = 1;
    const cx = cur % W;
    const cz = (cur - cx) / W;
    const cg = gScore[cur];
    for (let k = 0; k < 8; k++) {
      const nx = cx + dirs[k][0];
      const nz = cz + dirs[k][1];
      if (nx < 0 || nz < 0 || nx >= W || nz >= H) continue;
      const nid = nz * W + nx;
      if (closed[nid] || blocked[nid]) continue;
      // Avoid diagonal corner-cutting through blocked cells
      if (k >= 4 && (blocked[cz * W + nx] || blocked[nz * W + cx])) continue;
      const ng = cg + dirs[k][2];
      if (ng < gScore[nid]) {
        gScore[nid] = ng;
        parent[nid] = cur;
        push(nid, ng + Math.hypot(gx - nx, gz - nz));
      }
    }
  }

  if (!found) return direct;

  // Reconstruct grid path and convert to world points
  const raw = [];
  for (let cur = goalId; cur >= 0; cur = parent[cur]) {
    const cx = cur % W;
    const cz = (cur - cx) / W;
    raw.push(V(minX + (cx + 0.5) * CELL, 0, minZ + (cz + 0.5) * CELL));
  }
  raw.reverse();

  // Line-of-sight string-pulling to remove stair-stepping while preserving clearance
  const losClear = (a, b) => {
    const steps = Math.max(4, Math.ceil(a.distanceTo(b) / 16));
    for (let i = 1; i < steps; i++) {
      const p = a.clone().lerp(b, i / steps);
      if (hitsObstacle(p.x, p.z, false)) return false;
    }
    return true;
  };
  const simp = [raw[0]];
  let anchor = 0;
  while (anchor < raw.length - 1) {
    let far = raw.length - 1;
    while (far > anchor + 1 && !losClear(raw[anchor], raw[far])) far--;
    simp.push(raw[far]);
    anchor = far;
  }

  // Re-attach exact district exits pa & pb with gentle intermediate points so CatmullRom never overshoots into obstacles
  const ctrl = [pa.clone().setY(0), sPt];
  for (let i = 1; i < simp.length - 1; i++) {
    // Subdivide long segments slightly so spline hugs the safe corridor
    const prev = ctrl[ctrl.length - 1];
    const cur = simp[i];
    if (prev.distanceTo(cur) > 260) ctrl.push(prev.clone().lerp(cur, 0.5));
    ctrl.push(cur);
  }
  if (ctrl[ctrl.length - 1].distanceTo(gPt) > 260) ctrl.push(ctrl[ctrl.length - 1].clone().lerp(gPt, 0.5));
  ctrl.push(gPt, pb.clone().setY(0));

  return new THREE.CatmullRomCurve3(ctrl, false, 'centripetal', 0.5);
}

function buildTransport() {
  disposeGroup(transportGroup);
  for (const name of ['terminal', 'metro_entrance', 'metro_car', 'viaduct_pier', 'catenary_mast', 'car', 'truck', 'hsr_head', 'hsr_mid', 'airplane']) pools.get(name)?.reset();
  linkRuntime.length = 0;
  vehicles.length = 0;
  const ds = state.model.districts;
  const airports = new Map();
  const highwayMat = new THREE.MeshStandardMaterial({ map: TEX.highway, roughness: 0.82, side: THREE.DoubleSide });
  const deckMat = new THREE.MeshStandardMaterial({ color: 0xb8bcc2, roughness: 0.85, side: THREE.DoubleSide });
  const railMat = new THREE.MeshStandardMaterial({ color: 0x8f949b, roughness: 0.7, side: THREE.DoubleSide });
  const runwayMat = new THREE.MeshStandardMaterial({ map: TEX.runway, roughness: 0.85, polygonOffset: true, polygonOffsetFactor: -2, polygonOffsetUnits: -2 });

  // Process flight links FIRST so all airports are placed before routing highways & rail around them!
  const orderedLinks = state.model.links.map((link, li) => ({ link, li })).sort((a, b) => (a.link.mode === 'flight' ? 0 : 1) - (b.link.mode === 'flight' ? 0 : 1));
  const pairCount = new Map();
  orderedLinks.forEach(({ link, li }) => {
    const A = ds[link.fromIndex];
    const B = ds[link.toIndex];
    if (!A || !B) return;
    const key = [link.fromIndex, link.toIndex].sort().join('-');
    const k = pairCount.get(key) || 0;
    pairCount.set(key, k + 1);
    const ca = districtCenter(A);
    const cb = districtCenter(B);
    const mode = link.mode;
    const anchorA = mode !== 'flight' ? nearestRoadAnchor(A, cb) : null;
    const anchorB = mode !== 'flight' ? nearestRoadAnchor(B, ca) : null;
    const push = mode === 'flight' ? 70 : 0;
    const pa = anchorA ? anchorA.point.clone() : rectExit(A, cb, push);
    const pb = anchorB ? anchorB.point.clone() : rectExit(B, ca, push);
    const dir = pb.clone().sub(pa);
    const len = dir.length();
    dir.normalize();
    const perp = V(-dir.z, 0, dir.x);
    const off = (k - 0.5) * 60 + (mode === 'highway' ? 0 : mode === 'rail' ? 30 : -30);
    const rt = { link, mode, index: li, A: link.fromIndex, B: link.toIndex };

    if (mode === 'flight') {
      const runway = (d, toward, idx) => {
        if (airports.has(idx)) return airports.get(idx);
        // Pick an open flank away from ALL neighboring districts & highway corridors so no bridge ever crosses a runway!
        const c = districtCenter(d);
        let bestAngle = 0;
        let bestClearance = -Infinity;
        for (let k = 0; k < 16; k++) {
          const ang = (k / 16) * Math.PI * 2;
          const dir = V(Math.cos(ang), 0, Math.sin(ang));
          const cand = c.clone().addScaledVector(dir, d.size / 2 + 135).setY(0);
          let minD = Infinity;
          for (let oi = 0; oi < ds.length; oi++) {
            if (oi === idx) continue;
            const o = ds[oi];
            const oc = districtCenter(o);
            const dist = cand.distanceTo(oc.setY(0)) - o.size / 2;
            if (dist < minD) minD = dist;
          }
          for (const lk of state.model.links) {
            if (lk.mode === 'flight') continue;
            if (lk.fromIndex !== idx && lk.toIndex !== idx) continue;
            const other = ds[lk.fromIndex === idx ? lk.toIndex : lk.fromIndex];
            if (!other) continue;
            const toO = districtCenter(other).sub(c).setY(0).normalize();
            const align = dir.dot(toO);
            if (align > 0.35) minD -= align * 350;
          }
          if (minD > bestClearance) {
            bestClearance = minD;
            bestAngle = ang;
          }
        }
        const out = V(Math.cos(bestAngle), 0, Math.sin(bestAngle));
        const p = rectExit(d, c.clone().addScaledVector(out, 500), 130);
        const along = V(-out.z, 0, out.x);
        const ry = Math.atan2(along.x, along.z);
        const ay = Math.max(3.2, Math.round(districtElev(d) * 2) / 2);

        // Dual parallel runways (72 m apart): outer = Takeoff Runway, inner = Landing Runway!
        const sep = 36;
        const depCenter = p.clone().addScaledVector(out, sep).setY(0);
        const arrCenter = p.clone().addScaledVector(out, -sep).setY(0);

        // Smoothly grade terrain under BOTH parallel runways + apron + terminal complex
        const padHX = Math.abs(along.x) * 210 + Math.abs(out.x) * 125;
        const padHZ = Math.abs(along.z) * 210 + Math.abs(out.z) * 125;
        terrain?.addFlatPad(p.x, p.z, padHX, padHZ, ay, 85);

        for (const rPos of [depCenter, arrCenter]) {
          const rw = new THREE.Mesh(new THREE.PlaneGeometry(36, 360).rotateX(-Math.PI / 2), runwayMat);
          rw.position.set(rPos.x, ay + 0.18, rPos.z);
          rw.rotation.y = ry;
          rw.receiveShadow = true;
          transportGroup.add(rw);
        }
        // Paved airport apron under the terminal + taxiway connectors linking the two parallel runways
        const apronMat = new THREE.MeshStandardMaterial({ map: TEX.asphaltYard, color: 0xbac0c8, roughness: 0.88, polygonOffset: true, polygonOffsetFactor: -1, polygonOffsetUnits: -1 });
        const termApron = new THREE.Mesh(new THREE.PlaneGeometry(70, 140).rotateX(-Math.PI / 2), apronMat);
        termApron.position.set(p.x + out.x * 74, ay + 0.14, p.z + out.z * 74);
        termApron.rotation.y = ry;
        termApron.receiveShadow = true;
        transportGroup.add(termApron);
        for (const tOff of [-135, 0, 135]) {
          const tw = new THREE.Mesh(new THREE.PlaneGeometry(82, 18).rotateX(-Math.PI / 2), apronMat);
          tw.position.set(p.x + along.x * tOff, ay + 0.15, p.z + along.z * tOff);
          tw.rotation.y = ry;
          tw.receiveShadow = true;
          transportGroup.add(tw);
        }
        // Terminal sits cleanly beside the arrival runway on the outer apron
        kitPool('terminal').add({}, trsMatrix(p.x + out.x * 86, ay + 0.14, p.z + out.z * 86, ry + Math.PI / 2), { aging: 0 });
        // Access road from airport docked directly onto nearest actual city road
        const edge = nearestRoadAnchor(d, p).point;
        const edgeY = districtElev(d);
        const access = new THREE.LineCurve3(V(arrCenter.x - out.x * 20, 0, arrCenter.z - out.z * 20), edge);
        const road = new THREE.Mesh(
          ribbon(access, () => 9, (t) => ay + (edgeY - ay) * t + 0.14, 10, 9),
          new THREE.MeshStandardMaterial({ map: TEX.road, roughness: 0.85, polygonOffset: true, polygonOffsetFactor: -1, polygonOffsetUnits: -1 })
        );
        road.receiveShadow = true;
        transportGroup.add(road);
        const a = { id: idx, center: p, depCenter, arrCenter, along, ry, y: ay, depCount: 0 };
        airports.set(idx, a);
        return a;
      };
      const ra = runway(A, cb, link.fromIndex);
      const rb = runway(B, ca, link.toIndex);
      const legAB = buildFlightLeg(ra, rb, off * 2.5 + 110);
      const legBA = buildFlightLeg(rb, ra, -(off * 2.5 + 110));
      rt.curve = legAB.curve;
      rt.length = legAB.length;
      rt.heightAt = legAB.heightAt;
      // Stagger initial phases evenly per departure airport so planes never bunch up
      const slotA = ra.depCount++;
      const slotB = rb.depCount++;
      const refA = {};
      kitPool('airplane').add(refA, new THREE.Matrix4(), { aging: 0 });
      vehicles.push({ kind: 'plane', ref: refA, link: rt, leg: legAB, depId: ra.id, arrId: rb.id, t: (0.06 + slotA * 0.29) % 1, baseSpeed: 76 / legAB.length });
      const refB = {};
      kitPool('airplane').add(refB, new THREE.Matrix4(), { aging: 0 });
      vehicles.push({ kind: 'plane', ref: refB, link: rt, leg: legBA, depId: rb.id, arrId: ra.id, t: (0.48 + slotB * 0.29) % 1, baseSpeed: 76 / legBA.length });
    } else {
      const curve = mode === 'metro'
        ? new THREE.CubicBezierCurve3(pa, pa.clone().addScaledVector(dir, len * 0.3).addScaledVector(perp, off), pb.clone().addScaledVector(dir, -len * 0.3).addScaledVector(perp, off), pb)
        : routeAroundObstacles(pa, pb, link.fromIndex, link.toIndex, ds, airports, off);
      rt.curve = curve;
      rt.length = curve.getLength();
      const yA = districtElev(A);
      const yB = districtElev(B);
      const H = mode === 'rail' ? 16 : mode === 'highway' ? 11 : -1;
      const ramp = Math.min(0.28, 130 / Math.max(60, rt.length));
      // Bridges clear both districts' elevations AND any hills/river in between!
      let midPeak = Math.max(yA, yB);
      for (let i = 1; i < 16; i++) {
        const pt = curve.getPointAt(i / 16);
        midPeak = Math.max(midPeak, groundY(pt.x, pt.z));
      }
      const deckY = Math.max(yA, yB, midPeak + 4.5) + H;
      rt.heightAt =
        mode === 'metro'
          ? (t) => Math.max(0.5, groundY(curve.getPointAt(t).x, curve.getPointAt(t).z) + 0.6)
          : (t) => {
              // Ends sit flush with the city road asphalt (y + 0.19) for seamless docking!
              const base = yA + (yB - yA) * t + 0.19;
              const arch = THREE.MathUtils.smoothstep(t, 0, ramp) * (1 - THREE.MathUtils.smoothstep(t, 1 - ramp, 1));
              return base + (deckY - base) * arch;
            };
      const samples = Math.max(32, Math.ceil(rt.length / 8));
      if (mode === 'highway') {
        const deck = new THREE.Mesh(ribbon(curve, () => 16, rt.heightAt, samples, 14, 0.04), highwayMat);
        deck.receiveShadow = true;
        deck.castShadow = true;
        transportGroup.add(deck);
        const under = new THREE.Mesh(ribbon(curve, () => 17, rt.heightAt, samples, 14, -0.65), deckMat);
        under.castShadow = true;
        transportGroup.add(under);
        // Flush paved interchange junction pads where the highway meets District A & B roads
        const juncMat = new THREE.MeshStandardMaterial({ map: TEX.asphaltYard, color: 0x626770, roughness: 0.86, polygonOffset: true, polygonOffsetFactor: -2, polygonOffsetUnits: -2 });
        for (const [jp, jy] of [[pa, yA], [pb, yB]]) {
          const junc = new THREE.Mesh(new THREE.CircleGeometry(10.5, 24).rotateX(-Math.PI / 2), juncMat);
          junc.position.set(jp.x, jy + 0.21, jp.z);
          junc.receiveShadow = true;
          transportGroup.add(junc);
        }
        // Build unified continuous trip: District A city street -> Highway -> District B city street!
        const trip = buildUnifiedHighwayTrip(A, B, anchorA, anchorB, curve, rt.heightAt, samples);
        const maxPerLane = Math.max(1, Math.floor(trip.total / 95));
        const nPerLane = THREE.MathUtils.clamp(Math.min(Math.round((link.weight || 4) / 4), maxPerLane), 1, 9);
        const carColors = [[0.85, 0.16, 0.14], [0.14, 0.36, 0.78], [0.92, 0.92, 0.94], [0.18, 0.2, 0.22], [0.8, 0.62, 0.15]];
        for (const d of [1, -1]) {
          for (let i = 0; i < nPerLane; i++) {
            const isCar = i % 3 === 1; // Mix inter-city passenger cars & freight trucks seamlessly!
            const ref = {};
            if (isCar) {
              kitPool('car').add(ref, new THREE.Matrix4(), { aging: 0, tint: carColors[(li + i) % carColors.length] });
            } else {
              kitPool('truck').add(ref, new THREE.Matrix4(), { aging: 0, tint: [0.7 + hash(`t${li}${d}${i}`) * 0.35, 0.82, 0.8 + hash(`u${li}${d}${i}`) * 0.25] });
            }
            vehicles.push({
              kind: 'road',
              ref,
              link: rt,
              trip,
              s: ((i + 0.5) / nPerLane) * trip.total,
              speed: 17.5 + hash(`ts${li}${d}${i}`) * 2.5, // m/s (tightly matched + anti-stacking headway!)
              dir: d,
              lane: 2.3,
            });
          }
        }
      } else if (mode === 'rail') {
        const deck = new THREE.Mesh(ribbon(curve, () => 10, rt.heightAt, samples, 10, 0.2), railMat);
        deck.castShadow = true;
        deck.receiveShadow = true;
        transportGroup.add(deck);
        for (let s = 0; s <= rt.length; s += 50) {
          const t = s / rt.length;
          const p = curve.getPointAt(t);
          const tan = curve.getTangentAt(t);
          kitPool('catenary_mast').add({}, trsMatrix(p.x, rt.heightAt(t) + 0.2, p.z, Math.atan2(tan.x, tan.z) + Math.PI / 2), { aging: 0 });
        }
        for (const d of [1, -1]) {
          const cars = [];
          for (let c = 0; c < 8; c++) {
            const ref = {};
            kitPool(c === 0 || c === 7 ? 'hsr_head' : 'hsr_mid').add(ref, new THREE.Matrix4(), { aging: 0 });
            cars.push({ ref, rear: c === 7 });
          }
          vehicles.push({ kind: 'train', cars, link: rt, t: d > 0 ? 0.1 : 0.6, speed: 55 / rt.length, dir: d, lane: d > 0 ? 2.2 : -2.2 });
        }
      } else if (mode === 'metro') {
        // Prominent illuminated Metro Stations snapped to real city streets + glowing translucent cutaway tunnel + animated 4-car purple metro trains!
        kitPool('metro_entrance').add({}, trsMatrix(pa.x, yA + 0.14, pa.z, Math.atan2(dir.x, dir.z)), { aging: 0 });
        kitPool('metro_entrance').add({}, trsMatrix(pb.x, yB + 0.14, pb.z, Math.atan2(-dir.x, -dir.z)), { aging: 0 });
        const tunnelPts = Array.from({ length: 48 }, (_, i) => {
          const tt = i / 47;
          const pt = curve.getPointAt(tt);
          return V(pt.x, rt.heightAt(tt) + 1.4, pt.z);
        });
        const tunnelCurve = new THREE.CatmullRomCurve3(tunnelPts);
        const tube = new THREE.Mesh(
          new THREE.TubeGeometry(tunnelCurve, 56, 2.8, 12, false),
          new THREE.MeshStandardMaterial({
            color: 0x7c3aed,
            emissive: 0x5b21b6,
            emissiveIntensity: 0.75,
            roughness: 0.25,
            transparent: true,
            opacity: 0.42,
            depthWrite: false,
          })
        );
        tube.userData.metro = true;
        transportGroup.add(tube);
        // Animated 4-car purple metro trains gliding between both stations!
        for (const d of [1, -1]) {
          const cars = [];
          for (let c = 0; c < 4; c++) {
            const ref = {};
            kitPool('metro_car').add(ref, new THREE.Matrix4(), { aging: 0 });
            cars.push({ ref, rear: false });
          }
          vehicles.push({ kind: 'metro_train', cars, link: rt, t: d > 0 ? 0.15 : 0.65, speed: 32 / Math.max(80, rt.length), dir: d, lane: d > 0 ? 1.8 : -1.8 });
        }
      }
      if (mode === 'highway' || mode === 'rail') {
        for (let s = 24; s < rt.length - 24; s += 36) {
          const t = s / rt.length;
          const p = curve.getPointAt(t);
          const topY = rt.heightAt(t);
          const botY = Math.min(groundY(p.x, p.z) - 2, 0);
          const pierH = topY - botY;
          if (pierH < 3) continue;
          const tan = curve.getTangentAt(t);
          kitPool('viaduct_pier').add({}, trsMatrix(p.x, botY, p.z, Math.atan2(tan.x, tan.z) + Math.PI / 2, mode === 'rail' ? 0.8 : 1.4, pierH, 1), { aging: 0 });
        }
      }
    }
    rt.samples = Array.from({ length: 41 }, (_, i) => {
      const t = i / 40;
      return rt.curve.getPointAt(t).setY(rt.heightAt(t));
    });
    linkRuntime.push(rt);
  });
  buildLinkPins();
}

const _tan = new THREE.Vector3();
function updateVehicles(dt) {
  for (const v of vehicles) {
    if (v.kind === 'plane') {
      const st = v.leg.evalState(v.t);
      const s = v.t * v.leg.length;
      // ATC runway clearance: if waiting at departure threshold, hold until departure runway is clear!
      let hold = false;
      if (s < 35) {
        for (const o of vehicles) {
          if (o === v || o.kind !== 'plane' || o.depId !== v.depId) continue;
          const os = o.t * o.leg.length;
          if (os > s && os < 360) {
            hold = true;
            break;
          }
        }
      }
      if (!hold) {
        v.t += v.baseSpeed * st.speedMul * dt;
        if (v.t >= 1) v.t -= 1;
      }
      const cur = v.leg.evalState(v.t);
      const yaw = Math.atan2(cur.tan.x, cur.tan.z);
      v.ref.pool.setMatrix(v.ref.idx, trsRef(cur.pos.x, cur.y, cur.pos.z, yaw, 1, 1, 1, cur.pitch, cur.roll));
      continue;
    }
    if (v.kind === 'road') {
      // Real car-following anti-stacking: enforce >= 36m minimum headway to any vehicle ahead on the same lane!
      const total = v.trip.total;
      let minAhead = Infinity;
      for (const o of vehicles) {
        if (o === v || o.kind !== 'road' || o.link !== v.link || o.dir !== v.dir) continue;
        let gap = (o.s - v.s) * v.dir;
        if (gap <= 0) gap += total;
        if (gap < minAhead) minAhead = gap;
      }
      const MIN_GAP = 36;
      const effSpeed = minAhead < MIN_GAP ? 0 : minAhead < MIN_GAP + 24 ? v.speed * ((minAhead - MIN_GAP) / 24) : v.speed;
      v.s = ((v.s + effSpeed * dt * v.dir) % total + total) % total;
      const st = sampleTrip(v.trip, v.s, v.dir);
      v.ref.pool.setMatrix(v.ref.idx, trsRef(st.x + st.sideX * v.lane, st.y, st.z + st.sideZ * v.lane, st.yaw, 1, 1, 1, st.pitch));
      continue;
    }
    const rt = v.link;
    v.t += v.speed * dt * v.dir;
    if (v.t > 1) v.t -= 1;
    if (v.t < 0) v.t += 1;
    if (v.kind === 'train' || v.kind === 'metro_train') {
      const spacing = (v.kind === 'metro_train' ? 16.6 : 25.5) / rt.length;
      v.cars.forEach((c, i) => {
        let t = v.t - i * spacing * v.dir;
        t = ((t % 1) + 1) % 1;
        const p = rt.curve.getPointAt(t);
        rt.curve.getTangentAt(t, _tan);
        if (v.dir < 0) _tan.negate();
        const side = V(-_tan.z, 0, _tan.x).normalize();
        const ry = Math.atan2(_tan.x, _tan.z) + (c.rear ? Math.PI : 0);
        c.ref.pool.setMatrix(c.ref.idx, trsRef(p.x + side.x * v.lane, rt.heightAt(t) + 0.25, p.z + side.z * v.lane, ry));
      });
      continue;
    }
  }
}

// Street traffic inside districts — drives along each district's true road polylines!
const streetCars = [];
function buildStreetTraffic() {
  streetCars.length = 0;
  const palette = [
    [0.8, 0.12, 0.1],
    [0.1, 0.3, 0.7],
    [0.9, 0.9, 0.9],
    [0.15, 0.15, 0.17],
    [0.75, 0.6, 0.1],
    [0.2, 0.5, 0.3],
    [0.6, 0.62, 0.65],
  ];
  for (const d of state.model.districts) {
    if (d.offline || !d.roads?.length) continue;
    // Precompute polyline cumulative lengths for smooth car driving
    const paths = d.roads
      .map((rd) => {
        const pts = rd.points;
        const cum = [0];
        let total = 0;
        for (let k = 1; k < pts.length; k++) {
          total += Math.hypot(pts[k][0] - pts[k - 1][0], pts[k][1] - pts[k - 1][1]);
          cum.push(total);
        }
        return { pts, cum, total, width: rd.width };
      })
      .filter((p) => p.total > 20);
    if (!paths.length) continue;

    const lots = state.model.lots.slice(d.lotStart, d.lotStart + d.lotCount);
    const active = lots.filter((l) => l.stage === 'construction' && (l.aging ?? 9) <= 4).length;
    const built = lots.filter((l) => l.stage === 'built').length;
    const n = THREE.MathUtils.clamp(Math.round(active * 0.25 + built * 0.12 + d.superblocks), 4, 140);
    for (let i = 0; i < n; i++) {
      const h = hash(`${d.id}car${i}`);
      const path = paths[Math.floor(hashN(`${d.id}rp`, i) * paths.length)];
      const ref = {};
      kitPool('car').add(ref, new THREE.Matrix4(), { aging: 0, tint: palette[Math.floor(h * palette.length)] });
      streetCars.push({
        ref,
        d,
        path,
        pos: hashN(`${d.id}p`, i) * path.total,
        dir: hashN(`${d.id}d`, i) < 0.5 ? 1 : -1,
        speed: 8 + hashN(`${d.id}s`, i) * 6,
      });
    }
  }
}

function updateStreetTraffic(dt) {
  for (const c of streetCars) {
    const p = c.path;
    c.pos += c.dir * c.speed * dt;
    if (c.pos > p.total) c.pos -= p.total;
    if (c.pos < 0) c.pos += p.total;
    // Find segment containing c.pos
    let k = 1;
    while (k < p.cum.length - 1 && p.cum[k] < c.pos) k++;
    const segLen = Math.max(0.001, p.cum[k] - p.cum[k - 1]);
    const f = (c.pos - p.cum[k - 1]) / segLen;
    const ax = p.pts[k - 1][0];
    const az = p.pts[k - 1][1];
    const bx = p.pts[k][0];
    const bz = p.pts[k][1];
    let tx = (bx - ax) / segLen;
    let tz = (bz - az) / segLen;
    if (c.dir < 0) {
      tx = -tx;
      tz = -tz;
    }
    const lane = 1.8;
    const nx = -tz;
    const nz = tx;
    const wx = c.d.x + ax + (bx - ax) * f + nx * lane;
    const wz = c.d.z + az + (bz - az) * f + nz * lane;
    c.ref.pool.setMatrix(c.ref.idx, trsRef(wx, districtElev(c.d) + 0.1, wz, Math.atan2(tx, tz)));
  }
}

// ============================================================================
// Data layers (overlays) + selection highlighting
// ============================================================================
const _c = new THREE.Color();
const OVERLAY_NONE = [0, 0, 0, 0];
let blockedImpact = null;

function computeBlockedImpact() {
  const impact = new Map();
  state.model.lots.forEach((l, i) => {
    if (l.status !== 'blocked') return;
    impact.set(i, 0);
    for (const [w, depth] of transitive(i, down, 2000)) if (!impact.has(w) || impact.get(w) > depth) impact.set(w, depth);
  });
  return impact;
}

function overlayFor(li) {
  const lot = state.model.lots[li];
  const sel = state.selected;
  if (sel && sel.type === 'lot') {
    if (sel.index === li) return [0.3, 0.75, 1.0, 0.55];
    if (sel.ups?.has(li)) return [0.13, 0.77, 0.37, 0.5];
    if (sel.downs?.has(li)) return [0.96, 0.62, 0.04, 0.5];
  }
  switch (state.layer) {
    case 'zoning':
      _c.setHex(ZONE_COLOR[lot.zone]);
      return [_c.r, _c.g, _c.b, 0.55];
    case 'freshness':
      if (lot.status === 'completed') return [0.55, 0.62, 0.7, 0.35];
      if (lot.aging === null) return [0.8, 0.82, 0.85, 0.3];
      _c.set(AGING_COLORS[lot.aging]);
      return [_c.r, _c.g, _c.b, 0.75];
    case 'blocked': {
      if (!blockedImpact) blockedImpact = computeBlockedImpact();
      if (!blockedImpact.has(li)) return [0.6, 0.62, 0.66, 0.45];
      const depth = blockedImpact.get(li);
      if (depth === 0) return [0.9, 0.1, 0.1, 0.8];
      return [1.0, 0.55 - Math.min(0.35, depth * 0.06), 0.1, 0.7];
    }
    case 'agents':
      if (lot.claims > 0 || lot.sessionStale !== undefined) return lot.sessionStale ? [0.96, 0.62, 0.04, 0.7] : [0.0, 0.85, 1.0, 0.75];
      return [0.6, 0.62, 0.66, 0.4];
    case 'deps':
      return [0.62, 0.64, 0.68, 0.35];
    default:
      return OVERLAY_NONE;
  }
}

function applyOverlays() {
  if (!state.model) return;
  for (let li = 0; li < state.model.lots.length; li++) {
    const ov = overlayFor(li);
    for (const ref of lotRefs[li] || []) {
      const p = ref.pool;
      if (!p || ref.idx < 0) continue;
      if (p.kind === 'building') {
        // Keep Human Boss & AI Agent workers in their vivid signature outfit colors (never wash them out with data-layer tint!)
        if (ref.kind === 'crew') p.overlay.setXYZW(ref.idx, 0, 0, 0, 0);
        else p.overlay.setXYZW(ref.idx, ov[0], ov[1], ov[2], ov[3]);
        p.dirty = true;
      } else if (ref.kind === 'base') {
        const lot = state.model.lots[li];
        const base =
          lot.stage === 'zoned' ? _c.setHex(ZONE_COLOR[lot.zone]) : lot.stage === 'built' ? _c.setHex(ZONE_COLOR[lot.zone]).lerp(WHITE, 0.82) : dirtColor(lot.aging);
        const c = new THREE.Color().copy(base).lerp(new THREE.Color(ov[0], ov[1], ov[2]), ov[3]);
        p.mesh.setColorAt(ref.idx, c);
        p.dirty = true;
      }
    }
  }
  if (depLines) depLines.visible = state.layer === 'deps';
  for (const o of transportGroup.children) if (o.userData.metro) o.material.opacity = state.layer === 'deps' || state.layer === 'normal' ? 0.9 : 0.4;
  renderLegend();
}

function renderLegend() {
  const item = (color, label) => `<span class="legend-item"><i class="legend-swatch" style="background:${color}"></i>${esc(label)}</span>`;
  let html = '';
  if (state.layer === 'zoning') html = Object.entries(ZONE_COLOR).map(([k, v]) => item(`#${v.toString(16).padStart(6, '0')}`, ZONE_LABEL[k])).join('');
  else if (state.layer === 'freshness') html = `${item(AGING_COLORS[0], '0 级 热火朝天')}${item(AGING_COLORS[4], '4 级')}${item(AGING_COLORS[7], '7 级')}${item(AGING_COLORS[10], '10 级 荒废')}${item('#8c9db3', '已竣工(不老化)')}<span class="legend-item">每 2.5 天 +1 级</span>`;
  else if (state.layer === 'blocked') html = `${item('#e51a1a', '阻塞')}${item('#ff8c1a', '受阻下游')}${item('#9aa0a8', '无关')}`;
  else if (state.layer === 'agents') html = `${item('#00d9ff', '有 Agent 认领')}${item('#f59e0b', '会话久未 checkpoint')}`;
  else if (state.layer === 'deps') html = `${item('#22c55e', '上游已完成')}${item('#0ea5e9', '上游施工中')}${item('#ef4444', '上游阻塞')}${item('#94a3b8', '上游未开工')}<span class="legend-item">光点 = 成果流向</span>`;
  else html = Object.entries(MODE_LABEL).map(([k, v]) => item(MODE_COLOR[k], v)).join('') + '<span class="legend-item">虚线框 = 推断</span>';
  dom.legend.innerHTML = html;
}

// ============================================================================
// Labels (district pins, link pins)
// ============================================================================
let districtPins = [];
let linkPins = [];

function districtStats(d) {
  const s = { built: 0, construction: 0, halted: 0, pending: 0, hot: 0, derelict: 0 };
  for (let i = d.lotStart; i < d.lotStart + (d.lotCount || 0); i++) {
    const l = state.model.lots[i];
    if (l.stage === 'built') s.built++;
    else if (l.stage === 'construction') s.construction++;
    else if (l.stage === 'halted') s.halted++;
    else if (l.stage === 'prepared' || l.stage === 'zoned') s.pending++;
    if (l.aging !== null && l.aging <= HOT_AGING) s.hot++;
    if (l.aging !== null && l.aging >= 8) s.derelict++;
  }
  s.total = d.lotCount || 0;
  s.pct = s.total ? Math.round((s.built / s.total) * 1000) / 10 : 0;
  return s;
}

function buildDistrictPins() {
  districtPins.forEach((p) => p.el.remove());
  districtPins = state.model.districts.map((d, i) => {
    const el = document.createElement('button');
    el.type = 'button';
    el.className = `district-pin${d.offline ? ' offline' : ''}`;
    const s = d.offline ? null : districtStats(d);
    el.innerHTML = d.offline
      ? `${esc(d.name)}<small>失联城区 · 需 awr doctor</small>`
      : `${esc(d.name)}<small>${esc(d.layoutLabel || '')} · ${s.total} 栋 · 竣工 ${s.pct}% · 施工 ${s.construction}</small>`;
    el.addEventListener('click', () => selectDistrict(i));
    dom.labels.appendChild(el);
    return { el, pos: V(d.x + d.size / 2, districtElev(d) + (d.offline ? 20 : 60 + Math.min(220, d.size * 0.12)), d.z + d.size / 2) };
  });
}

function buildLinkPins() {
  linkPins.forEach((p) => p.el.remove());
  linkPins = linkRuntime.map((rt) => {
    const el = document.createElement('button');
    el.type = 'button';
    el.className = `link-pin${rt.link.inferred ? ' inferred' : ''}`;
    el.style.background = MODE_COLOR[rt.mode];
    el.textContent = `${MODE_LABEL[rt.mode]}${rt.link.weight > 1 ? ` · ${rt.link.weight}` : ''}`;
    el.addEventListener('click', () => selectLink(rt.index));
    dom.labels.appendChild(el);
    const mid = rt.curve.getPointAt(0.5);
    return { el, pos: V(mid.x, rt.heightAt(0.5) + 12, mid.z) };
  });
}

let crewPins = [];
function buildCrewPins() {
  crewPins.forEach((p) => p.el.remove());
  crewPins = [];
  // Pick up to 24 active construction sites with Boss + Agent teams to surface floating badges when zoomed in!
  const seen = new Set();
  for (const w of workers) {
    if (w.role !== 'boss' || seen.has(w.lot)) continue;
    seen.add(w.lot);
    if (crewPins.length >= 24) break;
    const lot = state.model.lots[w.lot];
    const dist = state.model.districts[lot.district];
    const prof = lot.agentProfile || AGENT_PROFILES.generic;
    const el = document.createElement('button');
    el.type = 'button';
    el.className = 'crew-pin';
    el.innerHTML = `<span class="crew-dot" style="background:${prof.color}"></span>👔 老板 · 🤖 ${esc(prof.label.replace(' 工程师', ''))} · ${esc(lot.key)}`;
    el.addEventListener('click', () => selectLot(w.lot));
    dom.labels.appendChild(el);
    crewPins.push({ el, pos: V(lot.cx ?? lot.wx + lot.w / 2, districtElev(dist) + LOT_Y + Math.min(26, (lot.baseH || 12) + 6), lot.cz ?? lot.wz + lot.d / 2), lot: w.lot });
  }
}

const _proj = new THREE.Vector3();
const placedRects = [];
function projectPins() {
  const w = window.innerWidth;
  const h = window.innerHeight;
  const docked = w > 900 && !state.clean;
  const camDist = camera.position.distanceTo(controls.target);
  const showCrews = camDist < 540 || state.layer === 'agents';
  placedRects.length = 0;
  // big districts first, then transport pills, then close-up Boss+Agent crew badges
  const ordered = [
    ...districtPins.map((p, i) => ({ p, prio: 1e6 + (state.model.districts[i].lotCount || 0) })),
    ...linkPins.map((p) => ({ p, prio: 100 })),
    ...(showCrews ? crewPins.map((p) => ({ p, prio: 10 })) : []),
  ].sort((a, b) => b.prio - a.prio);
  if (!showCrews) for (const cp of crewPins) cp.el.style.display = 'none';
  for (const { p } of ordered) {
    _proj.copy(p.pos).project(camera);
    if (_proj.z > 1) {
      p.el.style.display = 'none';
      continue;
    }
    p.el.style.display = 'block';
    if (!p.w) {
      p.w = p.el.offsetWidth || 120;
      p.h = p.el.offsetHeight || 24;
    }
    const x = (_proj.x * 0.5 + 0.5) * w;
    let y = (-_proj.y * 0.5 + 0.5) * h;
    const isLink = p.el.classList.contains('link-pin');
    const rectAt = (yy) => (isLink ? [x - p.w / 2, yy - p.h / 2, x + p.w / 2, yy + p.h / 2] : [x - p.w / 2, yy - p.h, x + p.w / 2, yy]);
    const hits = (r) => placedRects.some((q) => r[0] < q[2] + 4 && r[2] + 4 > q[0] && r[1] < q[3] + 3 && r[3] + 3 > q[1]);
    let rect = rectAt(y);
    let tries = 0;
    while (hits(rect) && tries < 3) {
      y -= p.h + 4;
      rect = rectAt(y);
      tries++;
    }
    const hidden = hits(rect);
    if (!hidden) placedRects.push(rect);
    p.el.style.left = `${x}px`;
    p.el.style.top = `${y}px`;
    p.el.style.pointerEvents = hidden ? 'none' : 'auto';
    p.el.style.opacity = hidden ? '0' : docked && (x < 275 || x > w - 305 || y < 64 || y > h - 54) ? '0.2' : '1';
  }
}

// Level of detail: tiny props only render when the camera is close enough to see them.
const LOD_RULES = [
  [1400, ['worker', 'boss_owner', 'agent_claude', 'agent_gemini', 'agent_codex', 'arm_claude', 'arm_gemini', 'arm_codex', 'arm_generic', 'crew_spark']],
  [1400, ['car', 'excavator', 'pile', 'halt_sign']],
  [1900, ['stakes_s', 'stakes_m', 'stakes_l', 'stakes_xl', 'fence_s', 'fence_m', 'fence_l', 'fence_xl', 'street_lamp']],
];
function applyLod() {
  const dist = camera.position.distanceTo(controls.target);
  for (const [limit, names] of LOD_RULES) {
    for (const n of names) {
      const pool = pools.get(n);
      if (pool) pool.mesh.visible = dist < limit;
    }
  }
}

// ============================================================================
// HUD panels
// ============================================================================
function renderRegionPanel() {
  const m = state.model;
  const tot = { built: 0, construction: 0, halted: 0, pending: 0 };
  for (const l of m.lots) {
    if (l.stage === 'built') tot.built++;
    else if (l.stage === 'construction') tot.construction++;
    else if (l.stage === 'halted') tot.halted++;
    else if (l.stage === 'prepared' || l.stage === 'zoned') tot.pending++;
  }
  const pct = m.lots.length ? (tot.built / m.lots.length) * 100 : 0;
  dom.ring.style.strokeDashoffset = String(263.89 * (1 - pct / 100));
  dom.pct.textContent = `${pct.toFixed(1)}%`;
  const live = m.districts.filter((d) => !d.offline);
  dom.totalTasks.textContent = `${m.lots.length} 栋建筑`;
  dom.totalSub.textContent = `${live.length} 城区 · ${m.edges.length} 依赖`;
  dom.totalLinks.textContent = `${m.links.length} 条城际交通（${m.links.filter((l) => l.inferred).length} 条推断）`;
  dom.cntConstruction.textContent = tot.construction;
  dom.cntBuilt.textContent = tot.built;
  dom.cntPending.textContent = tot.pending;
  dom.cntHalted.textContent = tot.halted;
  dom.regionMeta.textContent = state.basis === 'wall' ? '老化按真实时间' : '老化按项目最后活动';
  dom.subtitle.textContent = `${live.length} 个项目 · ${m.lots.length} 个任务 · 约 ${Math.round(regionExtent().w / 100) / 10}km × ${Math.round(regionExtent().d / 100) / 10}km`;
  const totalProjects = state.region?.projects?.length || m.districts.length;
  const hiddenCount = Math.max(0, totalProjects - m.districts.length);
  dom.districtMeta.textContent = hiddenCount ? `${m.districts.length}/${totalProjects} 城区` : `${m.districts.length} 城区`;
  dom.districtList.innerHTML = m.districts
    .map((d, i) => {
      const hideBtn = `<button type="button" class="district-hide-btn" data-hide-project="${esc(d.id)}" title="隐藏「${esc(d.name)}」" aria-label="隐藏 ${esc(d.name)}">✕</button>`;
      if (d.offline) {
        return `<div class="district-row offline" data-district="${i}">
          <div class="district-top"><span>${esc(d.name)}</span><span class="district-top-right"><span>失联</span>${hideBtn}</span></div>
          <div class="district-meta"><span>${esc((d.error || '').slice(0, 70))}</span></div>
        </div>`;
      }
      const s = districtStats(d);
      const seg = (n, c) => (s.total ? `<i style="width:${(n / s.total) * 100}%;background:${c}"></i>` : '');
      const sel = state.selected?.type === 'district' && state.selected.index === i ? ' selected' : '';
      return `<div class="district-row${sel}" data-district="${i}">
        <div class="district-top"><span>${esc(d.name)}</span><span class="district-top-right"><span style="color:var(--green)">${s.pct}%</span>${hideBtn}</span></div>
        <div class="district-bar">${seg(s.built, '#10b981')}${seg(s.construction, '#0ea5e9')}${seg(s.halted, '#ef4444')}${seg(s.pending, '#cbd5e1')}</div>
        <div class="district-meta"><span>${esc(d.layoutLabel || '')}</span><span>${s.total} 栋</span><span>施工 ${s.construction}</span><span>热 ${s.hot}</span><span>荒废 ${s.derelict}</span></div>
      </div>`;
    })
    .join('');

  // Render compact restore bar for hidden projects
  const hiddenList = (state.region?.projects || []).filter((p) => state.hiddenProjects.has(p.id));
  if (hiddenList.length) {
    dom.hiddenStrip.hidden = false;
    dom.hiddenStrip.innerHTML = `
      <div class="hidden-strip-head">
        <span>已隐藏 ${hiddenList.length} 个项目</span>
        <button type="button" class="btn btn-xs" data-restore-all="1">全部恢复</button>
      </div>
      <div class="hidden-chips">${hiddenList.map((p) => `<button type="button" class="hidden-chip" data-show-project="${esc(p.id)}" title="点击恢复显示「${esc(p.name)}」">+ ${esc(p.name)}</button>`).join('')}</div>`;
  } else {
    dom.hiddenStrip.hidden = true;
    dom.hiddenStrip.innerHTML = '';
  }
  if (dom.projectModal?.open) renderProjectModal();
  const fenced = m.districts.filter((d) => d.fenced).map((d) => d.name);
  dom.fence.textContent = fenced.length ? `只读 · ${fenced.join('、')} 迁移中` : '只读';
}

function agingBar(aging) {
  if (aging === null) return '<span style="color:var(--muted)">不适用</span>';
  return `<div class="aging-bar">${Array.from({ length: MAX_AGING }, (_, i) => `<i style="background:${i < aging ? AGING_COLORS[aging] : ''}"></i>`).join('')}</div>`;
}

function selectLot(li, fly = true) {
  const lot = state.model.lots[li];
  state.selected = { type: 'lot', index: li, ups: transitive(li, up, 120), downs: transitive(li, down, 120) };
  const d = state.model.districts[lot.district];
  if (fly) flyTo(V(lot.wx + lot.w / 2, (lot.h || 10) * 0.5, lot.wz + lot.d / 2), Math.max(70, (lot.h || 10) * 2.6));
  const days = lot.lastEventAt ? ((Date.now() - lot.lastEventAt) / 86400000).toFixed(1) : null;
  const pill = (i) => `<button type="button" class="dep-pill" data-lot="${i}">${esc(state.model.lots[i].key)}</button>`;
  dom.inspectorMeta.textContent = `${d.name} · ${lot.milestone}`;
  dom.inspector.innerHTML = `
    <div class="inspector-key"><span>${esc(lot.key)}</span><span class="badge badge-${esc(lot.status)}">${esc(STATUS_LABEL[lot.status] || lot.status)}</span></div>
    <h3 class="inspector-title">${esc(lot.title)}</h3>
    <dl class="kv">
      <dt>建筑</dt><dd>${esc(ZONE_LABEL[lot.zone])} · ${lot.level} 级 · ${esc(STAGE_LABEL[lot.stage])}</dd>
      <dt>依赖</dt><dd>被 ${lot.dependents} 个任务依赖 · 地层深度 ${lot.depth}</dd>
      <dt>最近事件</dt><dd>${days ? `${days} 天前` : '从未有事件'}</dd>
      <dt>老化</dt><dd>${lot.aging === null ? (lot.status === 'completed' ? '已竣工，永不衰败' : '未开工') : `${lot.aging} / 10 级`}${agingBar(lot.aging)}</dd>
      ${lot.stage === 'construction' ? `<dt>业主 / 团队</dt><dd>👔 人类老板监工 · 🤖 ${esc((lot.agentProfile || agentProfileFor(lot, d)).label)}${lot.agentProfile?.rawAgent ? ` (${esc(lot.agentProfile.rawAgent)})` : ''}</dd>` : ''}
      ${lot.claims ? `<dt>认领</dt><dd>${lot.claims} 个 Agent 会话</dd>` : ''}
    </dl>
    ${lot.blocker ? `<div class="inspector-section"><div class="inspector-label">阻塞原因</div><div style="color:var(--red)">${esc(lot.blocker)}</div></div>` : ''}
    ${lot.next ? `<div class="inspector-section"><div class="inspector-label">下一步</div><div>${esc(lot.next)}</div></div>` : ''}
    ${up[li].length ? `<div class="inspector-section"><div class="inspector-label">上游（依赖它们，绿色）${up[li].length}</div><div class="dep-pills">${up[li].slice(0, 12).map(pill).join('')}</div></div>` : ''}
    ${down[li].length ? `<div class="inspector-section"><div class="inspector-label">下游（依赖它，橙色）${down[li].length}</div><div class="dep-pills">${down[li].slice(0, 12).map(pill).join('')}</div></div>` : ''}`;
  updateFocusLines();
  applyOverlays();
}

function selectLink(index) {
  const rt = linkRuntime.find((r) => r.index === index);
  if (!rt) return;
  state.selected = { type: 'link', index };
  const ds = state.model.districts;
  const mid = rt.curve.getPointAt(0.5);
  flyTo(V(mid.x, rt.heightAt(0.5), mid.z), Math.min(1600, rt.length * 0.7));
  const consumer = ds[rt.A];
  const samples = (rt.link.samples || [])
    .map((k) => {
      const li = state.model.lots.findIndex((l) => l.district === rt.A && l.key === k);
      return li >= 0 ? `<button type="button" class="dep-pill" data-lot="${li}">${esc(k)}</button>` : '';
    })
    .join('');
  dom.inspectorMeta.textContent = `${MODE_LABEL[rt.mode]}${rt.link.inferred ? ' · 推断' : ' · 声明'}`;
  dom.inspector.innerHTML = `
    <div class="inspector-key"><span>${esc(consumer.name)} → ${esc(ds[rt.B].name)}</span><span class="badge" style="color:${MODE_COLOR[rt.mode]}">${MODE_LABEL[rt.mode]}</span></div>
    <dl class="kv">
      <dt>方向</dt><dd>${esc(consumer.name)} 依赖 ${esc(ds[rt.B].name)}</dd>
      <dt>来源</dt><dd>${rt.link.inferred ? `推断（${rt.link.basis === 'nested' ? '仓库嵌套' : '任务文本提及'}）` : '在 region.json 中声明'}</dd>
      <dt>强度</dt><dd>${rt.link.weight}</dd>
      <dt>线路长度</dt><dd>${Math.round(rt.length)} m</dd>
    </dl>
    <div class="inspector-section"><div class="inspector-label">依据</div><div>${esc(rt.link.reason)}</div></div>
    ${samples ? `<div class="inspector-section"><div class="inspector-label">样例任务</div><div class="dep-pills">${samples}</div></div>` : ''}
    <div class="inspector-section" style="color:var(--muted)">AWR 本身不允许跨项目依赖，所以项目间关系来自 region.json 声明或自动推断；推断项可确认后写入 region.json。</div>`;
  updateFocusLines();
  applyOverlays();
}

function selectDistrict(i) {
  const d = state.model.districts[i];
  state.selected = { type: 'district', index: i };
  flyTo(V(d.x + d.size / 2, 0, d.z + d.size / 2), Math.max(260, d.size * 1.15));
  dom.inspectorMeta.textContent = d.offline ? '失联城区' : '城区';
  if (d.offline) {
    dom.inspector.innerHTML = `<div class="inspector-key"><span>${esc(d.name)}</span></div><div class="inspector-section">${esc(d.root)}</div><div class="inspector-section" style="color:var(--red)">${esc(d.error)}</div>`;
  } else {
    const s = districtStats(d);
    const sessions = d.sessions || [];
    const activeS = sessions.filter((x) => x.s === 'active');
    const staleS = activeS.filter((x) => !x.st || Date.now() - x.st > 7 * 86400000);
    dom.inspector.innerHTML = `
      <div class="inspector-key"><span>${esc(d.name)}</span><span class="badge badge-completed">${s.pct}%</span></div>
      <dl class="kv">
        <dt>目录</dt><dd style="word-break:break-all">${esc(d.root)}</dd>
        <dt>建筑</dt><dd>${s.total} 栋 · 竣工 ${s.built} · 施工 ${s.construction} · 停工 ${s.halted} · 待建 ${s.pending}</dd>
        <dt>节奏</dt><dd>热火朝天 ${s.hot} · 荒废 ${s.derelict}</dd>
        <dt>里程碑</dt><dd>${d.blocks.length} 个街区</dd>
        <dt>会话</dt><dd>${activeS.length} 个 active，其中 ${staleS.length} 个超过 7 天</dd>
        <dt>修订</dt><dd>REV ${d.revision}${d.fenced ? ' · Team 迁移只读' : ''}</dd>
      </dl>`;
  }
  updateFocusLines();
  applyOverlays();
  renderRegionPanel();
}

function clearSelection() {
  state.selected = null;
  updateFocusLines();
  applyOverlays();
}

// ============================================================================
// Camera helpers, picking, input
// ============================================================================
const fly = { active: false, cam: new THREE.Vector3(), look: new THREE.Vector3() };
function flyTo(look, dist) {
  const dir = camera.position.clone().sub(controls.target).normalize();
  if (dir.y < 0.35) dir.y = 0.35;
  dir.normalize();
  fly.look.copy(look);
  fly.cam.copy(look).addScaledVector(dir, dist);
  fly.active = true;
  setTour(false);
}

function frameRegion() {
  const e = regionExtent();
  fly.look.set(e.cx, 0, e.cz);
  fly.cam.set(e.cx + e.w * 0.25, Math.max(e.w, e.d) * 0.62, e.cz + e.d * 0.82);
  fly.active = true;
}

// Uniform grid for lot picking (64 m cells)
let lotGrid = new Map();
function buildLotGrid() {
  lotGrid = new Map();
  state.model.lots.forEach((l, i) => {
    for (let x = Math.floor(l.wx / 64); x <= Math.floor((l.wx + l.w) / 64); x++) {
      for (let z = Math.floor(l.wz / 64); z <= Math.floor((l.wz + l.d) / 64); z++) {
        const k = `${x},${z}`;
        if (!lotGrid.has(k)) lotGrid.set(k, []);
        lotGrid.get(k).push(i);
      }
    }
  });
}

const raycaster = new THREE.Raycaster();
const ndc = new THREE.Vector2();
const _box = new THREE.Box3();
const _hit = new THREE.Vector3();
const groundPlane = new THREE.Plane(new THREE.Vector3(0, 1, 0), 0);

function pick(ev) {
  ndc.set((ev.clientX / window.innerWidth) * 2 - 1, -(ev.clientY / window.innerHeight) * 2 + 1);
  raycaster.setFromCamera(ndc, camera);
  const ray = raycaster.ray;
  const ground = ray.intersectPlane(groundPlane, new THREE.Vector3());
  if (!ground || !state.model) return null;
  // walk cells between camera and ground hit (lots up to ~200 m tall)
  const start = ray.origin.clone();
  const steps = Math.ceil(start.distanceTo(ground) / 24);
  let best = null;
  let bestD = Infinity;
  const tested = new Set();
  for (let s = 0; s <= steps; s++) {
    const p = start.clone().lerp(ground, s / steps);
    if (p.y > 260) continue;
    const k = `${Math.floor(p.x / 64)},${Math.floor(p.z / 64)}`;
    if (tested.has(k)) continue;
    tested.add(k);
    for (const i of lotGrid.get(k) || []) {
      const l = state.model.lots[i];
      const y0 = districtElev(state.model.districts[l.district]);
      const r = Math.max(l.w, l.d) * 0.55;
      const cx = l.cx ?? l.wx + l.w / 2;
      const cz = l.cz ?? l.wz + l.d / 2;
      _box.min.set(cx - r, y0, cz - r);
      _box.max.set(cx + r, y0 + LOT_Y + (l.h || 1.2), cz + r);
      if (ray.intersectBox(_box, _hit)) {
        const d = _hit.distanceToSquared(ray.origin);
        if (d < bestD) {
          bestD = d;
          best = { type: 'lot', index: i };
        }
      }
    }
  }
  if (best) return best;
  // links: closest sample within ~18 m of the ray
  let bestLink = null;
  let bestLD = 18 * 18;
  for (const rt of linkRuntime) {
    for (const p of rt.samples) {
      const d = ray.distanceSqToPoint(p);
      if (d < bestLD) {
        bestLD = d;
        bestLink = { type: 'link', index: rt.index };
      }
    }
  }
  return bestLink;
}

let downAt = null;
dom.canvas.addEventListener('pointerdown', (e) => {
  downAt = { x: e.clientX, y: e.clientY };
  fly.active = false;
});
dom.canvas.addEventListener('pointerup', (e) => {
  if (!downAt || Math.hypot(e.clientX - downAt.x, e.clientY - downAt.y) > 6) return;
  const hit = pick(e);
  if (!hit) return clearSelection();
  if (hit.type === 'lot') selectLot(hit.index);
  else selectLink(hit.index);
});
let hoverPending = false;
dom.canvas.addEventListener('pointermove', (e) => {
  if (hoverPending) return;
  hoverPending = true;
  requestAnimationFrame(() => {
    hoverPending = false;
    const hit = pick(e);
    if (!hit) {
      dom.tip.classList.remove('visible');
      dom.canvas.style.cursor = 'grab';
      return;
    }
    dom.canvas.style.cursor = 'pointer';
    let html;
    if (hit.type === 'lot') {
      const l = state.model.lots[hit.index];
      html = `<div style="font-family:var(--font-mono);font-size:10.5px;color:var(--accent);font-weight:700">${esc(state.model.districts[l.district].name)} · ${esc(l.key)}</div>
        <div style="margin-top:3px;font-weight:600">${esc(l.title)}</div>
        <div style="margin-top:3px;font-size:10.5px;color:var(--muted)">${esc(STAGE_LABEL[l.stage])} · ${esc(ZONE_LABEL[l.zone])} ${l.level} 级${l.aging !== null ? ` · 老化 ${l.aging}/10` : ''}</div>`;
    } else {
      const rt = linkRuntime.find((r) => r.index === hit.index);
      html = `<div style="font-weight:700">${MODE_LABEL[rt.mode]}${rt.link.inferred ? '（推断）' : ''}</div><div style="font-size:11px">${esc(rt.link.reason)}</div>`;
    }
    dom.tip.innerHTML = html;
    dom.tip.style.left = `${Math.min(window.innerWidth - 320, e.clientX + 16)}px`;
    dom.tip.style.top = `${Math.min(window.innerHeight - 100, e.clientY + 14)}px`;
    dom.tip.classList.add('visible');
  });
});
dom.canvas.addEventListener('pointerleave', () => dom.tip.classList.remove('visible'));

dom.inspector.addEventListener('click', (e) => {
  const b = e.target.closest('[data-lot]');
  if (b) selectLot(Number(b.dataset.lot));
});
function setProjectVisible(projectId, show) {
  if (!state.region) return;
  const all = state.region.projects || [];
  if (!show) {
    const remaining = all.filter((p) => p.id !== projectId && !state.hiddenProjects.has(p.id));
    if (!remaining.length) {
      pushFeed('至少保留 1 个项目在地图上展示', 'blocked');
      if (dom.projectModal?.open) renderProjectModal();
      return;
    }
    state.hiddenProjects.add(projectId);
  } else {
    state.hiddenProjects.delete(projectId);
  }
  saveHiddenProjects();
  clearSelection();
  rebuildEverything({ keepCamera: false });
  const proj = all.find((p) => p.id === projectId);
  if (proj) pushFeed(show ? `已恢复显示「${proj.name}」` : `已隐藏项目「${proj.name}」`, 'info');
}

function applyProjectPreset(predicate, label) {
  if (!state.region) return;
  const all = state.region.projects || [];
  const keep = all.filter(predicate);
  if (!keep.length) {
    pushFeed(`没有符合「${label}」条件的项目`, 'blocked');
    return;
  }
  const keepIds = new Set(keep.map((p) => p.id));
  state.hiddenProjects = new Set(all.filter((p) => !keepIds.has(p.id)).map((p) => p.id));
  saveHiddenProjects();
  clearSelection();
  rebuildEverything({ keepCamera: false });
  pushFeed(`已切换筛选：${label}（展示 ${keep.length}/${all.length} 个项目）`, 'info');
}

function renderProjectModal() {
  if (!state.region) return;
  const all = state.region.projects || [];
  const visibleCount = all.filter((p) => !state.hiddenProjects.has(p.id)).length;
  dom.modalProjectCount.textContent = `已选 ${visibleCount} / ${all.length} 个项目`;
  const sorted = all.slice().sort((a, b) => (b.ok ? 1 : 0) - (a.ok ? 1 : 0) || (b.data?.tasks?.length || 0) - (a.data?.tasks?.length || 0));
  dom.modalProjectList.innerHTML = sorted
    .map((p) => {
      const checked = !state.hiddenProjects.has(p.id);
      const count = p.ok ? `${p.data?.tasks?.length || 0} 任务` : '失联';
      return `<label class="modal-proj-item${checked ? '' : ' is-hidden'}">
        <input type="checkbox" data-toggle-project="${esc(p.id)}"${checked ? ' checked' : ''} />
        <div class="modal-proj-info">
          <div class="modal-proj-name"><span>${esc(p.name)}</span><span class="modal-proj-badge${p.ok ? '' : ' offline'}">${esc(count)}</span></div>
          <div class="modal-proj-path">${esc(p.root || '')}</div>
        </div>
      </label>`;
    })
    .join('');
}

dom.districtList.addEventListener('click', (e) => {
  const hideBtn = e.target.closest('[data-hide-project]');
  if (hideBtn) {
    e.stopPropagation();
    setProjectVisible(hideBtn.dataset.hideProject, false);
    return;
  }
  const r = e.target.closest('[data-district]');
  if (r) selectDistrict(Number(r.dataset.district));
});
dom.hiddenStrip.addEventListener('click', (e) => {
  if (e.target.closest('[data-restore-all]')) {
    applyProjectPreset(() => true, '全部项目');
    return;
  }
  const chip = e.target.closest('[data-show-project]');
  if (chip) setProjectVisible(chip.dataset.showProject, true);
});
dom.btnManageProjects.addEventListener('click', () => {
  renderProjectModal();
  dom.projectModal.showModal();
});
dom.btnCloseModal.addEventListener('click', () => dom.projectModal.close());
dom.btnDoneModal.addEventListener('click', () => dom.projectModal.close());
dom.projectModal.addEventListener('click', (e) => {
  if (e.target === dom.projectModal) dom.projectModal.close();
});
dom.modalProjectList.addEventListener('change', (e) => {
  const cb = e.target.closest('[data-toggle-project]');
  if (cb) setProjectVisible(cb.dataset.toggleProject, cb.checked);
});
dom.btnFilterAll.addEventListener('click', () => applyProjectPreset(() => true, '全部项目'));
dom.btnFilterOnline.addEventListener('click', () => applyProjectPreset((p) => p.ok, '仅在线项目'));
dom.btnFilterMajor.addEventListener('click', () => applyProjectPreset((p) => p.ok && (p.data?.tasks?.length || 0) > 50, '仅重点项目'));

document.querySelectorAll('[data-layer]').forEach((b) =>
  b.addEventListener('click', () => {
    state.layer = b.dataset.layer;
    document.querySelectorAll('[data-layer]').forEach((x) => x.classList.toggle('active', x === b));
    blockedImpact = null;
    applyOverlays();
  })
);
document.querySelectorAll('[data-basis]').forEach((b) =>
  b.addEventListener('click', () => {
    state.basis = b.dataset.basis;
    document.querySelectorAll('[data-basis]').forEach((x) => x.classList.toggle('active', x === b));
    refreshAging(true);
    pushFeed(state.basis === 'wall' ? '老化改按真实时间计算' : '老化改按各项目最后一次活动计算', 'info');
  })
);
document.querySelectorAll('[data-time]').forEach((b) => b.addEventListener('click', () => applyTimeOfDay(b.dataset.time)));

function setTour(v) {
  state.tour = v;
  controls.autoRotate = v && !state.motionPaused;
  dom.btnTour.classList.toggle('active', v);
}
dom.btnTour.addEventListener('click', () => {
  if (!state.tour) {
    const e = regionExtent();
    controls.target.set(e.cx, 0, e.cz);
  }
  setTour(!state.tour);
});
dom.btnClean.addEventListener('click', () => {
  state.clean = !state.clean;
  dom.hud.classList.toggle('clean-mode', state.clean);
  dom.btnClean.classList.toggle('active', state.clean);
  dom.btnClean.textContent = state.clean ? '显示面板' : '纯净大屏';
});
dom.btnReset.addEventListener('click', () => {
  clearSelection();
  frameRegion();
});
dom.btnDemo.addEventListener('click', () => toggleDemo());

dom.search.addEventListener('input', () => {
  const q = dom.search.value.trim().toLowerCase();
  if (!q || !state.model) return dom.searchResults.classList.remove('open');
  const hits = [];
  for (let i = 0; i < state.model.lots.length && hits.length < 12; i++) {
    const l = state.model.lots[i];
    if (l.key.toLowerCase().includes(q) || l.title.toLowerCase().includes(q)) hits.push(i);
  }
  dom.searchResults.innerHTML = hits.length
    ? hits
        .map((i) => {
          const l = state.model.lots[i];
          return `<button type="button" class="search-hit" data-lot="${i}"><span><strong>${esc(l.key)}</strong> · ${esc(l.title.slice(0, 30))}</span><span class="badge badge-${esc(l.status)}">${esc(state.model.districts[l.district].name.slice(0, 10))}</span></button>`;
        })
        .join('')
    : '<div class="inspector-empty" style="padding:6px 8px">没有匹配的任务</div>';
  dom.searchResults.classList.add('open');
});
dom.searchResults.addEventListener('click', (e) => {
  const b = e.target.closest('[data-lot]');
  if (!b) return;
  selectLot(Number(b.dataset.lot));
  dom.searchResults.classList.remove('open');
  dom.search.value = '';
});
dom.search.addEventListener('keydown', (e) => {
  if (e.key === 'Enter') dom.searchResults.querySelector('[data-lot]')?.click();
});

window.addEventListener('resize', () => {
  camera.aspect = window.innerWidth / window.innerHeight;
  camera.updateProjectionMatrix();
  pipeline.resize();
});

// ============================================================================
// Model lifecycle: build, live updates, aging refresh, build demo
// ============================================================================
function decorateModel(model) {
  model.lots.forEach((l) => {
    const d = model.districts[l.district];
    l.uid = `${d.id}:${l.key}`;
  });
  // carry inspector text + session staleness onto lots
  const byUid = new Map(model.lots.map((l, i) => [l.uid, i]));
  for (const p of state.region.projects) {
    if (!p.data) continue;
    for (const t of p.data.tasks) {
      const i = byUid.get(`${p.id}:${t.k}`);
      if (i === undefined) continue;
      model.lots[i].blocker = t.b;
      model.lots[i].next = t.n;
    }
    for (const s of p.data.sessions || []) {
      if (s.s !== 'active' || !s.w) continue;
      const i = byUid.get(`${p.id}:${s.w}`);
      if (i === undefined) continue;
      const stale = !s.st || Date.now() - s.st > 7 * 86400000;
      const lot = model.lots[i];
      lot.sessionStale = lot.sessionStale === false ? false : stale;
    }
  }
  model.byUid = byUid;
  return model;
}

function rebuildEverything({ keepCamera = true } = {}) {
  const first = !state.model;
  const reg = visibleRegionData();
  if (!reg) return;
  state.model = decorateModel(buildRegionModel(reg, { timeBasis: state.basis }));
  blockedImpact = null;
  buildStaticWorld();
  buildLotGrid();
  buildAllLots();
  buildDependencyNetwork();
  buildTransport();
  finalizeTerrain();
  buildStreetTraffic();
  renderRegionPanel();
  renderer.shadowMap.needsUpdate = true;
  if (first || !keepCamera) frameRegion();
}

function refreshAging(force = false) {
  if (!state.model) return;
  const now = Date.now();
  let changed = 0;
  state.model.lots.forEach((l, i) => {
    const d = state.model.districts[l.district];
    const ref = state.basis === 'project' ? d.latestEvent || now : now;
    const a = agingLevel({ s: l.status, e: l.lastEventAt }, ref);
    if (a !== l.aging || force) {
      l.aging = a;
      buildLot(i);
      changed++;
    }
  });
  if (changed) {
    applyOverlays();
    renderRegionPanel();
    buildDistrictPins();
    renderer.shadowMap.needsUpdate = true;
  }
}

const bursts = [];
function spawnBurst(li, color = 0x10b981) {
  const l = state.model.lots[li];
  const ring = new THREE.Mesh(
    new THREE.RingGeometry(Math.max(l.w, l.d) * 0.45, Math.max(l.w, l.d) * 0.6, 48).rotateX(-Math.PI / 2),
    new THREE.MeshBasicMaterial({ color, transparent: true, opacity: 0.9, depthWrite: false })
  );
  ring.position.set(l.wx + l.w / 2, 0.5, l.wz + l.d / 2);
  scene.add(ring);
  bursts.push({ mesh: ring, age: 0 });
}

const growing = new Map(); // li -> { t, dur }
function startGrow(li, dur = 1.2) {
  growing.set(li, { t: 0, dur });
}

function updateGrowth(dt) {
  for (const [li, g] of growing) {
    g.t = Math.min(1, g.t + dt / g.dur);
    const e = 1 - Math.pow(1 - g.t, 3);
    for (const ref of lotRefs[li] || []) {
      if (!ref.grow || ref.idx < 0) continue;
      ref.pool.setMatrix(ref.idx, trsMatrix(ref.pos.x, ref.pos.y, ref.pos.z, ref.ry, ref.scale.x, Math.max(0.02, ref.scale.y * e), ref.scale.z));
    }
    if (g.t >= 1) growing.delete(li);
  }
}

function applyTaskChanges(projectId, tasks) {
  const p = state.region.projects.find((x) => x.id === projectId);
  if (p?.data) {
    const map = new Map(p.data.tasks.map((t, i) => [t.k, i]));
    for (const t of tasks) if (map.has(t.k)) p.data.tasks[map.get(t.k)] = t;
  }
  if (!state.model) return;
  for (const t of tasks) {
    const li = state.model.byUid.get(`${projectId}:${t.k}`);
    if (li === undefined) continue;
    const lot = state.model.lots[li];
    const prevStage = lot.stage;
    lot.status = t.s;
    lot.stage = { draft: 'zoned', planned: 'zoned', ready: 'prepared', in_progress: 'construction', blocked: 'halted', completed: 'built', cancelled: 'rubble' }[t.s] || 'zoned';
    lot.lastEventAt = t.e;
    lot.claims = t.c;
    lot.blocker = t.b;
    lot.next = t.n;
    lot.title = t.t;
    const d = state.model.districts[lot.district];
    lot.aging = agingLevel(t, state.basis === 'project' ? d.latestEvent || Date.now() : Date.now());
    buildLot(li);
    if (prevStage !== lot.stage) {
      startGrow(li);
      spawnBurst(li, lot.stage === 'built' ? 0x10b981 : lot.stage === 'halted' ? 0xef4444 : 0x0ea5e9);
      pushFeed(`${d.name} · ${lot.key}：${STAGE_LABEL[prevStage]} → ${STAGE_LABEL[lot.stage]}`, lot.stage === 'built' ? 'completed' : lot.stage === 'halted' ? 'blocked' : 'info');
    }
  }
  blockedImpact = null;
  applyOverlays();
  renderRegionPanel();
  renderer.shadowMap.needsUpdate = true;
}

function connect() {
  const es = new EventSource('/api/region/stream');
  es.addEventListener('region', (ev) => {
    state.region = JSON.parse(ev.data);
    if (state.demo) toggleDemo();
    rebuildEverything();
    dom.livePill.classList.remove('sim');
    dom.livePillText.textContent = 'LIVE';
    const ok = state.region.projects.filter((p) => p.ok).length;
    pushFeed(`区域已同步：${ok} 个项目在线，${state.region.projects.length - ok} 个失联`, 'completed');
  });
  es.addEventListener('project', (ev) => {
    const { project } = JSON.parse(ev.data);
    if (!state.region) return;
    const i = state.region.projects.findIndex((p) => p.id === project.id);
    if (i >= 0) state.region.projects[i] = project;
    else state.region.projects.push(project);
    if (state.hiddenProjects.has(project.id)) return;
    pushFeed(`${project.name} 结构变化，城区重建`, 'info');
    rebuildEverything();
  });
  es.addEventListener('tasks', (ev) => {
    const { id, tasks } = JSON.parse(ev.data);
    if (!tasks.length) return;
    applyTaskChanges(id, tasks);
  });
  es.addEventListener('links', (ev) => {
    if (!state.region || !state.model) return;
    state.region.links = JSON.parse(ev.data).links;
    rebuildEverything();
  });
  es.onerror = () => {
    dom.livePillText.textContent = '重连中';
  };
  es.onopen = () => {
    dom.streamMeta.textContent = 'SSE';
  };
}

// Build demo: pick a site near the view centre, raise the frame, then deliver the building.
function toggleDemo() {
  if (state.demo) {
    state.demo = null;
    dom.btnDemo.classList.remove('active');
    dom.btnDemo.textContent = '建造演示';
    dom.spotlight.hidden = true;
    dom.livePill.classList.remove('sim');
    dom.livePillText.textContent = 'LIVE';
    rebuildEverything();
    pushFeed('已退出建造演示，恢复真实数据', 'info');
    return;
  }
  state.demo = { li: -1, phase: 0, t: 0 };
  dom.btnDemo.classList.add('active');
  dom.btnDemo.textContent = '退出演示';
  dom.livePill.classList.add('sim');
  dom.livePillText.textContent = 'DEMO';
  dom.spotlight.hidden = false;
  pushFeed('建造演示：附近工地依次施工并竣工（仅本地演示，不写入 AWR）', 'ready');
}

function stepDemo(dt) {
  const demo = state.demo;
  if (!demo) return;
  if (demo.li < 0) {
    const c = controls.target;
    let best = -1;
    let bestD = Infinity;
    state.model.lots.forEach((l, i) => {
      if (!['prepared', 'zoned', 'construction'].includes(l.stage)) return;
      const d = (l.wx - c.x) ** 2 + (l.wz - c.z) ** 2;
      if (d < bestD) {
        bestD = d;
        best = i;
      }
    });
    if (best < 0) return;
    demo.li = best;
    demo.phase = 0;
    demo.t = 0;
    const lot = state.model.lots[best];
    lot.status = 'in_progress';
    lot.stage = 'construction';
    lot.aging = 0;
    lot.lastEventAt = Date.now();
    buildLot(best);
    startGrow(best, 2.6);
    dom.spotlightTag.textContent = state.model.districts[lot.district].name.slice(0, 10);
    dom.spotlightText.textContent = `施工中 ${lot.key} · ${lot.title}`;
    flyTo(V(lot.wx + lot.w / 2, 10, lot.wz + lot.d / 2), 120);
  }
  demo.t += dt;
  const lot = state.model.lots[demo.li];
  const total = 3.4;
  dom.buildProgress.style.width = `${Math.min(100, (demo.t / total) * 100).toFixed(0)}%`;
  if (demo.t >= total) {
    lot.status = 'completed';
    lot.stage = 'built';
    lot.aging = null;
    buildLot(demo.li);
    startGrow(demo.li, 1.2);
    spawnBurst(demo.li);
    pushFeed(`[演示竣工] ${lot.key}`, 'completed');
    renderRegionPanel();
    applyOverlays();
    renderer.shadowMap.needsUpdate = true;
    demo.li = -1;
  }
}

// ============================================================================
// Frame loop
// ============================================================================
const clock = new THREE.Clock();
let frames = 0;
let fpsAcc = 0;
let lowWin = 0;
let highWin = 0;
let upgrades = 2;
let warmup = 10;
let frameNo = 0;

function monitor(dt, t) {
  frames++;
  fpsAcc += dt;
  if (fpsAcc < 1) return;
  const fps = Math.round(frames / fpsAcc);
  frames = 0;
  fpsAcc = 0;
  if (t > warmup && !document.hidden) {
    lowWin = fps < 38 ? lowWin + 1 : 0;
    highWin = fps >= 57 ? highWin + 1 : 0;
    if (lowWin >= 4) {
      lowWin = 0;
      highWin = 0;
      if (pipeline.qualityKey === 'high') pipeline.applyQuality('medium');
      else if (pipeline.qualityKey === 'medium') pipeline.applyQuality('low');
      warmup = t + 3;
    } else if (highWin >= 10 && upgrades > 0 && pipeline.qualityKey !== 'high') {
      highWin = 0;
      upgrades--;
      pipeline.applyQuality(pipeline.qualityKey === 'low' ? 'medium' : 'high');
      warmup = t + 3;
    }
  }
  dom.fps.textContent = `${fps} · 画质${QUALITY_LEVELS[pipeline.qualityKey].label}`;
}

function animate() {
  requestAnimationFrame(animate);
  const dt = Math.min(0.05, clock.getDelta());
  const t = clock.getElapsedTime();
  monitor(dt, t);
  // Update shadow map smoothly when camera moves (in updateShadowFollow) or at 4Hz for slow cranes (eliminates alternating 16ms/33ms VSync judder!)
  if (++frameNo % 15 === 0) renderer.shadowMap.needsUpdate = true;

  if (fly.active) {
    camera.position.lerp(fly.cam, 0.07);
    controls.target.lerp(fly.look, 0.07);
    if (camera.position.distanceTo(fly.cam) < 1) fly.active = false;
  }

  if (state.model) {
    if (!state.motionPaused) {
      cityUniforms.uTime.value = t;
      const tgtX = controls.target.x;
      const tgtZ = controls.target.z;
      const animDistSq = 1150 * 1150;
      for (const c of cranes) {
        if (!c.speed || c.ref.idx < 0) continue;
        c.angle += c.speed * dt;
        const js = c.jibScale || 1;
        c.ref.pool.setMatrix(c.ref.idx, trsRef(c.ref.pos.x, c.ref.pos.y, c.ref.pos.z, c.angle, js, 1, js));
      }
      for (const w of workers) {
        if (w.ref.idx < 0) continue;
        // Skip distant off-screen crews (> 1150m from focus) to maintain locked 60 FPS!
        const dx = w.ref.pos.x - tgtX;
        const dz = w.ref.pos.z - tgtZ;
        if (dx * dx + dz * dz > animDistSq) continue;
        const sc = w.baseScale || 2.3;
        if (w.role === 'boss') {
          // Human Boss: silky continuous scanning turn + calm breathing nod
          const look = Math.sin(t * 0.72 + w.phase) * 0.46 + Math.sin(t * 0.31 + w.phase * 1.7) * 0.16;
          const nod = Math.sin(t * 1.55 + w.phase) * 0.045;
          w.ref.pool.setMatrix(w.ref.idx, trsRef(w.ref.pos.x, w.ref.pos.y, w.ref.pos.z, w.ref.ry + look, sc, sc, sc, nod));
        } else {
          // Articulated AI Agent worker: feet planted firmly on deck, continuous C-infinity smooth hammer swing!
          const rate = w.rate || 1.25;
          const cyc = t * rate + w.phase / (Math.PI * 2);
          const phi = cyc * Math.PI * 2;
          // Grounded torso: subtle natural follow-through twist & slight ergonomic lean (ZERO rigid tipping!)
          const bodyYaw = w.ref.ry + Math.sin(phi - 0.4) * 0.12;
          const bodyPitch = 0.04 + Math.sin(phi - 0.5) * 0.06;
          w.ref.pool.setMatrix(w.ref.idx, trsRef(w.ref.pos.x, w.ref.pos.y, w.ref.pos.z, bodyYaw, sc, sc, sc, bodyPitch));

          // Articulated right hammer arm: slow smooth wind-up high (-55°), fluid accelerated strike down (+34°), cushioned rebound!
          if (w.armRef && w.armRef.idx >= 0) {
            const cosY = Math.cos(bodyYaw);
            const sinY = Math.sin(bodyYaw);
            const shX = w.ref.pos.x + 0.28 * cosY * sc;
            const shY = w.ref.pos.y + 1.32 * sc;
            const shZ = w.ref.pos.z - 0.28 * sinY * sc;
            // Smooth Fourier swing curve (100% continuous motion, zero dead freeze!)
            const armPitch = -0.14 - 0.66 * Math.sin(phi) + 0.22 * Math.sin(2 * phi);
            w.armRef.pool.setMatrix(w.armRef.idx, trsRef(shX, shY, shZ, bodyYaw, sc, sc, sc, armPitch));
          }

          // Smooth parabolic dual-spark shower arcing smoothly from hammer impact!
          if (w.sparks) {
            const u = ((cyc - 0.72) % 1 + 1) % 1; // impact occurs right as sin(phi) hits bottom peak!
            const cosY = Math.cos(bodyYaw);
            const sinY = Math.sin(bodyYaw);
            const hitX = w.ref.pos.x + sinY * 0.56 * sc + 0.28 * cosY * sc;
            const hitY = w.ref.pos.y + 1.18 * sc;
            const hitZ = w.ref.pos.z + cosY * 0.56 * sc - 0.28 * sinY * sc;
            for (let si = 0; si < w.sparks.length; si++) {
              const sp = w.sparks[si];
              if (!sp || sp.idx < 0) continue;
              const p = (u - si * 0.04) / 0.48; // smooth 0.38s flight duration
              if (p > 0 && p < 1) {
                const spread = si === 0 ? 1 : -1;
                const vx = cosY * spread * 1.15 + sinY * 0.45;
                const vz = -sinY * spread * 1.15 + cosY * 0.45;
                const vy = 2.4 + si * 0.5;
                const px = hitX + vx * p;
                const py = hitY + vy * p - 2.6 * p * p; // real smooth gravity parabola!
                const pz = hitZ + vz * p;
                const sz = Math.sin(p * Math.PI) * (0.55 - si * 0.1);
                sp.pool.setMatrix(sp.idx, trsRef(px, py, pz, phi * 2 + si, sz, sz, sz, phi));
              } else {
                sp.pool.setMatrix(sp.idx, trsRef(hitX, -50, hitZ, 0, 0.001, 0.001, 0.001));
              }
            }
          }
        }
      }
      updateVehicles(dt);
      updateStreetTraffic(dt);
      stepDemo(dt);
    }
    updateGrowth(dt);
    for (let i = bursts.length - 1; i >= 0; i--) {
      const b = bursts[i];
      b.age += dt;
      const p = b.age / 1.4;
      if (p >= 1) {
        scene.remove(b.mesh);
        b.mesh.geometry.dispose();
        b.mesh.material.dispose();
        bursts.splice(i, 1);
      } else {
        b.mesh.scale.setScalar(1 + p * 1.8);
        b.mesh.material.opacity = 0.9 * (1 - p);
      }
    }
    if (Date.now() - state.lastAgingRefresh > 60000) {
      state.lastAgingRefresh = Date.now();
      refreshAging(false);
    }
    for (const p of pools.values()) p.commit();
    applyLod();
    projectPins();
  }
  updateShadowFollow();
  controls.update();
  skySystem.mesh.position.copy(camera.position);
  pipeline.render();
}

async function init() {
  buildTextures();
  buildBaseMaterials();
  applyTimeOfDay('day');
  animate();
  try {
    await loadKit();
    connect();
  } catch (err) {
    console.error(err);
    pushFeed(`初始化失败：${err.message}`, 'blocked');
  }
}

init();
