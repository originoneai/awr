"""AWR region city kit (Cities: Skylines 2 style, real-world metres).

Exports assets/city_kit.glb with one named object per archetype, origin at lot centre / ground.
Building front faces Blender -Y (three.js +Z). Long axis of 'm' lots runs along Blender Y.

Material name prefixes drive the three.js building shader:
  W1 residential windows  W2 office ribbon windows  W3 storefront + upper windows
  W4 industrial clerestory  W5 glass curtain wall  W6 civic tall windows
  R_ roof  X_ metal  L_ emissive light  V_ vegetation  G_ ground  (anything else = plain)

Lot tiers: s = 14x14 m (L1/L2), m = 14x28 m (L3), l = 28x28 m (L4), xl = 42x42 m (L5).
Run: blender --background --python build_city_kit.py
"""
import bpy
import bmesh
import math
import os

HERE = os.path.dirname(os.path.abspath(__file__))
OUT = os.path.normpath(os.path.join(HERE, "..", "public", "assets", "city_kit.glb"))
os.makedirs(os.path.dirname(OUT), exist_ok=True)
bpy.ops.wm.read_factory_settings(use_empty=True)

MATS = {}
CUR = []
KIT = []


def M(name, rgb, rough=0.75, metal=0.0, emit=None, strength=0.0):
    if name in MATS:
        return MATS[name]
    m = bpy.data.materials.new(name)
    m.use_nodes = True
    b = m.node_tree.nodes["Principled BSDF"]
    b.inputs["Base Color"].default_value = (*rgb, 1.0)
    b.inputs["Roughness"].default_value = rough
    b.inputs["Metallic"].default_value = metal
    if emit:
        b.inputs["Emission Color"].default_value = (*emit, 1.0)
        b.inputs["Emission Strength"].default_value = strength
    MATS[name] = m
    return m


# ---- palette (linear-ish albedo) -------------------------------------------
BRICK = M("W1_Brick", (0.36, 0.17, 0.11), 0.85)
BRICK_L = M("W1_BrickLight", (0.55, 0.36, 0.24), 0.85)
PLASTER = M("W1_Plaster", (0.78, 0.74, 0.66), 0.8)
PLASTER_W = M("W1_PlasterWarm", (0.75, 0.6, 0.42), 0.8)
PLASTER_G = M("W1_PlasterGrey", (0.55, 0.57, 0.58), 0.8)
OFFICE_STONE = M("W2_OfficeStone", (0.62, 0.6, 0.56), 0.6)
OFFICE_DARK = M("W2_OfficeDark", (0.2, 0.22, 0.25), 0.45, 0.3)
STORE = M("W3_Store", (0.7, 0.66, 0.6), 0.7)
STORE_R = M("W3_StoreRed", (0.5, 0.2, 0.15), 0.75)
IND = M("W4_Industrial", (0.5, 0.5, 0.48), 0.8)
IND_M = M("W4_IndustrialMetal", (0.36, 0.42, 0.46), 0.55, 0.4)
IND_B = M("W4_IndustrialBrick", (0.4, 0.2, 0.13), 0.85)
GLASS = M("W5_Glass", (0.14, 0.24, 0.32), 0.12, 0.3)
GLASS_G = M("W5_GlassGreen", (0.14, 0.28, 0.26), 0.12, 0.3)
CIVIC = M("W6_Civic", (0.82, 0.78, 0.7), 0.7)
CIVIC_R = M("W6_CivicRed", (0.55, 0.3, 0.22), 0.8)

ROOF_FLAT = M("R_Flat", (0.32, 0.32, 0.33), 0.9)
ROOF_TILE = M("R_Tile", (0.42, 0.16, 0.1), 0.8)
ROOF_SLATE = M("R_Slate", (0.18, 0.2, 0.23), 0.7)
ROOF_METAL = M("R_Metal", (0.45, 0.48, 0.5), 0.45, 0.5)
ROOF_GREEN = M("V_RoofGarden", (0.2, 0.38, 0.14), 0.9)
COPPER = M("R_Copper", (0.3, 0.55, 0.45), 0.5, 0.4)

METAL = M("X_Metal", (0.55, 0.57, 0.58), 0.4, 0.8)
METAL_D = M("X_MetalDark", (0.18, 0.19, 0.2), 0.45, 0.7)
STEEL_Y = M("X_SteelYellow", (0.85, 0.6, 0.05), 0.5, 0.4)
STEEL_O = M("X_SteelOrange", (0.8, 0.32, 0.06), 0.5, 0.4)
SCAFFOLD = M("X_Scaffold", (0.6, 0.6, 0.6), 0.5, 0.7)
CONCRETE = M("P_Concrete", (0.6, 0.6, 0.58), 0.9)
CONCRETE_D = M("P_ConcreteDark", (0.38, 0.38, 0.37), 0.9)
WHITE = M("P_White", (0.85, 0.86, 0.86), 0.6)
WOOD = M("P_Wood", (0.45, 0.3, 0.16), 0.8)
NETTING = M("P_Netting", (0.85, 0.35, 0.05), 0.9)
HOARD = M("P_Hoarding", (0.15, 0.32, 0.6), 0.7)
HOARD_W = M("P_HoardingWhite", (0.85, 0.85, 0.83), 0.7)
RED = M("P_Red", (0.7, 0.06, 0.05), 0.6)
SAND = M("P_Sand", (0.62, 0.5, 0.33), 0.95)
CANVAS_R = M("P_AwningRed", (0.6, 0.08, 0.06), 0.8)
CANVAS_G = M("P_AwningGreen", (0.08, 0.35, 0.18), 0.8)
CANVAS_B = M("P_AwningBlue", (0.06, 0.2, 0.5), 0.8)
CONT = [M("P_ContainerRed", (0.55, 0.1, 0.07), 0.6, 0.3), M("P_ContainerBlue", (0.06, 0.2, 0.45), 0.6, 0.3),
        M("P_ContainerGreen", (0.1, 0.35, 0.15), 0.6, 0.3), M("P_ContainerOrange", (0.8, 0.38, 0.05), 0.6, 0.3)]
LIGHT = M("L_Light", (1.0, 0.92, 0.75), 0.4, 0.0, (1.0, 0.85, 0.6), 2.0)
LIGHT_R = M("L_LightRed", (1.0, 0.1, 0.08), 0.4, 0.0, (1.0, 0.1, 0.08), 3.0)
SIGN = M("L_Sign", (0.2, 0.7, 1.0), 0.4, 0.0, (0.2, 0.7, 1.0), 2.0)
METRO_P = M("P_MetroPurple", (0.42, 0.14, 0.78), 0.35, 0.25)
METRO_L = M("L_MetroGlow", (0.65, 0.32, 1.0), 0.3, 0.0, (0.65, 0.32, 1.0), 2.6)
SUIT_NAVY = M("P_SuitNavy", (0.07, 0.11, 0.22), 0.7)
AGENT_CLAUDE = M("P_AgentClaude", (0.86, 0.38, 0.16), 0.55)
AGENT_GEMINI = M("P_AgentGemini", (0.12, 0.42, 0.92), 0.45)
AGENT_CODEX = M("P_AgentCodex", (0.06, 0.62, 0.46), 0.5)
LEAF = M("V_Leaf", (0.16, 0.34, 0.1), 0.85)
LEAF_D = M("V_LeafDark", (0.08, 0.22, 0.08), 0.85)
BARK = M("P_Bark", (0.25, 0.17, 0.1), 0.9)
WATER = M("G_Water", (0.05, 0.18, 0.25), 0.08, 0.1)
FIELD = M("G_Field", (0.18, 0.42, 0.15), 0.9)
GRAVEL = M("G_Gravel", (0.45, 0.43, 0.4), 0.95)
ASPHALT = M("G_Asphalt", (0.12, 0.12, 0.13), 0.9)
HELIPAD = M("G_Helipad", (0.2, 0.2, 0.22), 0.8)
TRAIN_W = M("P_TrainWhite", (0.88, 0.9, 0.92), 0.3, 0.2)
TRAIN_B = M("P_TrainBlue", (0.05, 0.25, 0.6), 0.35, 0.2)
TRAIN_WIN = M("W5_TrainGlass", (0.05, 0.08, 0.1), 0.1, 0.4)
SKIN = M("P_Skin", (0.6, 0.42, 0.3), 0.8)
HIVIS = M("P_HiVis", (0.95, 0.55, 0.05), 0.7)


