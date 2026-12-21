"""Generate the original Iris material study. Run with Python 3."""

from math import sin, cos, pi, sqrt, exp
from glb import accessor, bone, save

body = bone("Torso", 0, 0)
head = bone("Neck", 0, 0.85, body)
points = []
normals = []
materials = []
colors = []
uv = []
joints = []
indices = []
skin = (0.65, 0.31, 0.19)
hair = (0.16, 0.037, 0.014)
gold = (0.95, 0.52, 0.13)
teal = (0.012, 0.12, 0.14)


def sub(a, b):
    return [x - y for x, y in zip(a, b)]


def cross(a, b):
    return [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]


def unit(v):
    l = sqrt(sum(x * x for x in v))
    return tuple(x / l for x in v) if l > 1e-10 else (0, 1, 0)


def grid(w, h, fn, color, mat=0, j=head, tex=lambda u, v: (u, v)):
    start = len(points)
    for y in range(h + 1):
        v = y / h
        for x in range(w + 1):
            u = x / w
            p = fn(u, v)
            du = sub(fn(u + 0.0001, v), fn(u - 0.0001, v))
            dv = sub(fn(u, v + 0.0001), fn(u, v - 0.0001))
            points.append(p)
            normals.append(unit(cross(du, dv)))
            colors.append(color(*p) if callable(color) else color)
            uv.append(tex(u, v))
            materials.append((mat, 0))
            joints.append((j, 0, 0, 0))
            if x and y:
                i = len(points) - 1
                indices.extend(
                    [(i - w - 2,), (i - w - 1,), (i,), (i - w - 2,), (i,), (i - 1,)]
                )


def oval(x, y, z, a, b, c, col, mat=0, j=head):
    grid(
        20 if a < 0.2 else 32,
        12 if a < 0.2 else 20,
        lambda u, v: (
            x + a * sin(2 * pi * u) * sin(pi * v),
            y - b * cos(pi * v),
            z + c * cos(2 * pi * u) * sin(pi * v),
        ),
        col,
        mat,
        j,
    )


def g(x, y, a, b):
    return exp(-((x / a) ** 2 + (y / b) ** 2))


def width(y):
    return 0.625 * (1 - 0.21 * max(0, 1.44 - y))


def sculpt(x, y):
    return (
        0.085 * g(x, y - 1.36, 0.083, 0.24)
        + 0.136 * g(x, y - 1.202, 0.091, 0.075)
        + 0.05 * g(abs(x) - 0.083, y - 1.171, 0.05, 0.044)
        - 0.05 * g(abs(x) - 0.25, y - 1.43, 0.18, 0.105)
        + 0.044 * g(abs(x) - 0.31, y - 1.225, 0.19, 0.14)
        + 0.05 * g(x, y - 1.008, 0.235, 0.105)
        + 0.068 * g(x, y - 0.795, 0.19, 0.095)
    )


def front(x, y):
    return 0.594 * sqrt(
        max(0, 1 - ((y - 1.44) / 0.78) ** 2 - (x / width(y)) ** 2)
    ) + sculpt(x, y)


def face(u, v):
    # Concentrate samples near the nose and mouth and coarsen the back.
    t = 2 * u - 1
    a = pi * (0.4 * t + 0.6 * t**5)
    v = (
        v
        + 0.082 * sin(2 * pi * (v - 0.39))
        - 0.082 * sin(-0.78 * pi) * cos(pi * v) ** 4
    )
    y = 1.44 - 0.78 * cos(pi * v)
    x = width(y) * sin(a) * sin(pi * v)
    return x, y, 0.594 * cos(a) * sin(pi * v) + max(0, cos(a)) ** 2 * sculpt(x, y)


def blush(x, y, z):
    b = g(abs(x) - 0.327, y - 1.237, 0.15, 0.108) + 0.55 * g(x, y - 1.19, 0.1, 0.09)
    shade = 1 - 0.34 * g(abs(x) - 0.25, y - 1.49, 0.19, 0.105)
    shade *= 1 - 0.88 * g(abs(x) - 0.064, y - 1.154, 0.026, 0.013)
    shade *= 1 - 0.25 * g(x, y - 1.91, 0.54, 0.12)
    return (0.68 * shade, (0.33 - 0.13 * b) * shade, (0.204 - 0.06 * b) * shade)


grid(108, 86, face, blush, 1)
oval(
    0,
    0.58,
    -0.08,
    0.286,
    0.59,
    0.284,
    lambda x, y, z: tuple(
        c * (0.92 - 0.56 * g(x, y - 0.762, 0.32, 0.175)) for c in skin
    ),
    1,
    body,
)
oval(0, -0.126, -0.11, 1.02, 0.568, 0.5, teal, 0, body)
for y, r, col in [(0.36, 0.36, teal), (0.514, 0.362, gold), (0.484, 0.362, gold)]:
    grid(
        64,
        4,
        lambda u, v: (
            r * sin(2 * pi * u),
            y + (v - 0.5) * (0.31 if col == teal else 0.012),
            r * cos(2 * pi * u) - 0.055,
        ),
        col,
        0,
        body,
    )
grid(
    64,
    2,
    lambda u, v: (
        (0.36 - 0.14 * v) * sin(2 * pi * u),
        0.513,
        (0.36 - 0.14 * v) * cos(2 * pi * u) - 0.055,
    ),
    (0.008, 0.033, 0.046),
    0,
    body,
)
oval(0, 0.32, 0.318, 0.072, 0.093, 0.04, gold, 0, body)
oval(0, 0.32, 0.346, 0.052, 0.068, 0.026, (0.016, 0.45, 0.39), 0, body)


