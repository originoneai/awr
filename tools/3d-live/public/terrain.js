// Cities: Skylines II inspired procedural terrain & horizon landscape.
// Continuous 18 km x 18 km sculpted heightfield: coastal bay, winding river valley,
// graded district plateaus with grassy embankments, rolling forested foothills,
// and encircling mountain ranges fading into atmospheric horizon haze.
import * as THREE from 'three';

const clamp = (v, a, b) => (v < a ? a : v > b ? b : v);
const smoothstep = (e0, e1, x) => {
  const t = clamp((x - e0) / (e1 - e0), 0, 1);
  return t * t * (3 - 2 * t);
};
const lerp = (a, b, t) => a + (b - a) * t;

// Fast deterministic 2D value noise + fBm for natural topography
function hash2(ix, iz) {
  let h = Math.imul(ix, 374761393) ^ Math.imul(iz, 668265263);
  h = Math.imul(h ^ (h >>> 13), 1274126177);
  return ((h ^ (h >>> 16)) >>> 0) / 4294967295;
}

function noise2(x, z) {
  const ix = Math.floor(x);
  const iz = Math.floor(z);
  const fx = x - ix;
  const fz = z - iz;
  const ux = fx * fx * (3 - 2 * fx);
  const uz = fz * fz * (3 - 2 * fz);
  const a = hash2(ix, iz);
  const b = hash2(ix + 1, iz);
  const c = hash2(ix, iz + 1);
  const d = hash2(ix + 1, iz + 1);
  return lerp(lerp(a, b, ux), lerp(c, d, ux), uz);
}

function fbm(x, z, octaves = 5) {
  let v = 0;
  let amp = 0.5;
  let freq = 1;
  for (let i = 0; i < octaves; i++) {
    v += amp * noise2(x * freq, z * freq);
    freq *= 2.04;
    amp *= 0.5;
  }
  return v;
}

function ridgedFbm(x, z, octaves = 4) {
  let v = 0;
  let amp = 0.5;
  let freq = 1;
  for (let i = 0; i < octaves; i++) {
    const n = 1 - Math.abs(noise2(x * freq, z * freq) * 2 - 1);
    v += amp * n * n;
    freq *= 2.1;
    amp *= 0.48;
  }
  return v;
}

// Signed distance to a rounded rectangle (negative inside)
function sdRoundedBox(px, pz, cx, cz, hx, hz, r) {
  const dx = Math.abs(px - cx) - (hx - r);
  const dz = Math.abs(pz - cz) - (hz - r);
  const ox = Math.max(dx, 0);
  const oz = Math.max(dz, 0);
  return Math.hypot(ox, oz) + Math.min(Math.max(dx, dz), 0) - r;
}