# ---- primitives ---------------------------------------------------------------
def _add(obj, mat):
    obj.data.materials.append(mat)
    CUR.append(obj)
    return obj


def box(x, y, z, sx, sy, sz, m, rz=0.0):
    bpy.ops.mesh.primitive_cube_add(size=1, location=(x, y, z + sz / 2), rotation=(0, 0, rz))
    o = bpy.context.active_object
    o.scale = (sx, sy, sz)
    return _add(o, m)


def cyl(x, y, z, r, h, m, n=16, rx=0.0, ry=0.0):
    bpy.ops.mesh.primitive_cylinder_add(vertices=n, radius=r, depth=h, location=(x, y, z + h / 2), rotation=(rx, ry, 0))
    return _add(bpy.context.active_object, m)


def cone(x, y, z, r1, r2, h, m, n=16):
    bpy.ops.mesh.primitive_cone_add(vertices=n, radius1=r1, radius2=r2, depth=h, location=(x, y, z + h / 2))
    return _add(bpy.context.active_object, m)


def sphere(x, y, z, r, m, seg=16, ring=8, sz=1.0):
    bpy.ops.mesh.primitive_uv_sphere_add(segments=seg, ring_count=ring, radius=r, location=(x, y, z))
    o = bpy.context.active_object
    o.scale = (1, 1, sz)
    return _add(o, m)


def blob(x, y, z, r, m, sub=1, sz=1.0):
    bpy.ops.mesh.primitive_ico_sphere_add(subdivisions=sub, radius=r, location=(x, y, z))
    o = bpy.context.active_object
    o.scale = (1, 1, sz)
    return _add(o, m)


def prism(x, y, z, w, d, h, m, axis="x"):
    """Gable roof: ridge runs along `axis`."""
    me = bpy.data.meshes.new("prism")
    bm = bmesh.new()
    if axis == "x":
        pts = [(-w / 2, -d / 2, 0), (w / 2, -d / 2, 0), (w / 2, d / 2, 0), (-w / 2, d / 2, 0), (-w / 2, 0, h), (w / 2, 0, h)]
        faces = [(0, 1, 5, 4), (2, 3, 4, 5), (0, 4, 3), (1, 2, 5), (0, 3, 2, 1)]
    else:
        pts = [(-w / 2, -d / 2, 0), (w / 2, -d / 2, 0), (w / 2, d / 2, 0), (-w / 2, d / 2, 0), (0, -d / 2, h), (0, d / 2, h)]
        faces = [(1, 2, 5, 4), (3, 0, 4, 5), (0, 1, 4), (2, 3, 5), (0, 3, 2, 1)]
    vs = [bm.verts.new((px + x, py + y, pz + z)) for px, py, pz in pts]
    for f in faces:
        bm.faces.new([vs[i] for i in f])
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    bm.to_mesh(me)
    bm.free()
    o = bpy.data.objects.new("prism", me)
    bpy.context.collection.objects.link(o)
    return _add(o, m)


def lathe(x, y, z, profile, m, n=24):
    """Surface of revolution from [(radius, height), ...]."""
    me = bpy.data.meshes.new("lathe")
    bm = bmesh.new()
    rings = []
    for r, h in profile:
        ring = [bm.verts.new((x + r * math.cos(2 * math.pi * k / n), y + r * math.sin(2 * math.pi * k / n), z + h)) for k in range(n)]
        rings.append(ring)
    for a, b in zip(rings, rings[1:]):
        for k in range(n):
            bm.faces.new((a[k], a[(k + 1) % n], b[(k + 1) % n], b[k]))
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    bm.to_mesh(me)
    bm.free()
    o = bpy.data.objects.new("lathe", me)
    bpy.context.collection.objects.link(o)
    return _add(o, m)


def finalize(name, smooth=False):
    bpy.ops.object.select_all(action="DESELECT")
    for o in CUR:
        o.select_set(True)
    bpy.context.view_layer.objects.active = CUR[0]
    bpy.ops.object.transform_apply(location=True, rotation=True, scale=True)
    if len(CUR) > 1:
        bpy.ops.object.join()
    o = bpy.context.view_layer.objects.active
    o.name = name
    o.data.name = name
    me = o.data
    me.polygons.foreach_set("use_smooth", [True] * len(me.polygons))
    try:
        me.set_sharp_from_angle(angle=math.radians(50 if smooth else 30))
    except Exception:
        pass
    KIT.append(o)
    CUR.clear()


def arche(name, fn, *args, smooth=False):
    fn(*args)
    finalize(name, smooth)


# ---- shared details -------------------------------------------------------------
def flat_roof(x, y, z, w, d, units=2, seed=0):
    box(x, y, z, w + 0.3, d + 0.3, 0.35, ROOF_FLAT)
    for i in range(units):
        ox = ((i * 7 + seed * 3) % 5 - 2) * w * 0.12
        oy = ((i * 5 + seed) % 5 - 2) * d * 0.12
        box(x + ox, y + oy, z + 0.35, min(3.0, w * 0.25), min(2.2, d * 0.2), 1.4, METAL)


def balconies(x, y, z0, length, floors, fh, side, along="x", start=1):
    """Thin balcony slabs on a facade (side: -1 front, +1 back for along=x)."""
    for f in range(start, floors):
        z = z0 + f * fh
        if along == "x":
            box(x, y + side * 0.6, z, length * 0.9, 1.2, 0.18, CONCRETE)
            box(x, y + side * 1.15, z + 0.18, length * 0.9, 0.06, 1.0, GLASS)
        else:
            box(x + side * 0.6, y, z, 1.2, length * 0.9, 0.18, CONCRETE)
            box(x + side * 1.15, y, z + 0.18, 0.06, length * 0.9, 1.0, GLASS)


def crown(x, y, z, w, d, h=3.0, m=METAL_D):
    box(x, y, z, w, d, h, m)
    box(x, y, z + h, w * 0.6, d * 0.6, 1.5, METAL)


# =============================================================================
# RESIDENTIAL
# =============================================================================
def res_house(wall):
    box(0, 0, 0, 9.6, 7.2, 6.0, wall)
    prism(0, 0, 6.0, 10.4, 8.0, 3.0, ROOF_TILE, "x")
    box(2.9, 1.4, 6.4, 0.8, 0.8, 2.6, BRICK)
    box(0, -4.2, 0, 3.2, 1.6, 0.25, CONCRETE)
    box(0, -4.4, 2.7, 3.6, 1.8, 0.2, ROOF_SLATE)
    for sx in (-1.6, 1.6):
        box(sx, -5.0, 0, 0.18, 0.18, 2.7, WHITE)


def res_townhouse():
    box(0, 0, 0, 9.6, 9.6, 9.0, BRICK_L)
    for x in (-3.2, 0.0, 3.2):
        box(x, -4.85, 0, 0.25, 0.3, 9.0, CONCRETE_D)
    balconies(0, -4.8, 0, 9.6, 3, 3.0, -1)
    flat_roof(0, 0, 9.0, 9.6, 9.6, 2, 1)


def res_small_apt():
    box(0, 0, 0, 9.6, 9.6, 12.0, PLASTER_G)
    box(0, -4.85, 0, 2.4, 0.4, 12.6, CONCRETE)
    flat_roof(0, 0, 12.0, 9.6, 9.6, 2, 2)
    box(2.4, 2.4, 12.35, 2.4, 2.4, 2.2, CONCRETE)


def res_slab():
    box(0, 0, 0, 9.6, 24.0, 18.0, PLASTER)
    balconies(-4.8, 0, 0, 22.0, 6, 3.0, -1, along="y")
    balconies(4.8, 0, 0, 22.0, 6, 3.0, 1, along="y")
    box(0, 0, 18.0, 10.0, 24.4, 0.35, ROOF_FLAT)
    box(0, 4.8, 18.35, 7.2, 9.6, 0.3, ROOF_GREEN)
    box(0, -7.2, 18.35, 3.0, 3.0, 2.4, CONCRETE)


