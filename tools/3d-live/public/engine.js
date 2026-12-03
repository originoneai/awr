import * as THREE from 'three';
import { EffectComposer } from 'three/addons/postprocessing/EffectComposer.js';
import { RenderPass } from 'three/addons/postprocessing/RenderPass.js';
import { GTAOPass } from 'three/addons/postprocessing/GTAOPass.js';
import { UnrealBloomPass } from 'three/addons/postprocessing/UnrealBloomPass.js';
import { ShaderPass } from 'three/addons/postprocessing/ShaderPass.js';
import { OutputPass } from 'three/addons/postprocessing/OutputPass.js';

// Shared uniforms (time drives water; night drives window lights).
export const cityUniforms = {
  uTime: { value: 0 },
  uNight: { value: 0 },
};

// Sky colours are linear-space radiance values; tone mapping happens once in OutputPass.
export const TIME_PRESETS = {
  day: {
    label: '晴朗白昼',
    sunElevation: 42,
    sunAzimuth: 145,
    sunColor: 0xfff4e4,
    sunIntensity: 4.4,
    hemiSky: 0xd8eaff,
    hemiGround: 0x8a8370,
    hemiIntensity: 0.12,
    envIntensity: 0.6,
    skyTop: [0.05, 0.18, 0.52],
    skyMid: [0.17, 0.38, 0.78],
    skyHorizon: [0.5, 0.68, 0.9],
    sunGlow: [1.0, 0.92, 0.78],
    cloud: 0.5,
    fog: 0xa6c6e6,
    fogDensity: 0.0011,
    exposure: 0.8,
    night: 0,
    bloom: { enabled: false, strength: 0, radius: 0.5, threshold: 4 },
  },
  golden: {
    label: '黄金黄昏',
    sunElevation: 14,
    sunAzimuth: 238,
    sunColor: 0xffb575,
    sunIntensity: 4.6,
    hemiSky: 0xa9bde0,
    hemiGround: 0x6d5546,
    hemiIntensity: 0.1,
    envIntensity: 0.55,
    skyTop: [0.10, 0.17, 0.40],
    skyMid: [0.45, 0.36, 0.45],
    skyHorizon: [1.05, 0.62, 0.36],
    sunGlow: [1.4, 0.8, 0.45],
    cloud: 0.45,
    fog: 0xd8b292,
    fogDensity: 0.0016,
    exposure: 0.82,
    night: 0.35,
    bloom: { enabled: true, strength: 0.22, radius: 0.5, threshold: 3.0 },
  },
  night: {
    label: '都市夜景',
    sunElevation: 42,
    sunAzimuth: 300,
    sunColor: 0x9db8ff,
    sunIntensity: 0.5,
    hemiSky: 0x2a3f6c,
    hemiGround: 0x10141e,
    hemiIntensity: 0.4,
    envIntensity: 0.6,
    skyTop: [0.004, 0.008, 0.024],
    skyMid: [0.012, 0.022, 0.05],
    skyHorizon: [0.06, 0.07, 0.11],
    sunGlow: [0.3, 0.35, 0.5],
    cloud: 0.15,
    stars: 1,
    fog: 0x0d1526,
    fogDensity: 0.003,
    exposure: 1.1,
    night: 1,
    bloom: { enabled: true, strength: 0.42, radius: 0.5, threshold: 1.0 },
  },
};

// ---------------------------------------------------------------------------
// Sky dome + PMREM environment
// ---------------------------------------------------------------------------
function createSkyMaterial() {
  return new THREE.ShaderMaterial({
    side: THREE.BackSide,
    depthWrite: false,
    fog: false,
    uniforms: {
      uTop: { value: new THREE.Vector3() },
      uMid: { value: new THREE.Vector3() },
      uHorizon: { value: new THREE.Vector3() },
      uSunDir: { value: new THREE.Vector3(0, 1, 0) },
      uSunGlow: { value: new THREE.Vector3(1, 1, 1) },
      uCloud: { value: 0.5 },
      uStars: { value: 0 },
    },
    vertexShader: /* glsl */ `
      varying vec3 vDir;
      void main() {
        vDir = normalize(position);
        vec4 p = projectionMatrix * modelViewMatrix * vec4(position, 1.0);
        gl_Position = p.xyww; // always on the far plane
      }
    `,
    fragmentShader: /* glsl */ `
      uniform vec3 uTop, uMid, uHorizon, uSunDir, uSunGlow;
      uniform float uCloud, uStars;
      varying vec3 vDir;
      float hash3(vec3 p) { return fract(sin(dot(p, vec3(12.9898, 78.233, 37.719))) * 43758.5453); }
      float hash2(vec2 p) { return fract(sin(dot(p, vec2(127.1, 311.7))) * 43758.5453); }
      float noise(vec2 p) {
        vec2 i = floor(p), f = fract(p);
        f = f * f * (3.0 - 2.0 * f);
        return mix(mix(hash2(i), hash2(i + vec2(1.0, 0.0)), f.x),
                   mix(hash2(i + vec2(0.0, 1.0)), hash2(i + vec2(1.0, 1.0)), f.x), f.y);
      }
      float fbm(vec2 p) {
        float v = 0.0, a = 0.5;
        for (int i = 0; i < 5; i++) { v += a * noise(p); p = p * 2.03 + 11.7; a *= 0.5; }
        return v;
      }
      void main() {
        vec3 d = normalize(vDir);
        float y = d.y;
        vec3 col = mix(uHorizon, uMid, smoothstep(0.0, 0.22, max(y, 0.0)));
        col = mix(col, uTop, smoothstep(0.18, 0.9, max(y, 0.0)));

        float sd = max(dot(d, normalize(uSunDir)), 0.0);
        col += uSunGlow * (pow(sd, 6.0) * 0.35 + pow(sd, 64.0) * 0.8);
        col += uSunGlow * smoothstep(0.9993, 0.9998, sd) * 6.0;

        if (y > 0.0) {
          vec2 cuv = d.xz / (y + 0.18) * 1.6;
          float c = fbm(cuv);
          float cloud = smoothstep(0.52, 0.78, c) * smoothstep(0.0, 0.12, y) * uCloud;
          vec3 cloudCol = mix(uHorizon * 1.05, vec3(1.0), 0.45) + uSunGlow * pow(sd, 4.0) * 0.3;
          col = mix(col, cloudCol, cloud * 0.75);

          vec3 sp = d * 420.0;
          vec3 cell = floor(sp);
          float star = step(0.9972, hash3(cell)) * smoothstep(0.2, 0.0, length(fract(sp) - 0.5));
          col += vec3(0.85, 0.9, 1.0) * star * uStars * smoothstep(0.05, 0.35, y) * 1.5;
        } else {
          col = mix(uHorizon * 0.7, uHorizon * 0.25, smoothstep(0.0, -0.4, y));
        }
        gl_FragColor = vec4(col, 1.0);
      }
    `,
  });
}

