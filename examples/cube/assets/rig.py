"""Rebuild the original courier demo GLB with Python 3, no dependencies."""

from math import cos, sin, pi
from glb import accessor, bone, save, view, accessors

root = bone("Hips", 0, 0.85)
body = bone("Chest", 0, 0.16, root)
head = bone("Head", 0, 0.46, body)
pos, normals, colors, joints, weights, indices = [], [], [], [], [], []
face = []
ink, milk, gold, teal = (
    (0.021, 0.036, 0.065),
    (0.9, 0.93, 0.95),
    (1, 0.37, 0.042),
    (0.02, 0.56, 0.55),
)


def part(j, color, x, y, z, a, b, c, tag="", mix=None):
    start = len(pos)
    rings, sides = (24, 40) if a > 0.4 else (10, 16)
    for k in range(rings + 1):
        t = pi * k / rings
        for h in range(sides):
            u = 2 * pi * h / sides
            dx, dy, dz = sin(t) * cos(u), cos(t), sin(t) * sin(u)
            if tag:
                face.append((len(pos), tag, dx, dy, dz))
            pos.append((x + a * dx, y + b * dy, z + c * dz))
            v = (dx / a, dy / b, dz / c)
            normals.append(tuple(q / sum(r * r for r in v) ** 0.5 for q in v))
            colors.append(color)
            joints.append((j, root, head, 3) if mix else (j, 0, 0, 0))
            weights.append(mix or (1, 0, 0, 0))
            if k:
                i = start + k * sides + h
                n = start + k * sides + (h + 1) % sides
                indices.extend(
                    [(i - sides,), (n - sides,), (i,), (i,), (n - sides,), (n,)]
                )


part(root, ink, 0, 0.88, 0, 0.28, 0.19, 0.2)
part(body, gold, 0, 1.19, 0, 0.315, 0.35, 0.23, mix=(0.84, 0.12, 0.03, 0.01))
part(body, ink, 0, 1.43, 0, 0.3, 0.105, 0.25)
part(body, teal, 0, 1.21, -0.21, 0.35, 0.31, 0.135)
part(body, milk, 0, 1.21, 0.217, 0.106, 0.106, 0.022)
part(body, teal, 0, 1.21, 0.237, 0.07, 0.07, 0.013)
part(head, milk, 0, 1.83, 0, 0.49, 0.445, 0.412)
part(head, ink, 0, 1.81, 0.205, 0.427, 0.347, 0.259)
part(head, teal, 0, 1.692, 0.453, 0.104, 0.014, 0.013, "mouth")
arms, legs = [], []
for s in (-1, 1):
    arm = bone("Shoulder" + str(s), s * 0.35, 0.34, body)
    elbow = bone("Elbow" + str(s), 0, -0.31, arm)
    leg = bone("Thigh" + str(s), s * 0.155, 0, root)
    knee = bone("Knee" + str(s), 0, -0.36, leg)
    arms.append((arm, elbow))
    legs.append((leg, knee))
    part(arm, gold, s * 0.35, 1.22, 0, 0.126, 0.228, 0.14)
    part(elbow, ink, s * 0.35, 1.045, 0, 0.103, 0.119, 0.11)
    part(elbow, milk, s * 0.35, 0.902, 0, 0.125, 0.17, 0.13)
    part(elbow, teal, s * 0.35, 0.798, 0, 0.125, 0.053, 0.13)
    part(elbow, ink, s * 0.35, 0.695, 0, 0.113, 0.123, 0.116)
    part(leg, milk, s * 0.155, 0.692, 0, 0.138, 0.236, 0.156)
    part(knee, ink, s * 0.155, 0.49, 0, 0.127, 0.133, 0.134)
    part(knee, gold, s * 0.155, 0.323, 0, 0.141, 0.18, 0.158)
    part(knee, ink, s * 0.155, 0.129, 0.046, 0.154, 0.126, 0.221)
    part(head, gold, s * 0.46, 1.83, 0, 0.092, 0.186, 0.19)
    part(head, teal, s * 0.162, 1.843, 0.448, 0.044, 0.079, 0.022, "eye")
    part(head, milk, s * 0.163, 1.974, 0.412, 0.076, 0.013, 0.021, "brow")