def res_lshape():
    box(0, -4.8, 0, 9.6, 14.4, 15.0, PLASTER_W)
    box(0, 7.2, 0, 9.6, 9.6, 12.0, BRICK)
    flat_roof(0, -4.8, 15.0, 9.6, 14.4, 2, 3)
    box(0, 7.2, 12.0, 9.9, 9.9, 0.35, ROOF_FLAT)
    balconies(-4.8, -4.8, 0, 13.0, 5, 3.0, -1, along="y")


def res_tower():
    box(0, 0, 0, 19.2, 19.2, 6.0, STORE)
    box(0, 0, 6.0, 19.6, 19.6, 0.4, ROOF_GREEN)
    box(0, 0, 6.0, 14.4, 14.4, 54.0, PLASTER)
    for sx, sy in ((-1, -1), (1, -1), (1, 1), (-1, 1)):
        for f in range(3, 20, 1):
            box(sx * 6.6, sy * 6.6, 6.0 + f * 3.0 - 0.1, 3.6, 3.6, 0.16, CONCRETE)
    crown(0, 0, 60.0, 10.0, 10.0, 3.0, CONCRETE_D)


def res_courtyard():
    for x, y, sx, sy in ((0, -9.6, 24, 4.8), (0, 9.6, 24, 4.8), (-9.6, 0, 4.8, 14.4), (9.6, 0, 4.8, 14.4)):
        box(x, y, 0, sx, sy, 18.0, BRICK_L)
        box(x, y, 18.0, sx + 0.3, sy + 0.3, 0.35, ROOF_FLAT)
    box(0, 0, 0, 14.0, 14.0, 0.2, FIELD)
    for x, y in ((-3.5, -3.5), (3.5, 3.5), (3.5, -3.5)):
        cyl(x, y, 0.2, 0.18, 2.0, BARK, 6)
        blob(x, y, 3.0, 1.6, LEAF)


def res_twin():
    box(0, 0, 0, 36.0, 36.0, 9.0, STORE)
    box(0, 0, 9.0, 36.4, 36.4, 0.4, ROOF_GREEN)
    for x, y, h in ((-9.6, -9.6, 84.0), (9.6, 9.6, 66.0)):
        box(x, y, 9.4, 12.0, 12.0, h, PLASTER_G)
        balconies(x, y - 6.0, 9.4, 12.0, int(h / 3.0), 3.0, -1)
        crown(x, y, 9.4 + h, 9.0, 9.0, 3.5)


# =============================================================================
# COMMERCIAL
# =============================================================================
def awning(x, y, z, w, m):
    box(x, y, z, w, 1.6, 0.15, m)


def com_corner():
    box(0, 0, 0, 12.0, 9.6, 8.0, STORE_R)
    awning(0, -5.4, 3.4, 11.6, CANVAS_R)
    box(-6.1, -2.0, 4.6, 0.3, 4.0, 1.2, SIGN)
    flat_roof(0, 0, 8.0, 12.0, 9.6, 2, 4)


def com_cafe_row():
    box(0, 0, 0, 12.0, 12.0, 4.8, STORE)
    for i, m in enumerate((CANVAS_G, CANVAS_B, CANVAS_R)):
        awning(-4.0 + i * 4.0, -6.8, 3.2, 3.6, m)
    flat_roof(0, 0, 4.8, 12.0, 12.0, 3, 5)
    box(0, -6.1, 4.8, 10.0, 0.3, 1.0, SIGN)


def com_mixed():
    box(0, 0, 0, 12.0, 12.0, 4.5, STORE)
    box(0, 0, 4.5, 12.0, 12.0, 9.0, PLASTER_W)
    awning(0, -6.8, 3.4, 11.6, CANVAS_B)
    balconies(0, -6.0, 4.5, 12.0, 3, 3.0, -1, start=0)
    flat_roof(0, 0, 13.5, 12.0, 12.0, 2, 6)


def com_strip():
    box(0, 2.0, 0, 12.0, 20.0, 5.4, STORE)
    box(-6.6, 2.0, 3.6, 1.6, 20.0, 0.2, ROOF_METAL)
    box(-6.2, 2.0, 5.4, 0.3, 18.0, 1.2, SIGN)
    flat_roof(0, 2.0, 5.4, 12.0, 20.0, 4, 7)
    box(0, -10.4, 0, 10.0, 3.0, 0.05, ASPHALT)


def com_dept():
    box(0, 0, 0, 12.0, 24.0, 16.0, STORE)
    cyl(-6.0, -12.0, 0, 3.6, 18.0, GLASS, 24)
    box(-6.3, 0, 6.0, 0.4, 16.0, 2.0, SIGN)
    flat_roof(0, 0, 16.0, 12.0, 24.0, 4, 8)


def com_mall():
    box(0, 0, 0, 24.0, 24.0, 15.0, STORE)
    box(0, 0, 15.0, 24.4, 24.4, 0.35, ROOF_FLAT)
    box(0, 0, 15.35, 9.0, 9.0, 4.0, GLASS)
    box(0, -12.2, 4.0, 12.0, 0.5, 2.2, SIGN)
    for x in (-8.0, 8.0):
        box(x, 6.0, 15.35, 3.0, 3.0, 1.6, METAL)


def com_hotel():
    box(0, 0, 0, 24.0, 24.0, 9.0, STORE)
    box(0, 0, 9.0, 24.4, 24.4, 0.4, ROOF_FLAT)
    box(0, 0, 9.4, 9.0, 21.0, 36.0, OFFICE_STONE)
    crown(0, 0, 45.4, 6.0, 15.0, 2.5)
    box(0, -12.4, 6.0, 8.0, 0.4, 2.0, SIGN)


def com_mega():
    box(0, 0, 0, 36.0, 36.0, 18.0, STORE_R)
    box(-4.5, -4.5, 18.0, 27.0, 27.0, 0.4, ROOF_FLAT)
    box(-4.5, -4.5, 18.4, 18.0, 18.0, 5.0, GLASS)
    box(10.5, 10.5, 18.0, 15.0, 15.0, 60.0, GLASS)
    crown(10.5, 10.5, 78.0, 10.0, 10.0, 4.0)
    box(0, -18.3, 10.0, 20.0, 0.5, 3.0, SIGN)


# =============================================================================
# OFFICE
# =============================================================================
def off_small():
    box(0, 0, 0, 12.0, 9.0, 14.4, OFFICE_STONE)
    flat_roof(0, 0, 14.4, 12.0, 9.0, 2, 9)


def off_slim():
    box(0, 0, 0, 9.0, 9.0, 21.6, GLASS)
    crown(0, 0, 21.6, 7.0, 7.0, 2.0)


def off_setback():
    box(0, 0, 0, 12.0, 12.0, 10.8, OFFICE_DARK)
    box(0, 0, 10.8, 12.3, 12.3, 0.3, ROOF_FLAT)
    box(0, 1.5, 11.1, 9.0, 9.0, 7.2, GLASS_G)
    crown(0, 1.5, 18.3, 6.0, 6.0, 1.5)


def off_mid():
    box(0, 0, 0, 12.0, 24.0, 36.0, GLASS)
    box(0, 0, 0, 12.4, 24.4, 4.2, OFFICE_STONE)
    crown(0, 0, 36.0, 9.0, 18.0, 2.5)


def off_stepped():
    box(0, 0, 0, 12.0, 24.0, 21.6, OFFICE_STONE)
    box(0, 3.0, 21.6, 12.0, 18.0, 14.4, OFFICE_STONE)
    box(0, 6.0, 36.0, 12.0, 12.0, 14.4, GLASS)
    crown(0, 6.0, 50.4, 8.0, 8.0, 2.5)
    box(0, -6.0, 21.6, 12.3, 6.3, 0.3, ROOF_GREEN)


def off_tower():
    box(0, 0, 0, 24.0, 24.0, 10.8, OFFICE_STONE)
    box(0, 0, 10.8, 24.4, 24.4, 0.4, ROOF_GREEN)
    box(0, 0, 11.2, 18.0, 18.0, 97.2, GLASS)
    crown(0, 0, 108.4, 15.0, 15.0, 4.0)
    cyl(0, 0, 113.9, 0.4, 14.0, METAL, 8)


