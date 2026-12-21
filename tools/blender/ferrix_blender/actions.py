"""Bounded authoring operations. Called exclusively from Blender's main thread."""

import json
from itertools import islice
import math
import uuid
from pathlib import Path
import bmesh
import bpy
from mathutils import Vector

TOOLS = {
    t["name"]: t["inputSchema"]
    for t in json.loads(
        Path(__file__).with_name("tools.json").read_text(encoding="utf-8")
    )
}


def validate(value, s):
    kind = s["type"]
    if kind == "object":
        if type(value) is not dict or set(value) != set(s["properties"]):
            raise ValueError("Unexpected or missing arguments")
        for k, v in value.items():
            validate(v, s["properties"][k])
    elif kind == "array":
        if type(value) is not list or not s["minItems"] <= len(value) <= s["maxItems"]:
            raise ValueError("Invalid array length")
        for v in value:
            validate(v, s["items"])
    elif kind == "string":
        if (
            not isinstance(value, str)
            or not value.strip()
            or len(value.encode()) > 60
            or any(ord(c) < 32 for c in value)
            or ("enum" in s and value not in s["enum"])
        ):
            raise ValueError("Invalid name or option")
    elif (
        type(value) not in ((int,) if kind == "integer" else (int, float))
        or not s["minimum"] <= value <= s["maximum"]
    ):
        raise ValueError("Invalid numeric range")


def summary(o):
    keys = o.data.shape_keys
    return dict(
        name=o.name,
        vertices=len(o.data.vertices),
        faces=len(o.data.polygons),
        modifiers=[m.name for m in o.modifiers],
        uv=[u.name for u in o.data.uv_layers],
        shapes=list(keys.key_blocks.keys())[:65] if keys else [],
    )


def geometry(o, offset):
    group = bpy.data.node_groups.new("Ferrix extrusion", "GeometryNodeTree")
    for direction in ["INPUT", "OUTPUT"]:
        group.interface.new_socket(
            name="Geometry", in_out=direction, socket_type="NodeSocketGeometry"
        )
    node = group.nodes.new("GeometryNodeExtrudeMesh")
    node.inputs["Offset Scale"].default_value = offset
    src = group.nodes.new("NodeGroupInput")
    dst = group.nodes.new("NodeGroupOutput")
    src.location.x = -260
    dst.location.x = 260
    group.links.new(src.outputs[0], node.inputs["Mesh"])
    group.links.new(node.outputs["Mesh"], dst.inputs[0])
    o.modifiers.new("Ferrix extrusion", "NODES").node_group = group


def uv(o, a):
    layers = o.data.uv_layers
    if "angle" in a:
        if len(layers) >= 8:
            raise ValueError("UV layer limit")
        layers.active = layers.new(name="Ferrix")
        bm = bmesh.new()
        try:
            bm.from_mesh(o.data)
            for edge in bm.edges:
                if edge.calc_face_angle(math.pi) >= math.radians(a["angle"]):
                    edge.seam = True
            bm.to_mesh(o.data)
        finally:
            bm.free()
    elif not layers.active:
        raise ValueError("Unwrap first")
    bpy.ops.object.mode_set(mode="EDIT")
    try:
        bpy.ops.mesh.select_all(action="SELECT")
        bpy.ops.uv.select_all(action="SELECT")
        result = (
            bpy.ops.uv.unwrap(method="ANGLE_BASED", margin=0.02)
            if "angle" in a
            else bpy.ops.uv.pack_islands(margin=a["margin"], margin_method="FRACTION")
        )
        if "FINISHED" not in result:
            raise ValueError("UV operation cancelled")
    finally:
        bpy.ops.object.mode_set(mode="OBJECT")


def bake(o, size):
    if not o.data.uv_layers.active:
        raise ValueError("Unwrap first")
    scene = bpy.context.scene
    old = scene.render.engine, scene.cycles.samples
    mat = bpy.data.materials.new("Ferrix bake")
    image = bpy.data.images.new("Ferrix AO", size, size)
    copy = o.copy()
    mesh = copy.data = o.data.copy()
    hidden = o.hide_render
    try:
        scene.collection.objects.link(copy)
        o.hide_render = True
        copy.hide_render = False
        mesh.materials.clear()
        mesh.materials.append(mat)
        mat.use_nodes = True
        nodes = mat.node_tree.nodes
        nodes.active = nodes.new("ShaderNodeTexImage")
        nodes.active.image = image
        image.colorspace_settings.name = "Non-Color"
        select(copy)
        scene.render.engine = "CYCLES"
        scene.cycles.samples = 4
        if "FINISHED" not in bpy.ops.object.bake(
            type="AO", margin=2, use_selected_to_active=False, save_mode="INTERNAL"
        ):
            raise ValueError("Bake cancelled")
        image.pack()
        image.use_fake_user = True
        return {"image": image.name, "size": size}
    except Exception:
        bpy.data.images.remove(image)
        raise
    finally:
        scene.render.engine, scene.cycles.samples = old
        o.hide_render = hidden
        bpy.data.objects.remove(copy, do_unlink=True)
        bpy.data.meshes.remove(mesh)
        bpy.data.materials.remove(mat)