export class SkySystem {
  constructor(renderer, scene) {
    this.renderer = renderer;
    this.scene = scene;
    this.pmrem = new THREE.PMREMGenerator(renderer);
    this.material = createSkyMaterial();
    this.mesh = new THREE.Mesh(new THREE.SphereGeometry(1, 64, 32), this.material);
    this.mesh.scale.setScalar(26000);
    this.mesh.frustumCulled = false;
    this.mesh.renderOrder = -10;
    this.envRT = null;
    this.sunDir = new THREE.Vector3(0, 1, 0);
  }

  apply(preset) {
    const phi = THREE.MathUtils.degToRad(90 - preset.sunElevation);
    const theta = THREE.MathUtils.degToRad(preset.sunAzimuth);
    this.sunDir.setFromSphericalCoords(1, phi, theta);

    const u = this.material.uniforms;
    u.uTop.value.set(...preset.skyTop);
    u.uMid.value.set(...preset.skyMid);
    u.uHorizon.value.set(...preset.skyHorizon);
    u.uSunGlow.value.set(...preset.sunGlow);
    u.uSunDir.value.copy(this.sunDir);
    u.uCloud.value = preset.cloud;
    u.uStars.value = preset.stars || 0;

    // Render the sky alone into a PMREM so every PBR material gets matching reflections.
    this.scene.remove(this.mesh);
    const envScene = new THREE.Scene();
    envScene.add(this.mesh);
    if (this.envRT) this.envRT.dispose();
    this.envRT = this.pmrem.fromScene(envScene, 0.03);
    envScene.remove(this.mesh);
    this.scene.add(this.mesh);

    this.scene.environment = this.envRT.texture;
    this.scene.environmentIntensity = preset.envIntensity;
    return this.sunDir;
  }
}

// ---------------------------------------------------------------------------
// Lights
// ---------------------------------------------------------------------------
export function createLights(scene) {
  const hemi = new THREE.HemisphereLight(0xffffff, 0x777777, 0.3);
  scene.add(hemi);

  const sun = new THREE.DirectionalLight(0xffffff, 3);
  sun.castShadow = true;
  sun.shadow.mapSize.set(4096, 4096);
  const b = 84;
  Object.assign(sun.shadow.camera, { left: -b, right: b, top: b, bottom: -b, near: 1, far: 420 });
  sun.shadow.bias = -0.00015;
  sun.shadow.normalBias = 0.035;
  scene.add(sun);
  scene.add(sun.target);
  return { hemi, sun };
}

export function applyLights(lights, preset, sunDir) {
  lights.sun.position.copy(sunDir).multiplyScalar(170);
  lights.sun.target.position.set(0, 0, 0);
  lights.sun.color.setHex(preset.sunColor);
  lights.sun.intensity = preset.sunIntensity;
  lights.sun.shadow.camera.updateProjectionMatrix();
  lights.hemi.color.setHex(preset.hemiSky);
  lights.hemi.groundColor.setHex(preset.hemiGround);
  lights.hemi.intensity = preset.hemiIntensity;
}