def off_twin():
    box(-6.0, 0, 0, 9.0, 21.0, 72.0, GLASS)
    box(6.0, 0, 0, 9.0, 21.0, 54.0, GLASS_G)
    crown(-6.0, 0, 72.0, 7.0, 16.0, 3.0)
    crown(6.0, 0, 54.0, 7.0, 16.0, 3.0)
    box(0, 0, 30.0, 3.0, 6.0, 4.0, GLASS)


def off_sky():
    box(0, 0, 0, 36.0, 36.0, 14.4, OFFICE_STONE)
    box(0, 0, 14.4, 36.4, 36.4, 0.4, ROOF_GREEN)
    box(0, 0, 14.8, 24.0, 24.0, 86.4, GLASS)
    box(0, 0, 101.2, 21.0, 21.0, 50.4, GLASS)
    box(0, 0, 151.6, 18.0, 18.0, 28.8, GLASS)
    crown(0, 0, 180.4, 14.0, 14.0, 5.0)
    cyl(0, 0, 186.9, 0.6, 24.0, METAL, 8)


# =============================================================================
# INDUSTRIAL
# =============================================================================
def sawtooth(x, y, z, w, d, n, m=ROOF_METAL):
    step = d / n
    for i in range(n):
        prism(x, y - d / 2 + step * (i + 0.5), z, w, step, 2.2, m, "x")


def ind_workshop():
    box(0, 0, 0, 12.0, 9.0, 6.0, IND_B)
    sawtooth(0, 0, 6.0, 12.0, 9.0, 3)
    box(0, -4.6, 0, 4.0, 0.3, 4.2, METAL_D)


def ind_factory_s():
    box(0, 0, 0, 12.0, 12.0, 7.2, IND)
    flat_roof(0, 0, 7.2, 12.0, 12.0, 2, 10)
    cyl(4.2, 4.2, 0, 0.9, 20.0, IND_B, 12)
    box(-3.0, -6.1, 0, 4.0, 0.3, 4.5, METAL_D)


def ind_shed_silo():
    box(-2.0, 0, 0, 7.0, 12.0, 6.0, IND_M)
    prism(-2.0, 0, 6.0, 7.4, 12.4, 1.6, ROOF_METAL, "y")
    for y in (-3.0, 3.0):
        cyl(3.8, y, 0, 2.0, 11.0, METAL, 16)
        cone(3.8, y, 11.0, 2.0, 0.3, 1.6, METAL, 16)


def ind_factory():
    box(0, 2.0, 0, 12.0, 20.0, 9.0, IND_B)
    sawtooth(0, 2.0, 9.0, 12.0, 20.0, 5)
    box(0, -10.0, 0, 9.0, 4.0, 6.0, IND)
    cyl(-3.5, -10.5, 0, 1.0, 26.0, CONCRETE_D, 12)
    cyl(3.0, -9.5, 6.0, 0.25, 6.0, METAL, 8, rx=math.pi / 2)


def ind_warehouse():
    box(0, 0, 0, 12.0, 24.0, 10.0, IND_M)
    prism(0, 0, 10.0, 12.6, 24.6, 1.6, ROOF_METAL, "y")
    for y in (-7.0, 0.0, 7.0):
        box(-6.1, y, 0, 0.3, 4.4, 5.0, METAL_D)


def ind_plant():
    box(0, -4.5, 0, 24.0, 15.0, 12.0, IND)
    flat_roof(0, -4.5, 12.0, 24.0, 15.0, 3, 11)
    for x in (-8.0, 0.0, 8.0):
        cyl(x, 8.0, 0, 3.4, 10.0, METAL, 20)
        cyl(x, 8.0, 10.0, 3.5, 0.4, METAL_D, 20)
    cyl(-12.0, 3.0, 8.0, 0.4, 24.0, METAL_D, 8, ry=math.pi / 2)


def ind_steel():
    box(0, -3.0, 0, 24.0, 18.0, 14.0, IND_B)
    prism(0, -3.0, 14.0, 24.6, 18.6, 3.0, ROOF_METAL, "x")
    for x in (-6.0, 6.0):
        cyl(x, 9.0, 0, 1.3, 36.0, CONCRETE_D, 14)
        cyl(x, 9.0, 34.0, 1.45, 1.0, RED, 14)
    box(10.0, 9.0, 4.0, 3.0, 6.0, 3.0, METAL)


def ind_refinery():
    for i, (x, y) in enumerate(((-12, -12), (-3, -12), (6, -12), (-12, -3), (-3, -3), (6, -3))):
        cyl(x, y, 0, 3.8, 9.0, WHITE if i % 2 else METAL, 20)
    for x, h in ((-10.0, 42.0), (-4.0, 34.0)):
        cyl(x, 10.0, 0, 1.8, h, METAL, 14)
        cyl(x, 10.0, h, 2.0, 0.6, STEEL_O, 14)
    box(10.0, 8.0, 0, 12.0, 14.0, 10.0, IND)
    for z in (4.0, 7.0):
        box(0, 4.0, z, 30.0, 0.8, 0.5, METAL_D)
    cyl(14.0, 14.0, 0, 0.6, 30.0, STEEL_O, 10)


# =============================================================================
# UTILITY / INFRASTRUCTURE
# =============================================================================
def utl_substation():
    box(0, 0, 0, 12.0, 12.0, 0.15, GRAVEL)
    for x in (-3.0, 3.0):
        for y in (-2.5, 2.5):
            box(x, y, 0.15, 2.4, 1.8, 2.6, METAL_D)
            cyl(x, y, 2.75, 0.25, 1.2, WHITE, 8)
    for x in (-5.0, 5.0):
        box(x, 0, 0, 0.3, 0.3, 9.0, METAL)
    box(0, 0, 8.7, 10.3, 0.3, 0.3, METAL)
    for x, y, sx, sy in ((0, -5.9, 12, 0.08), (0, 5.9, 12, 0.08), (-5.9, 0, 0.08, 12), (5.9, 0, 0.08, 12)):
        box(x, y, 0, sx, sy, 2.2, METAL)


def utl_watertower():
    box(-3.0, -3.0, 0, 5.0, 5.0, 4.0, CIVIC)
    for sx, sy in ((-1, -1), (1, -1), (1, 1), (-1, 1)):
        cyl(2.0 + sx * 2.2, 2.0 + sy * 2.2, 0, 0.3, 18.0, METAL, 8)
    cyl(2.0, 2.0, 18.0, 4.2, 5.0, WHITE, 24)
    cone(2.0, 2.0, 23.0, 4.2, 0.5, 2.0, METAL, 24)


def utl_telecom():
    box(-3.0, 2.0, 0, 5.0, 4.0, 3.0, CONCRETE)
    cone(2.0, -1.0, 0, 1.6, 0.25, 40.0, STEEL_O, 4)
    for z, rot in ((24.0, 0.0), (30.0, 1.6), (34.0, 3.2)):
        cyl(2.0 + math.cos(rot) * 1.0, -1.0 + math.sin(rot) * 1.0, z, 0.9, 0.3, WHITE, 16, rx=math.pi / 2)
    box(2.0, -1.0, 40.0, 0.25, 0.25, 0.6, LIGHT_R)


def utl_basins():
    for y in (-6.0, 4.0):
        box(-1.5, y, 0, 9.0, 8.0, 1.2, CONCRETE)
        box(-1.5, y, 1.2, 8.4, 7.4, 0.05, WATER)
    box(4.5, 10.0, 0, 4.0, 6.0, 5.0, CIVIC)
    flat_roof(4.5, 10.0, 5.0, 4.0, 6.0, 1, 12)


def utl_datacenter():
    box(0, 0, 0, 12.0, 24.0, 10.0, CONCRETE)
    box(-6.05, 0, 3.0, 0.1, 22.0, 0.4, SIGN)
    box(0, 0, 10.0, 12.3, 24.3, 0.3, ROOF_FLAT)
    for x in (-3.0, 3.0):
        for y in range(-9, 10, 4):
            box(x, y, 10.3, 2.6, 2.6, 1.2, METAL)
            cyl(x, y, 11.5, 1.0, 0.3, METAL_D, 12)


