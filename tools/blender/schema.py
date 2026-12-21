"""Generate the shared tool schemas for Blender and the stdio server."""

import json
from pathlib import Path

tools = []


def tool(key, desc, **args):
    tools.append(
        dict(
            name="blender_" + key,
            description=desc,
            inputSchema=dict(
                type="object",
                properties=args,
                required=list(args),
                additionalProperties=False,
            ),
        )
    )


def num(a, b, t="number"):
    return dict(type=t, minimum=a, maximum=b)


def enum(*a):
    return dict(type="string", enum=a)


def arr(item, lo, hi):
    return dict(type="array", items=item, minItems=lo, maxItems=hi)


name = dict(type="string", minLength=1, maxLength=60)
vec = arr(num(-1000, 1000), 3, 3)
ints = num(0, 9999999, "integer")
tool("scene", "Inspect visible meshes, counts, modifiers and shape keys.")
tool(
    "primitive",
    "Add a greybox primitive at a Blender XYZ location.",
    name=name,
    kind=enum("cube", "sphere", "cylinder"),
    location=vec,
    size=num(0.001, 100),
)
tool(
    "mesh",
    "Create an indexed triangle mesh with zero-based indices and Blender XYZ coordinates.",
    name=name,
    vertices=arr(vec, 3, 4096),
    triangles=arr(arr(ints, 3, 3), 1, 8192),
)
tool(
    "transform",
    "Set local location, Euler rotation in radians and scale.",
    object=name,
    location=vec,
    rotation=vec,
    scale=arr(num(0.001, 100), 3, 3),
)
tool(
    "modifier",
    "Add a modifier with bevel width or solidify thickness in local units.",
    object=name,
    name=name,
    kind=enum("BEVEL", "SOLIDIFY"),
    amount=num(0.0001, 10),
)
tool(
    "remove_modifier",
    "Remove a Ferrix-prefixed modifier by full name.",
    object=name,
    name=name,
)
tool(
    "geometry_nodes",
    "Add a procedural face extrusion Geometry Nodes modifier with local offset.",
    object=name,
    offset=num(-10, 10),
)
tool(
    "unwrap",
    "Mark seams above an angle in degrees and unwrap to a new UV map.",
    object=name,
    angle=num(1, 179),
)
tool(
    "pack",
    "Pack islands on the active UV map with a fractional margin.",
    object=name,
    margin=num(0, 0.2),
)
tool(
    "bake",
    "Bake ambient occlusion with Cycles into a packed image. Requires active UVs. Blocks Blender during baking.",
    object=name,
    resolution=num(32, 1024, "integer"),
)
tool(
    "weights",
    "Assign vertices a weight in a named vertex group.",
    object=name,
    group=name,
    vertices=arr(ints, 1, 4096),
    weight=num(0, 1),
)
tool(
    "facs",
    "Create a facial action shape key from a painted group and XYZ displacement, or set influence on an existing key.",
    object=name,
    channel=enum(
        *[
            a + b
            for a in [
                "eyeBlink",
                "browDown",
                "browOuterUp",
                "mouthSmile",
                "mouthFrown",
                "cheekSquint",
            ]
            for b in ["Left", "Right"]
        ],
        "jawOpen",
        "browInnerUp",
        "mouthPucker"
    ),
    group=name,
    offset=vec,
    value=num(0, 1),
)
tool(
    "export",
    "Export one mesh and its armature to a new GLB under .ferrix_exports beside the saved blend file.",
    object=name,
)
Path(__file__).with_name("ferrix_blender").joinpath("tools.json").write_text(
    "[\n" + ",\n".join(json.dumps(t) for t in tools) + "\n]\n", encoding="utf-8"
)