export function createTerrainField(districts, extent) {
  const cx = extent.cx;
  const cz = extent.cz;
  const cityR = Math.max(extent.w, extent.d) * 0.52;

  // Base natural macro-geography (before district plateau grading)
  function rawHeight(x, z) {
    const rx = x - cx;
    const rz = z - cz;
    const dist = Math.hypot(rx, rz);

    // Coastal bay on the South-East side (+Z, +X)
    const coastAxis = (rz * 0.78 + rx * 0.62) - (cityR * 0.88 + Math.sin(rx * 0.00075) * 280 + Math.cos(rz * 0.0006) * 220);
    const seaFactor = smoothstep(-260, 520, coastAxis);

    // Gentle valley rolling hills inside the region
    const roll = (fbm(x * 0.00065 + 4.1, z * 0.00065 + 7.3, 4) - 0.35) * 28;
    const micro = (fbm(x * 0.0024 + 1.7, z * 0.0024 + 9.2, 3) - 0.5) * 5.5;

    // Surrounding mountain ring (strongest to North & West, opening toward coastal bay in SE)
    const ang = Math.atan2(rz, rx);
    // Open bay around ang ~ +0.85 rad (SE)
    const bayOpen = smoothstep(0.35, 1.35, Math.abs(Math.atan2(Math.sin(ang - 0.85), Math.cos(ang - 0.85))));
    const foothill = smoothstep(cityR * 0.92, cityR * 1.95, dist) * bayOpen;
    const highRange = smoothstep(cityR * 1.45, cityR * 3.8, dist) * (0.35 + 0.65 * bayOpen);

    const ridge1 = ridgedFbm(x * 0.00038 + 11.2, z * 0.00038 + 3.7, 5);
    const ridge2 = ridgedFbm(x * 0.00085 + 2.3, z * 0.00085 + 15.8, 3);
    const mountains = foothill * (38 + ridge2 * 95) + highRange * (120 + ridge1 * 340);

    // Winding scenic river flowing from NW mountains through the valley into the SE bay
    const riverCenterX = cx + Math.sin((rz - cz * 0.0) * 0.00095 + 0.6) * 440 + rz * 0.32 - 180;
    const riverDist = Math.abs(x - riverCenterX);
    const riverWidth = 58 + smoothstep(-cityR, cityR, rz) * 75;
    const riverCut = (1 - smoothstep(riverWidth * 0.42, riverWidth * 1.35, riverDist)) * smoothstep(cityR * 2.3, cityR * 0.4, dist);

    // Combine land, river, and coastal bay
    let h = 4.5 + roll + micro + mountains;
    // Carve river channel deeply (-10m) with crisp banks so riverbed never Z-fights with water plane
    h = lerp(h, -10.5, riverCut * 0.96);
    // Descend gently into coastal bay seabed (-16m)
    const seabed = -14 - fbm(x * 0.001, z * 0.001, 3) * 8;
    h = lerp(h, seabed, seaFactor);
    return h;
  }

  // Assign each district a gentle, natural terrace elevation (2.5m .. 16m)
  const pads = [];
  for (const d of districts) {
    const dcx = d.x + d.size / 2;
    const dcz = d.z + d.size / 2;
    const sample = rawHeight(dcx, dcz);
    // Keep districts comfortably above water (min 2.8m) with realistic terraced variation
    d.elev = Math.round(clamp(sample * 0.45 + 4.5, 2.8, 16.5) * 2) / 2;
    pads.push({
      cx: dcx,
      cz: dcz,
      hx: d.size / 2 + 44,
      hz: d.size / 2 + 44,
      r: d.layoutType === 'radial' || d.layoutType === 'campus' ? d.size * 0.36 : 36,
      elev: d.elev,
      blend: 95,
    });
  }

  const extraPads = [];
  function addFlatPad(x, z, hx, hz, elev, blend = 55) {
    extraPads.push({ cx: x, cz: z, hx, hz, r: Math.min(hx, hz) * 0.3, elev, blend });
  }

  function heightAt(x, z) {
    let h = rawHeight(x, z);
    // Smoothly grade district plateaus & airport pads into the natural topography
    for (let i = 0; i < pads.length; i++) {
      const p = pads[i];
      const d = sdRoundedBox(x, z, p.cx, p.cz, p.hx, p.hz, p.r);
      if (d < p.blend) {
        const w = 1 - smoothstep(0, p.blend, d);
        h = lerp(h, p.elev, w);
      }
    }
    for (let i = 0; i < extraPads.length; i++) {
      const p = extraPads[i];
      const d = sdRoundedBox(x, z, p.cx, p.cz, p.hx, p.hz, p.r);
      if (d < p.blend) {
        const w = 1 - smoothstep(0, p.blend, d);
        h = lerp(h, p.elev, w);
      }
    }
    return h;
  }

  // Build continuous 18 km x 18 km non-uniform warped terrain mesh
  function buildTerrainMesh(grassTex) {
    const SEG = 220;
    const HALF = 9600; // 19.2 km across -> blends seamlessly into horizon fog!
    const geo = new THREE.BufferGeometry();
    const verts = (SEG + 1) * (SEG + 1);
    const pos = new Float32Array(verts * 3);
    const uv = new Float32Array(verts * 2);
    const col = new Float32Array(verts * 3);

    // Non-linear warp: dense (~18m) near the city, sweeping out smoothly to 9.6 km
    const warp = (u) => {
      const s = u < 0 ? -1 : 1;
      const a = Math.abs(u);
      return s * (a * 0.24 + Math.pow(a, 2.35) * 0.76) * HALF;
    };

    let p = 0;
    let uvi = 0;
    for (let iz = 0; iz <= SEG; iz++) {
      const vz = (iz / SEG) * 2 - 1;
      const wz = cz + warp(vz);
      for (let ix = 0; ix <= SEG; ix++) {
        const vx = (ix / SEG) * 2 - 1;
        const wx = cx + warp(vx);
        const wy = heightAt(wx, wz);
        pos[p++] = wx;
        pos[p++] = wy;
        pos[p++] = wz;
        uv[uvi++] = wx / 45;
        uv[uvi++] = wz / 45;
      }
    }

    const indices = new Uint32Array(SEG * SEG * 6);
    let idx = 0;
    const row = SEG + 1;
    for (let iz = 0; iz < SEG; iz++) {
      for (let ix = 0; ix < SEG; ix++) {
        const a = iz * row + ix;
        const b = a + 1;
        const c = a + row;
        const d = c + 1;
        indices[idx++] = a;
        indices[idx++] = c;
        indices[idx++] = b;
        indices[idx++] = b;
        indices[idx++] = c;
        indices[idx++] = d;
      }
    }

    geo.setAttribute('position', new THREE.BufferAttribute(pos, 3));
    geo.setAttribute('uv', new THREE.BufferAttribute(uv, 2));
    geo.setIndex(new THREE.BufferAttribute(indices, 1));
    geo.computeVertexNormals();

    // Biome vertex coloring (seabed -> sand -> lush lowland -> forest hills -> rock -> alpine snow)
    const norm = geo.attributes.normal;
    const cSand = new THREE.Color(0xcab992);
    const cSeabed = new THREE.Color(0x46585b);
    const cMeadow = new THREE.Color(0x6c8a50);
    const cLush = new THREE.Color(0x527340);
    const cForest = new THREE.Color(0x3b5933);
    const cRock = new THREE.Color(0x6d7074);
    const cAlpine = new THREE.Color(0x888d94);
    const cSnow = new THREE.Color(0xdce4ee);
    const tmp = new THREE.Color();

    for (let i = 0; i < verts; i++) {
      const wx = pos[i * 3];
      const wy = pos[i * 3 + 1];
      const wz = pos[i * 3 + 2];
      const ny = norm.getY(i);
      const slope = 1 - clamp(ny, 0, 1);
      const patch = fbm(wx * 0.0018 + 3.1, wz * 0.0018 + 5.7, 3);

      if (wy < -0.4) {
        tmp.copy(cSeabed).lerp(cSand, smoothstep(-7, -0.4, wy));
      } else if (wy < 2.1) {
        tmp.copy(cSand).lerp(cMeadow, smoothstep(0.2, 2.1, wy));
      } else {
        // Lowland meadow -> deeper forest foothills
        tmp.copy(cMeadow).lerp(cLush, clamp(patch * 1.1, 0, 1));
        tmp.lerp(cForest, smoothstep(22, 85, wy));
        // Exposed granite rock on steep slopes or high elevations
        const rockMix = clamp(smoothstep(0.14, 0.36, slope) + smoothstep(95, 195, wy) * 0.85, 0, 1);
        tmp.lerp(cRock, rockMix);
        // Alpine ridge & snow-dusted peaks
        const alpineMix = smoothstep(185, 290, wy);
        tmp.lerp(cAlpine, alpineMix * 0.6);
        const snowMix = smoothstep(245, 340, wy) * smoothstep(0.38, 0.12, slope);
        tmp.lerp(cSnow, clamp(snowMix, 0, 0.92));
      }
      // Slight brightness modulation so tiled detail texture blends naturally
      const m = 0.92 + patch * 0.16;
      col[i * 3] = tmp.r * m;
      col[i * 3 + 1] = tmp.g * m;
      col[i * 3 + 2] = tmp.b * m;
    }
    geo.setAttribute('color', new THREE.BufferAttribute(col, 3));

    const tex = grassTex.clone();
    tex.repeat.set(1, 1);
    tex.needsUpdate = true;
    const mat = new THREE.MeshStandardMaterial({
      map: tex,
      vertexColors: true,
      roughness: 0.94,
      metalness: 0.0,
      polygonOffset: true,
      polygonOffsetFactor: 1,
      polygonOffsetUnits: 1,
    });
    const mesh = new THREE.Mesh(geo, mat);
    mesh.receiveShadow = true;
    return mesh;
  }

  // Scatter natural forest clusters on hills, riverbanks, and green belts outside districts
  function scatterForest(kitPool, trsMatrix, hash, hashN) {
    const count = 1600;
    const spread = Math.max(extent.w, extent.d) * 1.45 + 1400;
    for (let i = 0; i < count; i++) {
      const h1 = hash(`forx#${i}`);
      const h2 = hash(`forz#${i}`);
      const h3 = hash(`fork#${i}`);
      const wx = cx + (h1 - 0.5) * spread * 2;
      const wz = cz + (h2 - 0.5) * spread * 2;

      // Skip inside any district or airport pad
      let inside = false;
      for (let p = 0; p < pads.length; p++) {
        const pad = pads[p];
        if (sdRoundedBox(wx, wz, pad.cx, pad.cz, pad.hx + 16, pad.hz + 16, pad.r) < 0) {
          inside = true;
          break;
        }
      }
      if (inside) continue;
      for (let p = 0; p < extraPads.length; p++) {
        const pad = extraPads[p];
        if (sdRoundedBox(wx, wz, pad.cx, pad.cz, pad.hx + 18, pad.hz + 18, pad.r) < 0) {
          inside = true;
          break;
        }
      }
      if (inside) continue;

      const wy = heightAt(wx, wz);
      if (wy < 2.2 || wy > 145) continue;

      // Check local slope so trees don't grow on vertical cliffs
      const hx = heightAt(wx + 8, wz);
      const hz = heightAt(wx, wz + 8);
      if (Math.abs(hx - wy) > 3.8 || Math.abs(hz - wy) > 3.8) continue;

      // Natural clumping via noise
      const clump = fbm(wx * 0.0028 + 12.4, wz * 0.0028 + 8.1, 3);
      if (clump < 0.42) continue;

      const species = wy > 35 ? (h3 < 0.72 ? 'tree_cone' : 'tree_poplar') : h3 < 0.48 ? 'tree_round' : h3 < 0.8 ? 'tree_cone' : 'tree_poplar';
      const sc = 1.15 + hashN(`fors#${i}`, 1) * 1.35;
      kitPool(species).add(
        {},
        trsMatrix(wx, wy - 0.25, wz, h3 * Math.PI * 2, sc, sc * (0.9 + h1 * 0.35), sc),
        { aging: 0, tint: [0.78 + h1 * 0.24, 0.85 + h2 * 0.2, 0.76 + h3 * 0.18] }
      );
    }
  }

  return { heightAt, addFlatPad, buildTerrainMesh, scatterForest };
}