def utl_watertreat():
    for x, y in ((-6.5, -6.5), (6.5, -6.5), (-6.5, 6.5), (6.5, 6.5)):
        cyl(x, y, 0, 5.2, 2.2, CONCRETE, 28)
        cyl(x, y, 2.2, 4.8, 0.05, WATER, 28)
        box(x, y, 2.2, 9.6, 0.3, 0.4, METAL)
    box(0, 0, 0, 5.0, 5.0, 6.0, CIVIC)


def utl_gasplant():
    box(0, -5.0, 0, 24.0, 12.0, 15.0, IND)
    prism(0, -5.0, 15.0, 24.6, 12.6, 2.0, ROOF_METAL, "x")
    for x in (-6.0, 6.0):
        cyl(x, 6.0, 0, 1.5, 40.0, CONCRETE_D, 14)
    for x in (-8.0, 0.0, 8.0):
        box(x, 10.0, 0, 3.0, 2.4, 3.0, METAL_D)


def utl_powerplant():
    prof = [(12.5, 0), (10.2, 14), (8.4, 30), (8.2, 36), (9.2, 46)]
    lathe(-9.0, 8.0, 0, prof, CONCRETE, 28)
    lathe(9.0, 8.0, 0, prof, CONCRETE, 28)
    box(0, -10.0, 0, 30.0, 12.0, 18.0, IND)
    flat_roof(0, -10.0, 18.0, 30.0, 12.0, 4, 13)
    cyl(14.0, -15.0, 0, 1.6, 62.0, CONCRETE_D, 14)
    cyl(14.0, -15.0, 59.0, 1.75, 1.2, RED, 14)


# =============================================================================
# CIVIC
# =============================================================================
def civ_library():
    box(0, 1.0, 0, 12.0, 10.0, 8.4, CIVIC)
    box(0, -5.0, 0, 9.0, 2.0, 0.6, CIVIC)
    for x in (-3.6, -1.2, 1.2, 3.6):
        cyl(x, -4.6, 0.6, 0.35, 6.0, WHITE, 12)
    prism(0, -4.5, 6.6, 9.4, 2.6, 1.8, CIVIC, "x")
    box(0, 1.0, 8.4, 12.3, 10.3, 0.3, ROOF_SLATE)


def civ_clinic():
    box(0, 0, 0, 12.0, 12.0, 12.6, CIVIC)
    flat_roof(0, 0, 12.6, 12.0, 12.0, 2, 14)
    box(0, -6.1, 9.0, 1.8, 0.2, 0.6, LIGHT_R)
    box(0, -6.1, 8.4, 0.6, 0.2, 1.8, LIGHT_R)


def civ_hall():
    box(0, 0, 0, 12.0, 9.6, 6.0, CIVIC_R)
    prism(0, 0, 6.0, 12.6, 10.2, 3.2, ROOF_SLATE, "x")
    box(0, -5.0, 0, 3.0, 0.4, 3.2, WOOD)


def civ_school():
    box(0, -6.0, 0, 12.0, 14.0, 12.6, CIVIC_R)
    flat_roof(0, -6.0, 12.6, 12.0, 14.0, 2, 15)
    box(0, 7.0, 0, 12.0, 11.0, 0.08, FIELD)
    box(0, 7.0, 0.08, 9.0, 0.15, 0.02, WHITE)
    for y in (2.2, 11.8):
        box(0, y, 0.08, 3.0, 0.1, 1.6, WHITE)


def civ_museum():
    box(0, 2.0, 0, 12.0, 20.0, 10.0, CIVIC)
    box(0, -10.0, 0, 8.0, 4.0, 6.0, GLASS)
    box(0, 2.0, 10.0, 12.3, 20.3, 0.4, ROOF_FLAT)
    box(0, 2.0, 10.4, 6.0, 12.0, 1.2, GLASS)


def civ_university():
    for x, y, sx, sy in ((0, -9.6, 24, 4.8), (0, 9.6, 24, 4.8), (-9.6, 0, 4.8, 14.4), (9.6, 0, 4.8, 14.4)):
        box(x, y, 0, sx, sy, 16.8, CIVIC_R)
        box(x, y, 16.8, sx + 0.3, sy + 0.3, 0.35, ROOF_SLATE)
    box(0, -9.6, 16.8, 4.0, 4.0, 14.0, CIVIC_R)
    cone(0, -9.6, 30.8, 3.2, 0.2, 5.0, COPPER, 4)
    box(0, 0, 0, 14.0, 14.0, 0.15, FIELD)


def civ_hospital():
    box(0, 0, 0, 24.0, 9.6, 21.0, CIVIC)
    box(0, 0, 0, 9.6, 24.0, 21.0, CIVIC)
    box(0, 0, 21.0, 24.3, 9.9, 0.35, ROOF_FLAT)
    box(0, 0, 21.0, 9.9, 24.3, 0.35, ROOF_FLAT)
    cyl(0, 6.0, 21.35, 4.0, 0.25, HELIPAD, 24)
    box(0, -12.1, 16.0, 2.6, 0.2, 0.8, LIGHT_R)
    box(0, -12.1, 15.1, 0.8, 0.2, 2.6, LIGHT_R)


def civ_center():
    box(0, 0, 0, 36.0, 36.0, 14.0, CIVIC)
    box(0, 0, 14.0, 36.4, 36.4, 0.4, ROOF_SLATE)
    cyl(0, 0, 14.4, 10.0, 6.0, CIVIC, 32)
    sphere(0, 0, 20.4, 10.0, COPPER, 32, 16, 0.75)
    cyl(0, 0, 27.6, 1.2, 4.0, CIVIC, 12)
    for x in range(-15, 16, 5):
        cyl(x, -18.6, 0, 0.6, 12.0, WHITE, 12)


# =============================================================================
# LOGISTICS
# =============================================================================
def container(x, y, z, rot, i):
    box(x, y, z, 6.0, 2.4, 2.6, CONT[i % 4], rz=rot)


def log_containers():
    box(0, 0, 0, 12.0, 12.0, 0.1, ASPHALT)
    for r in range(3):
        for h in range(2):
            for c in range(2):
                container(-3.0 + c * 6.2, -4.0 + r * 3.6, 0.1 + h * 2.6, 0.0, r * 3 + h + c)


def log_depot():
    box(0, 1.0, 0, 12.0, 9.0, 7.0, IND_M)
    prism(0, 1.0, 7.0, 12.6, 9.6, 1.4, ROOF_METAL, "x")
    box(0, -4.4, 3.8, 12.0, 2.4, 0.2, ROOF_METAL)
    for x in (-3.5, 3.5):
        box(x, -3.6, 0, 3.2, 0.3, 4.0, METAL_D)


def log_parcel():
    box(0, 0, 0, 12.0, 12.0, 8.0, WHITE)
    box(0, 0, 8.0, 12.3, 12.3, 0.3, ROOF_FLAT)
    box(0, -6.1, 5.5, 8.0, 0.2, 1.4, SIGN)
    box(6.5, 0, 3.0, 1.2, 10.0, 0.6, METAL)


def log_warehouse():
    box(0, 0, 0, 12.0, 24.0, 11.0, IND_M)
    box(0, 0, 11.0, 12.3, 24.3, 0.35, ROOF_FLAT)
    for y in range(-9, 10, 3):
        box(-6.1, y, 0.8, 0.3, 2.6, 3.2, METAL_D)
    box(-7.0, 0, 4.4, 2.0, 24.0, 0.2, ROOF_METAL)


def log_cold():
    box(0, 0, 0, 12.0, 24.0, 12.0, WHITE)
    box(0, 0, 12.0, 12.3, 24.3, 0.3, ROOF_FLAT)
    for y in range(-8, 9, 4):
        box(0, y, 12.3, 3.0, 2.0, 1.4, METAL)
    box(-6.1, 0, 8.0, 0.2, 10.0, 1.4, SIGN)


def log_dc():
    box(0, 0, 0, 24.0, 24.0, 13.0, IND_M)
    box(0, 0, 13.0, 24.3, 24.3, 0.35, ROOF_FLAT)
    for x in (-6.0, 0.0, 6.0):
        box(x, 0, 13.35, 1.6, 20.0, 0.6, GLASS)
    for x in range(-10, 11, 3):
        box(x, -12.1, 0.8, 2.4, 0.3, 3.2, METAL_D)