// ---------------------------------------------------------------------------
// Post-processing: MSAA HDR -> GTAO -> Bloom -> Tilt-shift (H/V) -> Output (tone map + sRGB)
// ---------------------------------------------------------------------------
const TiltShiftShader = {
  uniforms: {
    tDiffuse: { value: null },
    uDir: { value: new THREE.Vector2(1, 0) },
    uResolution: { value: new THREE.Vector2(1, 1) },
    uFocus: { value: 0.5 },
    uRange: { value: 0.24 },
    uAmount: { value: 1.6 },
    uGrade: { value: 0 },
  },
  vertexShader: /* glsl */ `
    varying vec2 vUv;
    void main() { vUv = uv; gl_Position = projectionMatrix * modelViewMatrix * vec4(position, 1.0); }
  `,
  fragmentShader: /* glsl */ `
    uniform sampler2D tDiffuse;
    uniform vec2 uDir, uResolution;
    uniform float uFocus, uRange, uAmount, uGrade;
    varying vec2 vUv;
    void main() {
      float d = abs(vUv.y - uFocus);
      float blur = smoothstep(uRange, uRange + 0.34, d) * uAmount;
      vec2 st = uDir / uResolution * blur;
      vec3 col = texture2D(tDiffuse, vUv).rgb * 0.2270270270;
      col += texture2D(tDiffuse, vUv + st * 1.3846153846).rgb * 0.3162162162;
      col += texture2D(tDiffuse, vUv - st * 1.3846153846).rgb * 0.3162162162;
      col += texture2D(tDiffuse, vUv + st * 3.2307692308).rgb * 0.0702702703;
      col += texture2D(tDiffuse, vUv - st * 3.2307692308).rgb * 0.0702702703;
      if (uGrade > 0.5) {
        float l = dot(col, vec3(0.2126, 0.7152, 0.0722));
        col = max(mix(vec3(l), col, 1.06), 0.0);
        vec2 c = vUv - 0.5;
        col *= 1.0 - dot(c, c) * 0.38;
      }
      gl_FragColor = vec4(col, 1.0);
    }
  `,
};

// Final pass in display space: halo-limited unsharp mask + gentle contrast/saturation + vignette.
const FinalGradeShader = {
  uniforms: {
    tDiffuse: { value: null },
    uTexel: { value: new THREE.Vector2(1, 1) },
    uSharpen: { value: 0.6 },
    uContrast: { value: 1.07 },
    uSaturation: { value: 1.12 },
    uVignette: { value: 0.2 },
  },
  vertexShader: /* glsl */ `
    varying vec2 vUv;
    void main() { vUv = uv; gl_Position = projectionMatrix * modelViewMatrix * vec4(position, 1.0); }
  `,
  fragmentShader: /* glsl */ `
    uniform sampler2D tDiffuse;
    uniform vec2 uTexel;
    uniform float uSharpen, uContrast, uSaturation, uVignette;
    varying vec2 vUv;
    void main() {
      vec3 c = texture2D(tDiffuse, vUv).rgb;
      vec3 blur = (texture2D(tDiffuse, vUv + vec2(uTexel.x, 0.0)).rgb +
                   texture2D(tDiffuse, vUv - vec2(uTexel.x, 0.0)).rgb +
                   texture2D(tDiffuse, vUv + vec2(0.0, uTexel.y)).rgb +
                   texture2D(tDiffuse, vUv - vec2(0.0, uTexel.y)).rgb) * 0.25;
      vec3 detail = c - blur;
      float edge = max(max(abs(detail.r), abs(detail.g)), abs(detail.b));
      c += detail * uSharpen * (1.0 - smoothstep(0.06, 0.25, edge));
      c = (c - 0.5) * uContrast + 0.5;
      float l = dot(c, vec3(0.2126, 0.7152, 0.0722));
      c = mix(vec3(l), c, uSaturation);
      vec2 d = vUv - 0.5;
      c *= 1.0 - dot(d, d) * uVignette;
      gl_FragColor = vec4(clamp(c, 0.0, 1.0), 1.0);
    }
  `,
};

export const QUALITY_LEVELS = {
  high: { label: '高', pixelRatio: 2.0, gtao: true, gtaoSamples: 12 },
  medium: { label: '中', pixelRatio: 1.5, gtao: true, gtaoSamples: 8 },
  low: { label: '低', pixelRatio: 1.0, gtao: false, gtaoSamples: 8 },
};

export class RenderPipeline {
  constructor(renderer, scene, camera) {
    this.renderer = renderer;
    this.scene = scene;
    this.camera = camera;

    const rt = new THREE.WebGLRenderTarget(1, 1, { type: THREE.HalfFloatType, samples: 4 });
    this.composer = new EffectComposer(renderer, rt);

    this.renderPass = new RenderPass(scene, camera);
    this.gtao = new GTAOPass(scene, camera, 1, 1);
    this.gtao.output = GTAOPass.OUTPUT.Default;
    this.gtao.blendIntensity = 0.9;
    this.gtao.updateGtaoMaterial({
      radius: 1.8,
      distanceExponent: 1.6,
      thickness: 1.4,
      scale: 1.15,
      samples: 16,
      distanceFallOff: 1.0,
      screenSpaceRadius: false,
    });
    this.gtao.updatePdMaterial({ lumaPhi: 10, depthPhi: 2, normalPhi: 3, radius: 5, radiusExponent: 1, rings: 2, samples: 16 });

    this.bloom = new UnrealBloomPass(new THREE.Vector2(256, 256), 0.3, 0.5, 2.0);
    this.bloom.enabled = false;

    this.tiltH = new ShaderPass(TiltShiftShader);
    this.tiltV = new ShaderPass(TiltShiftShader);
    this.tiltV.uniforms.uDir.value.set(0, 1);
    // Tilt-shift softens the top/bottom of the frame; off by default for a crisp image.
    this.tiltH.enabled = false;
    this.tiltV.enabled = false;

    this.output = new OutputPass();
    this.grade = new ShaderPass(FinalGradeShader);

    for (const p of [this.renderPass, this.gtao, this.bloom, this.tiltH, this.tiltV, this.output, this.grade]) {
      this.composer.addPass(p);
    }

    this.qualityKey = 'high';
    this.applyQuality('high');
  }