def facs(o, a):
    keys = o.data.shape_keys
    key = keys.key_blocks.get(a["channel"]) if keys else None
    if key is None:
        group = o.vertex_groups.get(a["group"])
        if not group:
            raise ValueError("Paint a group first")
        if keys and (not keys.use_relative or len(keys.key_blocks) >= 65):
            raise ValueError("Expected fewer than 64 relative shapes")
        if not keys:
            o.shape_key_add(name="Basis", from_mix=False)
        key = o.shape_key_add(name=a["channel"], from_mix=False)
        delta = Vector(a["offset"])
        for v in o.data.vertices:
            for influence in v.groups:
                if influence.group == group.index:
                    key.data[v.index].co += delta * influence.weight
    key.value = a["value"]


def select(o):
    bpy.ops.object.select_all(action="DESELECT")
    o.select_set(True)
    bpy.context.view_layer.objects.active = o


def perform(key, a):
    if key == "scene":
        meshes = (o for o in bpy.context.visible_objects if o.type == "MESH")
        return [summary(o) for o in islice(meshes, 100)]
    if bpy.context.mode != "OBJECT":
        raise ValueError("Switch to Object Mode first")
    if key == "primitive":
        size = a["size"]
        loc = a["location"]
        if a["kind"] == "cube":
            bpy.ops.mesh.primitive_cube_add(size=size, location=loc)
        elif a["kind"] == "sphere":
            bpy.ops.mesh.primitive_uv_sphere_add(radius=size / 2, location=loc)
        else:
            bpy.ops.mesh.primitive_cylinder_add(
                radius=size / 2, depth=size, location=loc
            )
        o = bpy.context.object
        o.name = a["name"]
        return summary(o)
    if key == "mesh":
        if any(
            max(t) >= len(a["vertices"]) or len(set(t)) != 3 for t in a["triangles"]
        ):
            raise ValueError("Invalid triangle")
        mesh = bpy.data.meshes.new(a["name"])
        mesh.from_pydata(a["vertices"], [], a["triangles"])
        mesh.validate()
        o = bpy.data.objects.new(a["name"], mesh)
        bpy.context.collection.objects.link(o)
        return summary(o)
    o = bpy.context.view_layer.objects.get(a["object"])
    if not o or o.type != "MESH" or not o.visible_get() or o.library or o.data.library:
        raise ValueError("Expected a visible local mesh")
    if o.data.users > 1 and key in ("unwrap", "pack", "weights", "facs"):
        raise ValueError("Make the mesh single-user first")
    if o.hide_select:
        raise ValueError("Object is not selectable")
    select(o)
    if key == "transform":
        o.location = a["location"]
        o.rotation_mode = "XYZ"
        o.rotation_euler = a["rotation"]
        o.scale = a["scale"]
    elif key == "modifier":
        m = o.modifiers.new("Ferrix " + a["name"], a["kind"])
        if m.type == "BEVEL":
            m.width = a["amount"]
        else:
            m.thickness = a["amount"]
    elif key == "remove_modifier":
        m = o.modifiers.get(a["name"])
        if not m or not m.name.startswith("Ferrix "):
            raise ValueError("Expected Ferrix modifier")
        o.modifiers.remove(m)
    elif key == "geometry_nodes":
        geometry(o, a["offset"])
    elif key in ("unwrap", "pack"):
        uv(o, a)
    elif key == "bake":
        return bake(o, a["resolution"])
    elif key == "weights":
        if max(a["vertices"]) >= len(o.data.vertices):
            raise ValueError("Invalid vertex")
        group = o.vertex_groups.get(a["group"]) or o.vertex_groups.new(name=a["group"])
        group.add(a["vertices"], a["weight"], "REPLACE")
    elif key == "facs":
        facs(o, a)
    elif key == "export":
        if not bpy.data.filepath:
            raise ValueError("Save the blend file first")
        folder = Path(bpy.data.filepath).parent / ".ferrix_exports"
        if folder.is_symlink():
            raise ValueError("Expected local export folder")
        folder.mkdir(exist_ok=True)
        path = folder / (uuid.uuid4().hex + ".glb")
        rig = o.find_armature()
        if rig:
            rig.select_set(True)
        if "FINISHED" not in bpy.ops.export_scene.gltf(
            filepath=str(path),
            use_selection=True,
            export_format="GLB",
            export_apply=not rig and not o.data.shape_keys,
        ):
            raise ValueError("Export cancelled")
        return {"path": str(path)}
    else:
        raise ValueError("Unknown tool")
    return summary(o)


def call(name, args):
    if name not in TOOLS:
        raise ValueError("Unknown tool")
    validate(args, TOOLS[name])
    if name == "blender_scene":
        return perform("scene", args)
    selected = list(bpy.context.selected_objects)
    active = bpy.context.view_layer.objects.active
    try:
        result = perform(name[8:], args)
    finally:
        if bpy.context.mode == "OBJECT":
            bpy.ops.object.select_all(action="DESELECT")
            for o in selected:
                o.select_set(True)
            bpy.context.view_layer.objects.active = active
    if name != "blender_export" and bpy.ops.ed.undo_push.poll():
        bpy.ops.ed.undo_push(message=name)
    return result