def eye(u, v, s):
    t = 2 * u - 1
    x = s * 0.248 + 0.167 * t
    y = 1.424 + 0.021 * s * t + (v - 0.43) * 0.132 * (1 - t * t)
    return x, y, front(x, y) + 0.016 + 0.044 * (1 - t * t) * (0.8 + 0.2 * sin(v * pi))


for s in (-1, 1):
    oval(s * 0.588, 1.24, 0, 0.112, 0.176, 0.09, skin, 1)
    oval(s * 0.603, 1.09, 0.202, 0.039, 0.039, 0.038, gold)
    oval(s * 0.603, 0.96, 0.202, 0.032, 0.103, 0.032, (0.02, 0.47, 0.46))

    grid(
        40,
        12,
        lambda u, v: eye(u, v, s),
        (0.93, 0.87, 0.76),
        2,
        tex=lambda u, v: (
            (eye(u, v, s)[0] - s * 0.24) / 0.084,
            (eye(u, v, s)[1] - 1.44) / 0.084,
        ),
    )

    def lid(u, v, upper):
        x, y, z = eye(u, upper, s)
        return (
            x,
            y + (1 if upper else -1) * v * (0.007 + 0.017 * sin(pi * u)),
            z + 0.002 - 0.029 * v,
        )

    for top in [0, 1]:
        grid(40, 4, lambda u, v: lid(u, v if top else 1 - v, top), skin, 1)
    grid(
        40,
        3,
        lambda u, v: tuple(
            q + d for q, d in zip(lid(u, v * 0.43, 1), (0, -0.006, 0.008))
        ),
        (0.036, 0.009, 0.007),
    )

    def brow(u, v):
        t = u if s > 0 else 1 - u
        x = s * (0.094 + 0.344 * t + 0.011 * v)
        y = (
            1.585
            + 0.061 * sin(t * pi)
            - 0.017 * t
            + ((0.044 - 0.036 * t) * min(1, 0.35 + t * 12)) * v
        )
        return x, y, front(x, y) + 0.012

    grid(32, 3, brow, (0.082, 0.018, 0.008))


def lip(u, v):
    x = (u - 0.5) * 0.39
    d = sin(pi * u)
    y = (
        0.994
        + 0.037 * (2 * u - 1) ** 2
        + (0.054 * v if v < 0 else (0.037 + 0.018 * sin(2 * u * pi) ** 2) * v) * d
    )
    return x, y, front(x, y) + 0.012 + 0.026 * d * cos(v * 1.5)


grid(48, 8, lambda u, v: lip(u, v - 1), (0.59, 0.106, 0.096), 1)
grid(48, 8, lip, (0.409, 0.055, 0.049), 1)
grid(
    48,
    2,
    lambda u, v: tuple(q + d for q, d in zip(lip(u, (v - 0.5) * 0.14), (0, 0, 0.003))),
    (0.124, 0.018, 0.015),
)
# Swept copper bob and tapered locks. V follows the strand direction.
oval(0, 1.382, -0.343, 0.772, 0.951, 0.574, hair, 3)
for i in range(36):
    a = (i - 17.5) * 2 * pi / 36

    def lock(u, v):
        t = 1 - v
        angle = a + 0.107 * sin(t * pi) + 0.035 * sin(8 * t + i)
        end = (
            1.02 + 0.17 * sin(2 * a) + 0.07 * cos(5 * a)
            if abs(a) < 0.97
            else 2.37 + 0.17 * sin(i * 4)
        )
        phi = t * end
        spread = sin(min(phi, 1.65))
        r = 0.708 * spread + 0.055 * sin(t * pi)
        w = (0.047 + 0.073 * spread) * (1 - t**9)
        b = 2 * pi * u
        return (
            (r + w * 0.62 * cos(b)) * sin(angle) + w * sin(b) * cos(angle),
            1.43 + 0.899 * cos(phi) + 0.06 * cos(b) * sin(t * pi),
            (r + w * 0.62 * cos(b)) * cos(angle) - w * sin(b) * sin(angle) - 0.065,
        )

    grid(
        8 if abs(a) > 1.8 else 14,
        12 if abs(a) > 1.8 else 32,
        lock,
        tuple(c * (1 + 0.27 * sin(i * 9)) for c in hair),
        3,
    )
attrs = dict(
    POSITION=accessor(
        points,
        "VEC3",
        min=list(map(min, zip(*points))),
        max=list(map(max, zip(*points))),
    ),
    NORMAL=accessor(normals, "VEC3"),
    COLOR_0=accessor(colors, "VEC3"),
    TEXCOORD_0=accessor(uv, "VEC2"),
    TEXCOORD_1=accessor(materials, "VEC2"),
    JOINTS_0=accessor(joints, "VEC4", "H"),
    WEIGHTS_0=accessor([(1, 0, 0, 0)] * len(points), "VEC4"),
)
mesh = dict(
    primitives=[dict(attributes=attrs, indices=accessor(indices, "SCALAR", "H"))]
)
times = accessor([(i / 8,) for i in range(49)], "SCALAR", min=[0], max=[6])
keys = [0.089 * sin(i * pi / 24) for i in range(49)]
rot = accessor([(0, sin(t), 0, cos(t)) for t in keys], "VEC4")
save(
    "iris.glb",
    mesh,
    [
        dict(
            channels=[dict(sampler=0, target=dict(node=head, path="rotation"))],
            samplers=[dict(input=times, output=rot)],
        )
    ],
)