  applyQuality(key) {
    const q = QUALITY_LEVELS[key] || QUALITY_LEVELS.high;
    this.qualityKey = key;
    this.renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, q.pixelRatio));
    this.gtao.enabled = q.gtao;
    this.gtao.updateGtaoMaterial({ samples: q.gtaoSamples });
    this.resize();
  }

  setBloom(cfg) {
    this.bloom.enabled = !!cfg.enabled;
    this.bloom.strength = cfg.strength;
    this.bloom.radius = cfg.radius;
    this.bloom.threshold = cfg.threshold;
  }

  resize() {
    const w = window.innerWidth;
    const h = window.innerHeight;
    const pr = this.renderer.getPixelRatio();
    this.renderer.setSize(w, h);
    this.composer.setPixelRatio(pr);
    this.composer.setSize(w, h);
    for (const p of [this.tiltH, this.tiltV]) p.uniforms.uResolution.value.set(w * pr, h * pr);
    this.grade.uniforms.uTexel.value.set(1 / (w * pr), 1 / (h * pr));
  }

  render() {
    this.composer.render();
  }
}

// ---------------------------------------------------------------------------
// Materials: de-duplicate across GLBs, procedural facade windows, night emissives
// ---------------------------------------------------------------------------
const nightEmissives = [];
const NIGHT_EMISSIVE_RE = /warm|glow|interior|lamp|lantern|lobby|office|room|headlight|taillight/i;

function applyFacadeShader(mat) {
  mat.onBeforeCompile = (shader) => {
    shader.uniforms.uNight = cityUniforms.uNight;
    shader.vertexShader = shader.vertexShader
      .replace('#include <common>', '#include <common>\nvarying vec3 vFacadeW;\nvarying vec3 vFacadeN;')
      .replace(
        '#include <project_vertex>',
        `#include <project_vertex>
        vec4 fcPos = vec4(transformed, 1.0);
        #ifdef USE_INSTANCING
          fcPos = instanceMatrix * fcPos;
        #endif
        vFacadeW = (modelMatrix * fcPos).xyz;
        vFacadeN = normalize(mat3(modelMatrix) * objectNormal);`
      );
    shader.fragmentShader = shader.fragmentShader
      .replace(
        '#include <common>',
        `#include <common>
        uniform float uNight;
        varying vec3 vFacadeW;
        varying vec3 vFacadeN;
        float fcHash(vec2 p) { return fract(sin(dot(p, vec2(127.1, 311.7))) * 43758.5453); }`
      )
      .replace(
        '#include <color_fragment>',
        `#include <color_fragment>
        vec3 fcNrm = normalize(vFacadeN);
        float fcWall = smoothstep(0.55, 0.85, 1.0 - abs(fcNrm.y));
        float fcU = abs(fcNrm.x) > abs(fcNrm.z) ? vFacadeW.z : vFacadeW.x;
        vec2 fcCell = vec2(fcU / 0.6, (vFacadeW.y - 0.3) / 0.45);
        vec2 fcF = fract(fcCell);
        vec2 fcW = fwidth(fcCell);
        float fcDetail = 1.0 - smoothstep(0.22, 0.55, max(fcW.x, fcW.y));
        vec2 fcE = vec2(0.09, 0.15);
        float fcGx = smoothstep(fcE.x - fcW.x, fcE.x + fcW.x, fcF.x) * (1.0 - smoothstep(1.0 - fcE.x - fcW.x, 1.0 - fcE.x + fcW.x, fcF.x));
        float fcGy = smoothstep(fcE.y - fcW.y, fcE.y + fcW.y, fcF.y) * (1.0 - smoothstep(1.0 - fcE.y - fcW.y, 1.0 - fcE.y + fcW.y, fcF.y));
        float fcPane = fcGx * fcGy;
        float fcGlass = mix(1.0, mix(0.6, fcPane, fcDetail), fcWall);
        vec2 fcSeed = floor(vFacadeW.xz * 0.05) * 17.0;
        float fcRnd = fcHash(floor(fcCell) + fcSeed);
        diffuseColor.rgb *= mix(1.0, mix(0.84, 1.14, fcRnd), fcWall * fcDetail);
        diffuseColor.rgb = mix(vec3(0.15, 0.17, 0.2), diffuseColor.rgb, fcGlass);`
      )
      .replace(
        '#include <roughnessmap_fragment>',
        `#include <roughnessmap_fragment>
        roughnessFactor = mix(0.55, roughnessFactor, fcGlass);`
      )
      .replace(
        '#include <metalnessmap_fragment>',
        `#include <metalnessmap_fragment>
        metalnessFactor = mix(0.2, metalnessFactor, fcGlass);`
      )
      .replace(
        '#include <emissivemap_fragment>',
        `#include <emissivemap_fragment>
        float fcLit = step(0.5, fcHash(floor(fcCell) * 1.37 + 3.1 + fcSeed * 0.41));
        float fcLitMask = mix(0.3, fcLit * fcPane, fcDetail) * fcWall;
        vec3 fcWarm = mix(vec3(1.0, 0.76, 0.46), vec3(0.72, 0.86, 1.0), step(0.82, fcRnd));
        totalEmissiveRadiance += fcWarm * fcLitMask * uNight * 2.4;`
      );
  };
  mat.customProgramCacheKey = () => 'awr-facade-v1';
}

