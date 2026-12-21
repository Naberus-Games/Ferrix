import json
from pathlib import Path
from struct import pack

data, views, accessors = bytearray(), [], []


def view(rows, fmt):
    data.extend(bytes(-len(data) % 4))
    start = len(data)
    for row in rows:
        data.extend(pack("<" + fmt * len(row), *row))
    views.append(dict(buffer=0, byteOffset=start, byteLength=len(data) - start))
    return len(views) - 1


def accessor(rows, kind, fmt="f", **extra):
    accessors.append(
        dict(
            bufferView=view(rows, fmt),
            count=len(rows),
            type=kind,
            componentType=dict(f=5126, H=5123)[fmt],
            **extra
        )
    )
    return len(accessors) - 1


nodes, inverse = [], []


def bone(name, x, y, parent=None):
    i = len(nodes)
    nodes.append(dict(name=name, translation=[x, y, 0]))
    if parent is not None:
        nodes[parent].setdefault("children", []).append(i)
        x -= inverse[parent][12]
        y -= inverse[parent][13]
    inverse.append([1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, -x, -y, 0, 1])
    return i


def save(name, mesh, animations):
    nodes.append(dict(mesh=0, skin=0))
    skin = dict(
        joints=list(range(len(inverse))), inverseBindMatrices=accessor(inverse, "MAT4")
    )
    doc = dict(
        asset=dict(version="2.0"),
        scene=0,
        scenes=[dict(nodes=[0, len(nodes) - 1])],
        nodes=nodes,
        animations=animations,
        skins=[skin],
        meshes=[mesh],
        accessors=accessors,
        bufferViews=views,
        buffers=[dict(byteLength=len(data))],
    )
    meta = json.dumps(doc, separators=(",", ":")).encode()
    meta += b" " * (-len(meta) % 4)
    data.extend(bytes(-len(data) % 4))
    Path(__file__).with_name(name).write_bytes(
        pack("<4sIII4s", b"glTF", 2, 28 + len(meta) + len(data), len(meta), b"JSON")
        + meta
        + pack("<I4s", len(data), b"BIN\0")
        + data
    )