# Local facial controls: asymmetric smile, aperture, gaze, brows and lip contours.
targets, names = [], []
for tag, modes in [
    ("eye", ["blink", "wide", "up", "down", "in", "out", "tilt", "squint"]),
    ("brow", ["raise", "lower", "innerUp", "outerUp", "pinch", "spread"]),
    (
        "mouth",
        [
            "smile",
            "frown",
            "open",
            "stretch",
            "purse",
            "upperUp",
            "lowerDown",
            "dimple",
            "press",
            "roll",
            "lift",
            "drop",
        ],
    ),
]:
    for mode in modes:
        for s in (-1, 1):
            ids, delta = [], []
            for i, region, x, y, z in face:
                if region != tag or pos[i][0] * s <= 0:
                    continue
                a = abs(x) if tag == "mouth" else 1
                d = dict(
                    blink=(0, -0.073 * y),
                    wide=(0, 0.034 * y),
                    up=(0, 0.037),
                    down=(0, -0.037),
                    **{"in": (-s * 0.039, 0)},
                    out=(s * 0.041, 0),
                    tilt=(0, 0.024 * x * s),
                    squint=(0, 0.052 * max(-y, 0)),
                    **{"raise": (0, 0.044)},
                    lower=(0, -0.04),
                    innerUp=(0, 0.026 * (1 - x * s)),
                    outerUp=(0, 0.026 * (1 + x * s)),
                    pinch=(-s * 0.033, 0),
                    spread=(s * 0.037, 0),
                    smile=(0, 0.065 * a * a),
                    frown=(0, -0.048 * a * a),
                    open=(0, 0.04 * y),
                    stretch=(0.044 * x, 0),
                    purse=(-0.048 * x, 0),
                    upperUp=(0, 0.04 * max(y, 0)),
                    lowerDown=(0, 0.04 * min(y, 0)),
                    dimple=(0.02 * x, 0.033 * a),
                    press=(0, -0.009 * y),
                    roll=(0.015 * y * a, 0),
                    lift=(0, 0.03 * a),
                    drop=(0, -0.03 * a)
                )[mode]
                ids.append((i,))
                delta.append((*d, 0))
            names.append(
                tag + mode[0].upper() + mode[1:] + ("Left" if s > 0 else "Right")
            )
            sparse = dict(
                count=len(ids),
                indices=dict(bufferView=view(ids, "H"), componentType=5123),
                values=dict(bufferView=view(delta, "f")),
            )
            targets.append(dict(POSITION=len(accessors)))
            accessors.append(
                dict(
                    componentType=5126,
                    count=len(pos),
                    type="VEC3",
                    sparse=sparse,
                    min=list(map(min, zip(*delta, (0, 0, 0)))),
                    max=list(map(max, zip(*delta, (0, 0, 0)))),
                )
            )

attrs = dict(
    POSITION=accessor(
        pos, "VEC3", min=list(map(min, zip(*pos))), max=list(map(max, zip(*pos)))
    ),
    NORMAL=accessor(normals, "VEC3"),
    COLOR_0=accessor(colors, "VEC3"),
    JOINTS_0=accessor(joints, "VEC4", "H"),
    WEIGHTS_0=accessor(weights, "VEC4"),
)
mesh = dict(
    primitives=[
        dict(
            attributes=attrs, indices=accessor(indices, "SCALAR", "H"), targets=targets
        )
    ],
    extras=dict(targetNames=names),
)
animations = []
for walk in (False, True):
    channels, samplers = [], []
    duration = 1.12 if walk else 3.2
    times = accessor(
        [(duration * i / 32,) for i in range(33)], "SCALAR", min=[0], max=[duration]
    )

    def track(j, axis, angle):
        rows = []
        for i in range(33):
            t = angle(pi * i / 16) / 2
            q = [0, 0, 0, cos(t)]
            q[axis] = sin(t)
            rows.append(q)
        channels.append(
            dict(sampler=len(samplers), target=dict(node=j, path="rotation"))
        )
        samplers.append(dict(input=times, output=accessor(rows, "VEC4")))

    track(head, 1, lambda t: 0.18 * sin(t))
    track(body, 2, lambda t: 0.047 * sin(t))
    for s, (arm, elbow), (leg, knee) in zip((-1, 1), arms, legs):
        track(
            arm,
            0 if walk else 2,
            lambda t: s * 0.61 * sin(t) if walk else s * (0.2 + 0.06 * cos(t)),
        )
        track(elbow, 0, lambda t: -0.32 - 0.16 * sin(t))
        track(leg, 0, lambda t: -s * 0.55 * sin(t) - 0.12 if walk else 0)
        track(knee, 0, lambda t: 0.66 * max(0, s * cos(t)) if walk else 0)
    animations.append(
        dict(name="Walk" if walk else "Idle", channels=channels, samplers=samplers)
    )
save("courier.glb", mesh, animations)