function upgradeMaterial(mat) {
  const name = mat.name || '';
  if (/glass/i.test(name) && !/cab|wind|cockpit/i.test(name)) applyFacadeShader(mat);
  if (mat.emissive && mat.emissive.getHex() !== 0 && mat.emissiveIntensity > 0 && NIGHT_EMISSIVE_RE.test(name)) {
    nightEmissives.push({ mat, base: mat.emissiveIntensity });
  }
  return mat;
}

export function finalizeAssetMaterials(roots) {
  const byName = new Map();
  for (const root of roots) {
    root.traverse((obj) => {
      if (!obj.isMesh) return;
      obj.castShadow = true;
      obj.receiveShadow = true;
      const key = obj.material.name || obj.material.uuid;
      let mat = byName.get(key);
      if (!mat) {
        mat = upgradeMaterial(obj.material);
        byName.set(key, mat);
      }
      obj.material = mat;
    });
  }
  return byName;
}

export function setNightFactor(n) {
  cityUniforms.uNight.value = n;
  for (const e of nightEmissives) e.mat.emissiveIntensity = e.base * (0.05 + 1.35 * n);
}

// ---------------------------------------------------------------------------
// Procedural textures — smooth periodic noise (no pixel speckle), mipmapped + anisotropic
// ---------------------------------------------------------------------------
function periodicNoise(period, seed) {
  const grid = new Float32Array(period * period);
  let s = (seed * 9973 + 7) % 2147483647;
  for (let i = 0; i < grid.length; i++) {
    s = (s * 16807) % 2147483647;
    grid[i] = s / 2147483647;
  }
  return (u, v) => {
    const fx = u * period;
    const fy = v * period;
    const ix = Math.floor(fx);
    const iy = Math.floor(fy);
    const tx = fx - ix;
    const ty = fy - iy;
    const sx = tx * tx * (3 - 2 * tx);
    const sy = ty * ty * (3 - 2 * ty);
    const x0 = ((ix % period) + period) % period;
    const y0 = ((iy % period) + period) % period;
    const x1 = (x0 + 1) % period;
    const y1 = (y0 + 1) % period;
    const a = grid[y0 * period + x0];
    const b = grid[y0 * period + x1];
    const c = grid[y1 * period + x0];
    const d = grid[y1 * period + x1];
    return a + (b - a) * sx + (c - a) * sy + (a - b - c + d) * sx * sy;
  };
}

function paintCanvas(size, fn) {
  const c = document.createElement('canvas');
  c.width = c.height = size;
  const ctx = c.getContext('2d');
  const img = ctx.createImageData(size, size);
  for (let y = 0; y < size; y++) {
    for (let x = 0; x < size; x++) {
      const [r, g, b] = fn(x / size, y / size);
      const i = (y * size + x) * 4;
      img.data[i] = r;
      img.data[i + 1] = g;
      img.data[i + 2] = b;
      img.data[i + 3] = 255;
    }
  }
  ctx.putImageData(img, 0, 0);
  return { canvas: c, ctx };
}

function finishTexture(canvas, aniso) {
  const tex = new THREE.CanvasTexture(canvas);
  tex.colorSpace = THREE.SRGBColorSpace;
  tex.wrapS = THREE.RepeatWrapping;
  tex.wrapT = THREE.RepeatWrapping;
  tex.anisotropy = aniso;
  tex.generateMipmaps = true;
  tex.minFilter = THREE.LinearMipmapLinearFilter;
  return tex;
}

const lerp = (a, b, t) => a + (b - a) * t;

export function createGrassTexture(aniso) {
  const n1 = periodicNoise(6, 3);
  const n2 = periodicNoise(16, 11);
  const n3 = periodicNoise(48, 23);
  const { canvas } = paintCanvas(512, (u, v) => {
    const n = n1(u, v) * 0.5 + n2(u, v) * 0.32 + n3(u, v) * 0.18;
    const dry = Math.max(0, n1(u + 0.37, v + 0.21) - 0.62) * 2.2;
    const r = lerp(56, 92, n) + dry * 36;
    const g = lerp(112, 160, n) + dry * 16;
    const b = lerp(44, 64, n);
    return [r, g, b];
  });
  return finishTexture(canvas, aniso);
}

