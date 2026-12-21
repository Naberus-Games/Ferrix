"""Run in a disposable headless Blender process. Never save the source file."""

import sys
import bpy

meshes = [o for o in bpy.context.scene.objects if o.type == "MESH" and o.visible_get()]
if len(meshes) != 1:
    raise ValueError("Ferrix expects exactly one visible mesh per source")
mesh = meshes[0]
armature = mesh.find_armature()
if armature is None:
    # Give rigid props a single identity joint for the skinned preview.
    bpy.ops.object.select_all(action="DESELECT")
    mesh.select_set(True)
    bpy.context.view_layer.objects.active = mesh
    bpy.ops.object.transform_apply(location=True, rotation=True, scale=True)
    bpy.ops.object.armature_add(location=(0, 0, 0))
    armature = bpy.context.object
    group = mesh.vertex_groups.new(name=armature.data.bones[0].name)
    group.add(range(len(mesh.data.vertices)), 1.0, "REPLACE")
    mesh.modifiers.new("Ferrix rigid skin", "ARMATURE").object = armature
    mesh.parent = armature

bpy.ops.object.select_all(action="DESELECT")
mesh.select_set(True)
armature.select_set(True)
result = bpy.ops.export_scene.gltf(
    filepath=sys.argv[sys.argv.index("--") + 1],
    export_format="GLB",
    use_selection=True,
    export_materials="NONE",
    export_active_vertex_color_when_no_material=True,
    export_skins=True,
    export_force_sampling=True,
    export_morph_animation=False,
    export_morph_normal=False,
    export_yup=True,
)
if "FINISHED" not in result:
    raise RuntimeError("GLB export cancelled")