def gantry(x, y, h=16.0, span=14.0):
    for sx in (-span / 2, span / 2):
        box(x + sx, y, 0, 0.8, 0.8, h, STEEL_O)
    box(x, y, h, span + 1.0, 1.2, 1.2, STEEL_O)
    box(x, y, h - 2.0, 2.0, 2.0, 2.0, STEEL_O)


def log_terminal():
    box(0, 0, 0, 24.0, 24.0, 0.1, ASPHALT)
    for r in range(4):
        for c in range(3):
            for h in range(1 + (r + c) % 3):
                container(-7.0 + c * 7.0, -7.0 + r * 3.4, 0.1 + h * 2.6, 0.0, r + c + h)
    gantry(0, 8.5)


def log_park():
    box(0, -6.0, 0, 36.0, 24.0, 14.0, IND_M)
    box(0, -6.0, 14.0, 36.3, 24.3, 0.35, ROOF_FLAT)
    for c in range(5):
        for h in range(2):
            container(-12.0 + c * 6.2, 12.0, 0.1 + h * 2.6, 0.0, c + h)
            container(-12.0 + c * 6.2, 15.2, 0.1 + h * 2.6, 0.0, c + h + 1)
    gantry(-6.0, 13.6, 14.0, 16.0)
    gantry(8.0, 13.6, 14.0, 16.0)


# =============================================================================
# TEMPORARY (site offices, worker camps)
# =============================================================================
def cabin(x, y, z, rot=0.0):
    box(x, y, z, 6.0, 2.5, 2.6, HOARD_W, rz=rot)
    box(x, y, z + 2.6, 6.1, 2.6, 0.1, HOARD, rz=rot)


def tmp_containers():
    for i in range(3):
        cabin(-0.5, -3.0 + i * 2.7, 0)
    for i in range(2):
        cabin(-0.5, -1.65 + i * 2.7, 2.7)
    box(3.4, -3.0, 0, 0.8, 1.2, 5.4, METAL)


def tmp_cabins():
    for i in range(4):
        cabin(-2.0, -4.5 + i * 3.0, 0)
    cyl(4.0, 3.0, 0, 1.2, 2.4, WHITE, 12)


def tmp_sheds():
    box(-2.5, 0, 0, 6.0, 8.0, 3.0, WOOD)
    prism(-2.5, 0, 3.0, 6.4, 8.4, 1.2, ROOF_METAL, "y")
    box(3.0, -2.0, 0, 3.0, 3.0, 1.0, SAND)
    cabin(3.0, 3.0, 0, math.pi / 2)


def tmp_camp(scale):
    n = int(2 * scale)
    for r in range(n):
        for c in range(2):
            cabin(-3.5 + c * 7.0 - (scale - 1) * 6, -4.0 + r * 3.2 - (scale - 1) * 6, 0)
    cyl(0, 6.0 * scale - 2.0, 0, 0.08, 8.0, METAL, 6)
    box(0.6, 6.0 * scale - 2.0, 6.8, 1.2, 0.05, 0.8, RED)


# =============================================================================
# CONSTRUCTION SITE PARTS (normalised: frame height 30 m, JS scales Y)
# =============================================================================
TIER_FOOT = {"s": (10.0, 10.0), "m": (10.0, 24.0), "l": (22.0, 22.0), "xl": (34.0, 34.0)}
TIER_LOT = {"s": (14.0, 14.0), "m": (14.0, 28.0), "l": (28.0, 28.0), "xl": (42.0, 42.0)}


def construction_frame(tier):
    w, d = TIER_FOOT[tier]
    H = 30.0
    box(0, 0, 0, w * 0.35, d * 0.35, H + 1.5, CONCRETE)
    floors = 9
    for f in range(floors):
        box(0, 0, f * (H / floors), w, d, 0.32, CONCRETE)
    nx = max(2, int(w / 5))
    ny = max(2, int(d / 5))
    for i in range(nx + 1):
        for j in (0, ny):
            box(-w / 2 + i * w / nx, -d / 2 + j * d / ny, 0, 0.45, 0.45, H, CONCRETE_D)
    for j in range(1, ny):
        for i in (0, nx):
            box(-w / 2 + i * w / nx, -d / 2 + j * d / ny, 0, 0.45, 0.45, H, CONCRETE_D)
    # scaffold on two faces + netting
    off = 1.2
    for side in (-1, 1):
        y = side * (d / 2 + off)
        for i in range(int(w / 2.5) + 1):
            box(-w / 2 + i * 2.5, y, 0, 0.08, 0.08, H, SCAFFOLD)
        for z in range(0, int(H), 3):
            box(0, y, z + 1.5, w + 0.2, 0.08, 0.08, SCAFFOLD)
        box(0, y + side * 0.15, H * 0.45, w, 0.04, H * 0.5, NETTING)
    for side in (-1, 1):
        x = side * (w / 2 + off)
        for j in range(int(d / 2.5) + 1):
            box(x, -d / 2 + j * 2.5, 0, 0.08, 0.08, H, SCAFFOLD)
        for z in range(0, int(H), 3):
            box(x, 0, z + 1.5, 0.08, d + 0.2, 0.08, SCAFFOLD)
    for sx, sy in ((-1, -1), (1, 1)):
        box(sx * w / 2, sy * d / 2, H, 0.5, 0.5, 0.4, LIGHT)


def fence(tier):
    lw, ld = TIER_LOT[tier]
    w, d = lw - 1.0, ld - 1.0
    for x, y, sx, sy in ((0, -d / 2, w, 0.1), (0, d / 2, w, 0.1), (-w / 2, 0, 0.1, d), (w / 2, 0, 0.1, d)):
        box(x, y, 0, sx, sy, 2.2, HOARD)
        box(x, y, 2.2, sx + (0.05 if sx > 1 else 0.1), sy + (0.05 if sy > 1 else 0.1), 0.25, HOARD_W)
    box(0, -d / 2 - 0.1, 0, 4.0, 0.12, 2.4, METAL_D)


def halt_sign():
    for x in (-0.9, 0.9):
        box(x, 0, 0, 0.1, 0.1, 2.6, METAL)
    box(0, 0, 1.6, 2.4, 0.08, 1.2, RED)
    box(0, -0.06, 2.0, 1.6, 0.02, 0.25, WHITE)
    sphere(0, 0, 2.95, 0.18, LIGHT_R, 8, 6)


def stakes(tier):
    lw, ld = TIER_LOT[tier]
    w, d = lw - 3.0, ld - 3.0
    for sx in (-1, 1):
        for sy in (-1, 1):
            box(sx * w / 2, sy * d / 2, 0, 0.1, 0.1, 1.0, WOOD)
            box(sx * w / 2, sy * d / 2, 0.85, 0.12, 0.12, 0.15, HIVIS)
    for x, y, sx, sy in ((0, -d / 2, w, 0.02), (0, d / 2, w, 0.02), (-w / 2, 0, 0.02, d), (w / 2, 0, 0.02, d)):
        box(x, y, 0.6, sx, sy, 0.02, HIVIS)
    for k in range(3):
        a = k * 2 * math.pi / 3
        box(math.cos(a) * 0.35, -d / 2 + 2.0 + math.sin(a) * 0.35, 0, 0.05, 0.05, 1.5, METAL_D)
    box(0, -d / 2 + 2.0, 1.5, 0.3, 0.2, 0.2, STEEL_Y)


def pile():
    cone(0, 0, 0, 2.2, 0.2, 1.6, SAND, 12)
    for i in range(4):
        box(3.0, -1.2 + i * 0.25, 0, 4.0, 0.12, 0.12, METAL_D)
    for i in range(2):
        box(-3.2, -1.0 + i * 1.3, 0, 1.2, 1.2, 0.9, CONCRETE)


def rubble():
    import random
    rnd = random.Random(7)
    for _ in range(14):
        s = rnd.uniform(0.6, 1.8)
        blob(rnd.uniform(-5, 5), rnd.uniform(-5, 5), s * 0.3, s, CONCRETE_D if rnd.random() < 0.6 else BRICK, 1, 0.5)
    for _ in range(4):
        box(rnd.uniform(-4, 4), rnd.uniform(-4, 4), 0.2, rnd.uniform(2, 5), 0.15, 0.15, METAL_D, rz=rnd.uniform(0, 3))