// 1024² maps a 5.6 m wide x 7 m long road segment (UV v is pre-scaled by length / 7).
export function createRoadTexture(aniso) {
  const n1 = periodicNoise(8, 5);
  const n2 = periodicNoise(40, 17);
  const size = 1024;
  const { canvas, ctx } = paintCanvas(size, (u, v) => {
    const n = n1(u, v) * 0.6 + n2(u, v) * 0.4;
    const base = lerp(52, 66, n);
    return [base, base + 2, base + 6];
  });
  const px = size / 5.6;
  // tyre-wear bands
  for (const lane of [-1.25, 1.25]) {
    const cx = size / 2 + lane * px;
    const grad = ctx.createLinearGradient(cx - 0.5 * px, 0, cx + 0.5 * px, 0);
    grad.addColorStop(0, 'rgba(20,22,26,0)');
    grad.addColorStop(0.5, 'rgba(20,22,26,0.16)');
    grad.addColorStop(1, 'rgba(20,22,26,0)');
    ctx.fillStyle = grad;
    ctx.fillRect(cx - 0.5 * px, 0, px, size);
  }
  // gutters
  ctx.fillStyle = 'rgba(18,20,24,0.35)';
  ctx.fillRect(0, 0, 0.14 * px, size);
  ctx.fillRect(size - 0.14 * px, 0, 0.14 * px, size);
  // edge lines + double yellow centre line
  ctx.fillStyle = 'rgba(232,236,240,0.9)';
  ctx.fillRect(0.28 * px, 0, 0.12 * px, size);
  ctx.fillRect(size - 0.4 * px, 0, 0.12 * px, size);
  ctx.fillStyle = 'rgba(232,178,52,0.92)';
  ctx.fillRect(size / 2 - 0.16 * px, 0, 0.1 * px, size);
  ctx.fillRect(size / 2 + 0.06 * px, 0, 0.1 * px, size);
  return finishTexture(canvas, aniso);
}

// 512² maps a 6.4 m intersection with zebra crossings on all four edges.
export function createCrosswalkTexture(aniso) {
  const n1 = periodicNoise(8, 41);
  const size = 512;
  const { canvas, ctx } = paintCanvas(size, (u, v) => {
    const base = lerp(54, 64, n1(u, v));
    return [base, base + 2, base + 6];
  });
  const px = size / 6.4;
  ctx.fillStyle = 'rgba(236,239,242,0.88)';
  for (let x = 0.7; x < 5.8; x += 0.75) {
    ctx.fillRect(x * px, 0.25 * px, 0.4 * px, 1.25 * px);
    ctx.fillRect(x * px, size - 1.5 * px, 0.4 * px, 1.25 * px);
    ctx.fillRect(0.25 * px, x * px, 1.25 * px, 0.4 * px);
    ctx.fillRect(size - 1.5 * px, x * px, 1.25 * px, 0.4 * px);
  }
  return finishTexture(canvas, aniso);
}

// 512² maps 4 m x 4 m of 2 m paving slabs.
export function createPavingTexture(aniso) {
  const n1 = periodicNoise(12, 7);
  const n2 = periodicNoise(4, 9);
  const size = 512;
  const { canvas, ctx } = paintCanvas(size, (u, v) => {
    const tile = Math.floor(u * 2) + Math.floor(v * 2) * 2;
    const tint = (n2((tile % 2) * 0.5 + 0.1, Math.floor(tile / 2) * 0.5 + 0.1) - 0.5) * 10;
    const base = lerp(196, 212, n1(u, v)) + tint;
    return [base, base - 3, base - 9];
  });
  ctx.fillStyle = 'rgba(120,116,108,0.55)';
  for (const p of [0, size / 2]) {
    ctx.fillRect(p, 0, 3, size);
    ctx.fillRect(0, p, size, 3);
  }
  return finishTexture(canvas, aniso);
}

// ---------------------------------------------------------------------------
// Water with world-space waves converted to view space (the old version mixed spaces)
// ---------------------------------------------------------------------------
export function createWaterMaterial() {
  const mat = new THREE.MeshPhysicalMaterial({
    color: 0x1b6f9c,
    roughness: 0.18,
    metalness: 0.0,
    ior: 1.33,
    envMapIntensity: 0.9,
    polygonOffset: true,
    polygonOffsetFactor: -1,
    polygonOffsetUnits: -1,
  });
  mat.onBeforeCompile = (shader) => {
    shader.uniforms.uTime = cityUniforms.uTime;
    shader.vertexShader = shader.vertexShader
      .replace('#include <common>', '#include <common>\nvarying vec3 vWaterW;')
      .replace('#include <project_vertex>', '#include <project_vertex>\nvWaterW = (modelMatrix * vec4(transformed, 1.0)).xyz;');
    shader.fragmentShader = shader.fragmentShader
      .replace('#include <common>', '#include <common>\nuniform float uTime;\nvarying vec3 vWaterW;')
      .replace(
        '#include <normal_fragment_maps>',
        `#include <normal_fragment_maps>
        vec2 wp = vWaterW.xz;
        float wt = uTime;
        // Smooth, anti-aliased multi-scale waves (avoids 1px specular shimmer while panning)
        vec2 wg = vec2(
          cos(wp.x * 0.11 + wt * 0.75) * 0.55 + cos((wp.x + wp.y) * 0.24 - wt * 1.1) * 0.35 + cos(wp.x * 0.48 - wp.y * 0.36 + wt * 1.5) * 0.10,
          cos(wp.y * 0.10 - wt * 0.65) * 0.55 + cos((wp.x - wp.y) * 0.21 + wt * 0.95) * 0.35 + cos(wp.y * 0.44 + wp.x * 0.39 - wt * 1.4) * 0.10);
        float wfade = 1.0 - smoothstep(50.0, 280.0, length(wp - cameraPosition.xz));
        vec3 wn = normalize(vec3(-wg.x * 0.032 * wfade, 1.0, -wg.y * 0.032 * wfade));
        normal = normalize((viewMatrix * vec4(wn, 0.0)).xyz);`
      );
  };
  mat.customProgramCacheKey = () => 'awr-water-v3';
  return mat;
}

// ---------------------------------------------------------------------------
// Region building material: one material for every kit archetype.
// Per-vertex: color (albedo), aRM (roughness, metalness), aMat (material class from name prefix).
// Per-instance: aAging (0..10), aTint (rgb), aOverlay (rgba data-layer colour).
// Classes: 1 residential 2 office 3 storefront 4 industrial 5 curtain glass 6 civic
//          7 roof 8 metal 9 light 10 vegetation 11 ground 0 plain
// ---------------------------------------------------------------------------
export function materialClassOf(name = '') {
  const w = /^W([1-6])/.exec(name);
  if (w) return Number(w[1]);
  if (name.startsWith('R_')) return 7;
  if (name.startsWith('X_')) return 8;
  if (name.startsWith('L_')) return 9;
  if (name.startsWith('V_')) return 10;
  if (name.startsWith('G_')) return 11;
  return 0;
}

export function createBuildingMaterial() {
  const mat = new THREE.MeshStandardMaterial({ vertexColors: true, roughness: 1, metalness: 0 });
  mat.onBeforeCompile = (shader) => {
    shader.uniforms.uNight = cityUniforms.uNight;
    shader.vertexShader = shader.vertexShader
      .replace(
        '#include <common>',
        `#include <common>
        attribute vec2 aRM;
        attribute float aMat;
        attribute float aAging;
        attribute vec3 aTint;
        attribute vec4 aOverlay;
        varying vec2 vRM;
        varying float vMat;
        varying float vAging;
        varying vec3 vTint;
        varying vec4 vOverlay;
        varying vec3 vRel;
        varying vec3 vBWN;
        varying float vSeed;`
      )
      .replace(
        '#include <project_vertex>',
        `#include <project_vertex>
        #ifdef USE_INSTANCING
          mat4 bInst = modelMatrix * instanceMatrix;
        #else
          mat4 bInst = modelMatrix;
        #endif
        vec3 bOrigin = (bInst * vec4(0.0, 0.0, 0.0, 1.0)).xyz;
        vRel = (bInst * vec4(transformed, 1.0)).xyz - bOrigin;
        vBWN = normalize(mat3(bInst) * objectNormal);
        vSeed = fract(sin(dot(bOrigin.xz, vec2(12.9898, 78.233))) * 43758.5453);
        vRM = aRM;
        vMat = aMat;
        vAging = aAging;
        vTint = aTint;
        vOverlay = aOverlay;`
      );
    shader.fragmentShader = shader.fragmentShader
      .replace(
        '#include <common>',
        `#include <common>
        uniform float uNight;
        varying vec2 vRM;
        varying float vMat;
        varying float vAging;
        varying vec3 vTint;
        varying vec4 vOverlay;
        varying vec3 vRel;
        varying vec3 vBWN;
        varying float vSeed;
        float bHash(vec2 p) { return fract(sin(dot(p, vec2(127.1, 311.7))) * 43758.5453); }
        float bWin(float u, float y, float mx, float fh, float ww, float wh, float sill, out vec2 cid) {
          vec2 c = vec2(u / mx, y / fh);
          cid = floor(c);
          vec2 f = fract(c);
          vec2 fw = max(fwidth(c), vec2(1e-4));
          float hx = ww * 0.5;
          float px = smoothstep(0.5 - hx - fw.x, 0.5 - hx + fw.x, f.x) - smoothstep(0.5 + hx - fw.x, 0.5 + hx + fw.x, f.x);
          float py = smoothstep(sill - fw.y, sill + fw.y, f.y) - smoothstep(sill + wh - fw.y, sill + wh + fw.y, f.y);
          float detail = 1.0 - smoothstep(0.35, 0.8, max(fw.x, fw.y));
          return mix(ww * wh * 0.9, clamp(px, 0.0, 1.0) * clamp(py, 0.0, 1.0), detail);
        }`
      )
      .replace(
        '#include <color_fragment>',
        `#include <color_fragment>
        float bCls = floor(vMat + 0.5);
        vec3 bN = normalize(vBWN);
        float bWall = smoothstep(0.55, 0.85, 1.0 - abs(bN.y));
        vec3 bT = normalize(cross(vec3(0.0, 1.0, 0.0), bN) + vec3(1e-5));
        float bU = dot(vRel, bT);
        float bY = vRel.y;
        diffuseColor.rgb *= vTint;
        float bPane = 0.0;
        vec2 bCid = vec2(0.0);
        float bLitP = 0.0;
        vec3 bLitC = vec3(1.0, 0.78, 0.5);
        if (bWall > 0.01 && bCls > 0.5 && bCls < 6.5) {
          if (bCls < 1.5) { bPane = bWin(bU, bY, 2.4, 3.0, 0.5, 0.48, 0.3, bCid); bLitP = 0.55; }
          else if (bCls < 2.5) { bPane = bWin(bU, bY, 1.5, 3.6, 0.86, 0.55, 0.3, bCid); bLitP = 0.4; bLitC = vec3(0.85, 0.92, 1.0); }
          else if (bCls < 3.5) {
            if (bY < 4.5) { bPane = bWin(bU, bY, 3.0, 4.5, 0.86, 0.72, 0.06, bCid); bLitP = 0.95; bLitC = vec3(1.0, 0.86, 0.62); }
            else { bPane = bWin(bU, bY - 4.5, 3.0, 3.4, 0.55, 0.5, 0.3, bCid); bLitP = 0.5; }
          }
          else if (bCls < 4.5) { bPane = bWin(bU, bY, 3.0, 6.0, 0.8, 0.16, 0.72, bCid); bLitP = 0.25; bLitC = vec3(0.9, 0.95, 1.0); }
          else if (bCls < 5.5) { bPane = bWin(bU, bY, 1.5, 3.6, 0.94, 0.9, 0.06, bCid); bLitP = 0.35; bLitC = vec3(0.85, 0.92, 1.0); }
          else { bPane = bWin(bU, bY, 2.0, 4.2, 0.45, 0.6, 0.22, bCid); bLitP = 0.4; }
          bPane *= bWall;
        }
        float bRnd = bHash(bCid + vSeed * 91.0);
        vec3 bGlass = vec3(0.07, 0.1, 0.13) * (0.75 + 0.5 * bRnd);
        if (bCls > 4.5 && bCls < 5.5) bGlass = diffuseColor.rgb * (0.85 + 0.3 * bRnd);
        float bAg = clamp(vAging / 10.0, 0.0, 1.0);
        float bBroken = step(1.0 - bAg * 0.45, bHash(bCid * 1.7 + vSeed * 13.0)) * step(0.55, bAg);
        diffuseColor.rgb = mix(diffuseColor.rgb, bGlass * (1.0 - 0.7 * bBroken), bPane);
        float bLum = dot(diffuseColor.rgb, vec3(0.299, 0.587, 0.114));
        diffuseColor.rgb = mix(diffuseColor.rgb, vec3(bLum) * vec3(1.05, 0.98, 0.88), bAg * 0.6);
        float bGrime = bAg * (1.0 - smoothstep(0.0, 9.0, bY)) * (0.6 + 0.4 * bHash(floor(vec2(bU * 0.7, bY * 0.3)) + vSeed));
        float bStreak = bAg * step(0.6, bHash(vec2(floor(bU * 1.3), vSeed))) * 0.35 * bWall;
        diffuseColor.rgb *= 1.0 - clamp(bGrime * 0.45 + bStreak, 0.0, 0.6);
        if (bCls > 7.5 && bCls < 8.5) diffuseColor.rgb = mix(diffuseColor.rgb, vec3(0.36, 0.18, 0.09), bAg * (0.45 + 0.4 * bHash(floor(vRel.xz * 2.0) + vSeed)));
        if (bCls > 9.5 && bCls < 10.5) diffuseColor.rgb = mix(diffuseColor.rgb, vec3(0.32, 0.28, 0.15), bAg * 0.7);
        diffuseColor.rgb = mix(diffuseColor.rgb, vOverlay.rgb, vOverlay.a);`
      )
      .replace(
        '#include <roughnessmap_fragment>',
        `#include <roughnessmap_fragment>
        roughnessFactor = mix(mix(vRM.x, 0.08, bPane), 1.0, bAg * 0.4);`
      )
      .replace(
        '#include <metalnessmap_fragment>',
        `#include <metalnessmap_fragment>
        metalnessFactor = mix(vRM.y, 0.1, bPane);`
      )
      .replace(
        '#include <emissivemap_fragment>',
        `#include <emissivemap_fragment>
        float bLit = step(1.0 - bLitP, bHash(bCid * 1.37 + vSeed * 7.3)) * (1.0 - bBroken) * (1.0 - smoothstep(0.3, 0.6, bAg));
        totalEmissiveRadiance += bLitC * bPane * bLit * uNight * 2.2;
        if (bCls > 8.5 && bCls < 9.5) totalEmissiveRadiance += vColor.rgb * (0.4 + 3.0 * uNight) * (1.0 - smoothstep(2.0, 4.0, vAging));
        totalEmissiveRadiance += vOverlay.rgb * vOverlay.a * 0.35;`
      );
  };
  mat.customProgramCacheKey = () => 'awr-building-v1';
  return mat;
}