def excavator():
    box(0, 0, 0, 2.4, 3.6, 0.8, METAL_D)
    box(0, 0.3, 0.8, 2.2, 2.4, 1.0, STEEL_Y)
    box(-0.4, -0.6, 1.8, 1.0, 1.0, 1.0, GLASS)
    box(0.4, -2.4, 1.6, 0.4, 3.0, 0.4, STEEL_Y, rz=0.2)
    box(0.4, -3.8, 0.4, 0.8, 0.8, 0.8, METAL_D)


def crane_mast():
    H = 40.0
    for sx in (-0.9, 0.9):
        for sy in (-0.9, 0.9):
            box(sx, sy, 0, 0.18, 0.18, H, STEEL_Y)
    for z in range(0, int(H), 4):
        box(0, -0.9, z + 2, 1.8, 0.1, 0.1, STEEL_Y)
        box(0, 0.9, z + 2, 1.8, 0.1, 0.1, STEEL_Y)
        box(-0.9, 0, z, 0.1, 1.8, 0.1, STEEL_Y)
        box(0.9, 0, z, 0.1, 1.8, 0.1, STEEL_Y)
    box(0, 0, 0, 4.0, 4.0, 1.0, CONCRETE)
    box(1.4, 0, H - 2.0, 1.6, 1.6, 1.6, WHITE)


def crane_jib():
    box(12.0, 0, 0, 30.0, 1.2, 1.2, STEEL_Y)
    box(-7.0, 0, 0, 10.0, 1.2, 1.0, STEEL_Y)
    box(-10.0, 0, -0.8, 3.0, 2.0, 2.0, CONCRETE)
    box(0, 0, 1.2, 0.6, 0.6, 5.0, STEEL_Y)
    box(16.0, 0, -0.4, 1.0, 1.4, 0.4, METAL_D)
    box(16.0, 0, -12.0, 0.05, 0.05, 11.6, METAL_D)
    box(16.0, 0, -13.0, 2.4, 0.5, 0.5, METAL_D)


# =============================================================================
# NATURE, PEOPLE, VEHICLES, TRANSPORT
# =============================================================================
def tree_round():
    cyl(0, 0, 0, 0.22, 2.8, BARK, 6)
    blob(0, 0, 4.2, 2.4, LEAF, 1, 0.9)
    blob(0.9, 0.5, 5.2, 1.5, LEAF, 1)


def tree_cone():
    cyl(0, 0, 0, 0.2, 1.6, BARK, 6)
    cone(0, 0, 1.4, 2.0, 0.1, 7.5, LEAF_D, 8)


def tree_poplar():
    cyl(0, 0, 0, 0.18, 2.0, BARK, 6)
    blob(0, 0, 6.0, 1.4, LEAF, 1, 3.0)


def worker():
    _agent_worker(HIVIS, STEEL_Y, METAL_D)


def _agent_worker(jacket, helmet, pants, visor=None):
    # Articulated grounded body (feet planted firmly on deck; right hammer arm animates separately from shoulder joint!)
    cyl(-0.12, 0, 0, 0.09, 0.82, pants, 6)
    cyl(0.12, 0, 0, 0.09, 0.82, pants, 6)
    # Torso jacket
    box(0, 0, 0.82, 0.46, 0.26, 0.64, jacket)
    # Left stabilizing arm resting forward
    box(-0.30, -0.14, 1.06, 0.13, 0.38, 0.13, jacket)
    # Right shoulder cap socket
    sphere(0.28, 0, 1.32, 0.09, jacket, 8, 6)
    # Head & hardhat
    sphere(0, 0, 1.66, 0.16, SKIN, 8, 6)
    sphere(0, 0, 1.76, 0.19, helmet, 8, 5, 0.65)
    box(0, -0.14, 1.72, 0.28, 0.16, 0.04, helmet)
    if visor:
        box(0, -0.16, 1.67, 0.22, 0.06, 0.07, visor)


def _hammer_arm(jacket):
    # Origin (0,0,0) IS the right shoulder joint! Arm extends forward (-Y = Three.js +Z) gripping steel hammer.
    # Because export_obj grounds objects unless centered/raw, keep arm geometry above z=0?
    # Note: arche() shifts min_z to 0! So instead, place shoulder joint cleanly at z=0 with arm angled forward-upward!
    box(0, -0.22, 0.0, 0.13, 0.46, 0.13, jacket)
    cyl(0, -0.44, 0.04, 0.036, 0.48, WOOD, 6)
    box(0, -0.46, 0.50, 0.11, 0.28, 0.12, METAL)


def arm_claude():
    _hammer_arm(AGENT_CLAUDE)


def arm_gemini():
    _hammer_arm(AGENT_GEMINI)


def arm_codex():
    _hammer_arm(AGENT_CODEX)


def arm_generic():
    _hammer_arm(HIVIS)


def boss_owner():
    # Human Project Owner / Boss: tailored navy suit, white shirt, red tie, white VIP hardhat & glowing blueprint tablet!
    cyl(-0.12, 0, 0, 0.09, 0.86, SUIT_NAVY, 6)
    cyl(0.12, 0, 0, 0.09, 0.86, SUIT_NAVY, 6)
    box(0, 0, 0.86, 0.48, 0.26, 0.68, SUIT_NAVY)
    box(0, -0.13, 1.02, 0.16, 0.03, 0.46, WHITE)
    box(0, -0.15, 1.06, 0.06, 0.03, 0.38, RED)
    # Arms holding blueprint/tablet out in front
    box(-0.28, -0.18, 1.14, 0.12, 0.34, 0.12, SUIT_NAVY)
    box(0.28, -0.18, 1.14, 0.12, 0.34, 0.12, SUIT_NAVY)
    box(0, -0.36, 1.18, 0.42, 0.26, 0.04, SIGN)
    # Head & crisp white VIP boss helmet
    sphere(0, 0, 1.72, 0.16, SKIN, 8, 6)
    sphere(0, 0, 1.82, 0.19, WHITE, 8, 5, 0.65)
    box(0, -0.14, 1.78, 0.28, 0.16, 0.04, WHITE)


def agent_claude():
    _agent_worker(AGENT_CLAUDE, HOARD_W, METAL_D)


def agent_gemini():
    _agent_worker(AGENT_GEMINI, WHITE, SUIT_NAVY, visor=SIGN)


def agent_codex():
    _agent_worker(AGENT_CODEX, METAL_D, METAL_D, visor=LIGHT)


def metro_car():
    L = 16.0
    box(0, 0, 0.4, 3.0, L, 3.1, WHITE)
    box(0, 0, 1.1, 3.08, L - 0.2, 0.55, METRO_P)
    box(0, 0, 2.15, 3.06, L - 0.8, 0.85, TRAIN_WIN)
    box(0, -L / 2 - 0.05, 1.2, 2.2, 0.1, 0.35, METRO_L)
    box(0, L / 2 + 0.05, 1.2, 2.2, 0.1, 0.35, METRO_L)
    for sy in (-L / 2 + 2.5, L / 2 - 2.5):
        box(0, sy, 0, 2.5, 2.6, 0.45, METAL_D)


def car():
    box(0, 0, 0.3, 1.8, 4.3, 0.75, WHITE)
    box(0, 0.25, 1.05, 1.6, 2.2, 0.55, TRAIN_WIN)
    for sx in (-0.85, 0.85):
        for sy in (-1.35, 1.35):
            cyl(sx, sy, 0.0, 0.34, 0.25, METAL_D, 10, ry=math.pi / 2)
    box(0, -2.16, 0.65, 1.4, 0.05, 0.15, LIGHT)


def truck():
    box(0, -6.5, 0.6, 2.5, 2.6, 2.6, STEEL_O)
    box(0, -7.6, 1.8, 2.3, 0.1, 1.0, TRAIN_WIN)
    box(0, 1.6, 1.2, 2.5, 13.0, 2.8, WHITE)
    for sy in (-6.5, -4.0, 4.0, 6.5):
        for sx in (-1.05, 1.05):
            cyl(sx, sy, 0.0, 0.5, 0.35, METAL_D, 10, ry=math.pi / 2)


def hsr_car(head):
    L = 25.0
    if head:
        box(0, 2.5, 0.6, 3.2, L - 5.0, 3.4, TRAIN_W)
        nose = lathe(0, 0, 0, [(0.01, -5.0), (0.9, -4.2), (1.5, -2.6), (1.7, 0.0)], TRAIN_W, 16)
        nose.rotation_euler = (-math.pi / 2, 0, 0)
        nose.location = (0, -7.5, 2.3)
    else:
        box(0, 0, 0.6, 3.2, L, 3.4, TRAIN_W)
    box(0, 0 if not head else 2.5, 2.4, 3.25, (L if not head else L - 5.0) - 0.4, 0.8, TRAIN_WIN)
    box(0, 0 if not head else 2.5, 1.2, 3.26, (L if not head else L - 5.0) - 0.2, 0.25, TRAIN_B)
    box(0, 0, 4.0, 0.4, 2.0, 0.6, METAL_D)
    for sy in (-L / 2 + 3.0, L / 2 - 3.0):
        box(0, sy, 0, 2.6, 3.2, 0.6, METAL_D)


def viaduct_pier():
    box(0, 0, 0, 2.2, 3.0, 1.0, CONCRETE)  # JS scales Y to the deck height
    box(0, 0, 0.92, 6.0, 3.4, 0.08, CONCRETE)


def catenary_mast():
    box(0, 0, 0, 0.3, 0.3, 7.0, METAL)
    box(1.6, 0, 6.6, 3.4, 0.15, 0.15, METAL)


def airplane():
    body = lathe(0, 0, 0, [(0.01, -20.0), (1.4, -17.0), (2.0, -13.0), (2.0, 13.0), (1.2, 17.0), (0.2, 19.5)], WHITE, 16)
    body.rotation_euler = (-math.pi / 2, 0, 0)  # nose toward -Y (three.js +Z)
    for side in (-1, 1):
        box(side * 9.0, 1.0, -0.8, 16.0, 4.5, 0.35, WHITE, rz=side * 0.25)
        cyl(side * 6.0, -1.0, -1.8, 1.0, 3.6, METAL, 12, rx=math.pi / 2)
        box(side * 3.6, 16.5, 0.2, 6.0, 2.4, 0.25, WHITE, rz=side * 0.2)
    box(0, 17.0, 0.5, 0.3, 4.0, 6.0, TRAIN_B)
    box(0, -10.0, 0.6, 3.6, 18.0, 0.4, TRAIN_WIN)


def terminal():
    box(0, 0, 0, 60.0, 24.0, 12.0, GLASS)
    box(0, 0, 12.0, 64.0, 28.0, 1.0, METAL)
    box(34.0, 6.0, 0, 6.0, 6.0, 36.0, CONCRETE)
    box(34.0, 6.0, 36.0, 9.0, 9.0, 4.0, GLASS)
    box(34.0, 6.0, 40.0, 9.4, 9.4, 0.6, METAL_D)
    for x in (-20.0, 0.0, 20.0):
        box(x, -16.0, 4.0, 4.0, 10.0, 3.0, METAL)


def metro_entrance():
    # Prominent glass-arch Metro Station pavilion + tall glowing purple M beacon pylon
    box(0, 0, 0, 14.0, 9.0, 0.35, CONCRETE)
    box(0, 0.4, 0.35, 11.0, 6.2, 0.25, METAL_D)  # stair descent pit
    box(0, 0.4, 0.35, 11.6, 6.8, 4.4, GLASS)
    box(0, 0.4, 4.75, 13.0, 8.2, 0.5, METAL_D)
    box(0, 0.4, 5.25, 13.2, 8.4, 0.45, METRO_P)
    box(0, -3.7, 4.95, 6.0, 0.35, 1.1, METRO_L)
    # Tall illuminated metro station totem pylon (14m high so immediately recognizable!)
    box(6.2, -3.2, 0, 1.2, 1.2, 12.5, METAL_D)
    box(6.2, -3.2, 12.5, 2.4, 1.5, 2.4, METRO_L)


def street_lamp():
    cyl(0, 0, 0, 0.1, 8.0, METAL_D, 8)
    box(0.8, 0, 7.9, 1.8, 0.25, 0.2, METAL_D)
    box(1.5, 0, 7.75, 0.6, 0.35, 0.15, LIGHT)


# =============================================================================
BUILDINGS = {
    "res": {"s": [lambda: res_house(PLASTER), res_townhouse, res_small_apt], "m": [res_slab, res_lshape], "l": [res_tower, res_courtyard], "xl": [res_twin]},
    "com": {"s": [com_corner, com_cafe_row, com_mixed], "m": [com_strip, com_dept], "l": [com_mall, com_hotel], "xl": [com_mega]},
    "off": {"s": [off_small, off_slim, off_setback], "m": [off_mid, off_stepped], "l": [off_tower, off_twin], "xl": [off_sky]},
    "ind": {"s": [ind_workshop, ind_factory_s, ind_shed_silo], "m": [ind_factory, ind_warehouse], "l": [ind_plant, ind_steel], "xl": [ind_refinery]},
    "utl": {"s": [utl_substation, utl_watertower, utl_telecom], "m": [utl_basins, utl_datacenter], "l": [utl_watertreat, utl_gasplant], "xl": [utl_powerplant]},
    "civ": {"s": [civ_library, civ_clinic, civ_hall], "m": [civ_school, civ_museum], "l": [civ_university, civ_hospital], "xl": [civ_center]},
    "log": {"s": [log_containers, log_depot, log_parcel], "m": [log_warehouse, log_cold], "l": [log_dc, log_terminal], "xl": [log_park]},
    "tmp": {"s": [tmp_containers, tmp_cabins, tmp_sheds], "m": [lambda: tmp_camp(1.0), lambda: tmp_camp(1.0)], "l": [lambda: tmp_camp(1.6)], "xl": [lambda: tmp_camp(2.2)]},
}

for zone, tiers in BUILDINGS.items():
    for tier, fns in tiers.items():
        for i, fn in enumerate(fns):
            arche(f"{zone}_{tier}_{i}", fn)

for tier in ("s", "m", "l", "xl"):
    arche(f"con_{tier}", construction_frame, tier)
    arche(f"fence_{tier}", fence, tier)
    arche(f"stakes_{tier}", stakes, tier)

for name, fn, smooth in (
    ("halt_sign", halt_sign, False), ("pile", pile, False), ("rubble", rubble, False), ("excavator", excavator, False),
    ("crane_mast", crane_mast, False), ("crane_jib", crane_jib, False),
    ("tree_round", tree_round, True), ("tree_cone", tree_cone, True), ("tree_poplar", tree_poplar, True),
    ("worker", worker, True), ("boss_owner", boss_owner, True),
    ("agent_claude", agent_claude, True), ("agent_gemini", agent_gemini, True), ("agent_codex", agent_codex, True),
    ("arm_claude", arm_claude, True), ("arm_gemini", arm_gemini, True), ("arm_codex", arm_codex, True), ("arm_generic", arm_generic, True),
    ("car", car, False), ("truck", truck, False), ("metro_car", metro_car, False),
    ("hsr_head", lambda: hsr_car(True), True), ("hsr_mid", lambda: hsr_car(False), False),
    ("viaduct_pier", viaduct_pier, False), ("catenary_mast", catenary_mast, False),
    ("airplane", airplane, True), ("terminal", terminal, False), ("metro_entrance", metro_entrance, False),
    ("street_lamp", street_lamp, False),
):
    arche(name, fn, smooth=smooth)

bpy.ops.object.select_all(action="DESELECT")
for o in KIT:
    o.select_set(True)
bpy.ops.export_scene.gltf(filepath=OUT, export_format="GLB", use_selection=True, export_yup=True,
                          export_materials="EXPORT", export_normals=True, export_texcoords=False)

total = 0
for o in KIT:
    o.data.calc_loop_triangles()
    total += len(o.data.loop_triangles)
print(f"[CITY KIT] archetypes={len(KIT)} materials={len(MATS)} tris={total} size={os.path.getsize(OUT) // 1024}KB")
for o in KIT:
    print(f"  {o.name}: {len(o.data.loop_triangles)} tris")
