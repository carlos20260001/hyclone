#!/usr/bin/env python3
"""Build the HyClone application icon as SVG and HVIF from one description.

Run with ``python3 -I assets/icon/make_hvif.py`` from anywhere.  Standard
library only.

What it does:

1. Builds the icon from DESIGN below: styles, paths and shapes in the
   64 x 64 icon grid.  Every coordinate is snapped to a value the vector icon
   format stores exactly, and every gradient matrix to a value its 24-bit
   float stores exactly, so the SVG and the HVIF describe the same numbers.
2. Writes ``hyclone.hvif`` (the flat icon format: magic "ncif", styles,
   paths, shapes) and ``hyclone.svg``.
3. Decodes the HVIF with a separate reader that follows the system's
   FlatIconImporter step by step, and checks that it gives back the design.
4. Parses the SVG back (only the subset this script writes), renders both
   the SVG and the decoded HVIF to PNG at 16, 32, 64 and 256 px with a small
   anti-aliased scanline rasterizer, compares the two renders, and writes a
   preview sheet.

``--check`` regenerates everything in memory and fails if the files on disk
differ, without writing anything.  ``--dump`` prints the decoded
``hyclone.hvif`` as text; ``cpp-check/run.sh`` compares that with what the
icon library's own C++ importer reads.
"""

import math
import os
import re
import struct
import sys
import zlib

HERE = os.path.dirname(os.path.abspath(__file__))
SIZES = (16, 32, 64, 256)

# ---------------------------------------------------------------------------
# Format constants, from the icon library's FlatIconFormat.h.

STYLE_TYPE_SOLID_COLOR = 1
STYLE_TYPE_GRADIENT = 2
STYLE_TYPE_SOLID_COLOR_NO_ALPHA = 3
STYLE_TYPE_SOLID_GRAY = 4
STYLE_TYPE_SOLID_GRAY_NO_ALPHA = 5
SHAPE_TYPE_PATH_SOURCE = 10

GRADIENT_FLAG_TRANSFORM = 1 << 1
GRADIENT_FLAG_NO_ALPHA = 1 << 2
GRADIENT_FLAG_GRAYS = 1 << 4

PATH_FLAG_CLOSED = 1 << 1
PATH_FLAG_USES_COMMANDS = 1 << 2
PATH_FLAG_NO_CURVES = 1 << 3

PATH_COMMAND_H_LINE = 0
PATH_COMMAND_V_LINE = 1
PATH_COMMAND_LINE = 2
PATH_COMMAND_CURVE = 3

SHAPE_FLAG_TRANSFORM = 1 << 1
SHAPE_FLAG_HINTING = 1 << 2
SHAPE_FLAG_LOD_SCALE = 1 << 3
SHAPE_FLAG_HAS_TRANSFORMERS = 1 << 4
SHAPE_FLAG_TRANSLATION = 1 << 5

GRADIENT_LINEAR = 0
GRADIENT_CIRCULAR = 1

# 'ficn' as a 32-bit multi-character constant, stored little-endian.
FLAT_ICON_MAGIC = b"ncif"

# ---------------------------------------------------------------------------
# Number encodings (writer side).


def snap_coord(c):
    """Snap a coordinate to the nearest value write_coord stores exactly."""
    if -32 <= c <= 95 and abs(c - round(c)) < 1e-6:
        return float(round(c))
    return round((c + 128.0) * 102.0) / 102.0 - 128.0


def put_coord(out, c):
    """Encode a coordinate like write_coord (rounding, since c is snapped)."""
    if not -128.0 <= c <= 192.0:
        raise ValueError("coordinate out of range: %r" % c)
    if c == int(c) and -32 <= c <= 95:
        out.append(int(c) + 32)
    else:
        v = int(round((c + 128.0) * 102.0))
        if not 0 <= v < 32768:
            raise ValueError("coordinate out of range: %r" % c)
        v |= 0x8000
        out.append(v >> 8)
        out.append(v & 0xFF)


def float24_bits(value):
    """write_float_24: 1 sign bit, 6 exponent bits, 17 mantissa bits."""
    i = struct.unpack("<I", struct.pack("<f", value))[0]
    sign = (i & 0x80000000) >> 31
    exponent = ((i & 0x7F800000) >> 23) - 127
    mantissa = i & 0x007FFFFF
    if exponent >= 32 or exponent < -32:
        return 0
    return (sign << 23) | ((exponent + 32) << 17) | (mantissa >> 6)


def snap_float24(value):
    """The value a float24 round trip gives (the writer's own view)."""
    bits = float24_bits(value)
    if bits == 0:
        return 0.0
    sign = bits >> 23
    exponent = ((bits >> 17) & 0x3F) - 32
    mantissa = (bits & 0x1FFFF) / float(1 << 17)
    return (-1.0 if sign else 1.0) * (1.0 + mantissa) * 2.0 ** exponent


def put_float24(out, value):
    bits = float24_bits(value)
    out += bytes(((bits >> 16) & 0xFF, (bits >> 8) & 0xFF, bits & 0xFF))


# ---------------------------------------------------------------------------
# Geometry helpers for the design.


def _unit(dx, dy):
    n = math.hypot(dx, dy)
    return dx / n, dy / n


def inset_quad(corners, w):
    """Move every edge of a clockwise (y down) polygon inward by w."""
    n = len(corners)
    lines = []
    for i in range(n):
        (x0, y0), (x1, y1) = corners[i], corners[(i + 1) % n]
        ux, uy = _unit(x1 - x0, y1 - y0)
        nx, ny = -uy, ux  # inward normal for clockwise order, y down
        lines.append(((x0 + nx * w, y0 + ny * w), (ux, uy)))
    out = []
    for i in range(n):
        (p, d), (q, e) = lines[i - 1], lines[i]
        # p + s d = q + t e
        det = d[0] * -e[1] - d[1] * -e[0]
        s = ((q[0] - p[0]) * -e[1] - (q[1] - p[1]) * -e[0]) / det
        out.append((p[0] + s * d[0], p[1] + s * d[1]))
    return out


KAPPA = 0.5523


def rounded_path(corners, radii):
    """A closed path through corners, with a circular-ish arc of the given
    radius at each corner (0 keeps a sharp corner).  Returns control points
    (point, point_in, point_out) like the icon library's VectorPath."""
    n = len(corners)
    pts = []
    for i, (c, r) in enumerate(zip(corners, radii)):
        if r == 0:
            pts.append((c, c, c))
            continue
        p, q = corners[i - 1], corners[(i + 1) % n]
        u = _unit(p[0] - c[0], p[1] - c[1])
        v = _unit(q[0] - c[0], q[1] - c[1])
        a = (c[0] + u[0] * r, c[1] + u[1] * r)
        b = (c[0] + v[0] * r, c[1] + v[1] * r)
        ca = (a[0] + (c[0] - a[0]) * KAPPA, a[1] + (c[1] - a[1]) * KAPPA)
        cb = (b[0] + (c[0] - b[0]) * KAPPA, b[1] + (c[1] - b[1]) * KAPPA)
        pts.append((a, a, ca))
        pts.append((b, cb, b))
    return pts


def snap_path(pts):
    return [tuple((snap_coord(x), snap_coord(y)) for (x, y) in cp)
            for cp in pts]


def gradient_matrix(p0, p1):
    """Affine matrix (agg order sx, shy, shx, sy, tx, ty) taking the linear
    gradient's -64..64 x range onto the segment p0 -> p1."""
    dx, dy = (p1[0] - p0[0]) / 128.0, (p1[1] - p0[1]) / 128.0
    cx, cy = (p0[0] + p1[0]) / 2.0, (p0[1] + p1[1]) / 2.0
    return tuple(snap_float24(v) for v in (dx, dy, -dy, dx, cx, cy))


def radial_matrix(center, radius):
    """Affine matrix taking the circular gradient's 0..64 radius onto a
    circle of the given radius around center."""
    s = radius / 64.0
    return tuple(snap_float24(v)
                 for v in (s, 0.0, 0.0, s, center[0], center[1]))


def ellipse_arc(center, a, b, rot_deg, phis):
    """Control points along an ellipse (semi-axes a, b, rotated by rot_deg,
    y down) at the parameter angles phis, which must step by a quarter turn
    in either direction.  Interior points get handles on both sides; the
    two ends get a handle only towards the arc."""
    rot = math.radians(rot_deg)
    cr, sr = math.cos(rot), math.sin(rot)

    def at(phi):
        x, y = a * math.cos(phi), b * math.sin(phi)
        dx, dy = -a * math.sin(phi), b * math.cos(phi)
        return ((center[0] + x * cr - y * sr, center[1] + x * sr + y * cr),
                (dx * cr - dy * sr, dx * sr + dy * cr))
    sign = 1.0 if phis[-1] > phis[0] else -1.0
    pts = []
    for i, phi in enumerate(phis):
        p, d = at(phi)
        h = (d[0] * KAPPA * sign, d[1] * KAPPA * sign)
        pin = (p[0] - h[0], p[1] - h[1]) if i > 0 else p
        pout = (p[0] + h[0], p[1] + h[1]) if i < len(phis) - 1 else p
        pts.append((p, pin, pout))
    return pts


def closed_ellipse(center, a, b, rot_deg, reverse=False):
    """A whole ellipse as 4 curve points; reverse=True runs it the other
    way round, which cuts a hole under the non-zero fill rule."""
    q = math.pi / 2
    phis = [0, q, 2 * q, 3 * q, 4 * q]
    if reverse:
        phis = [-p for p in phis]
    pts = ellipse_arc(center, a, b, rot_deg, phis)
    # Merge the duplicated end point into the start point.
    first, last = pts[0], pts[-1]
    pts[0] = (first[0], last[1], first[2])
    return pts[:-1]


def near_half_band(center, outer, inner, rot_deg):
    """The near half (towards the viewer) of an elliptical band: the outer
    edge from one end of the major axis to the other through the front, then
    the inner edge back.  Both ends lie on the major axis, so the cut matches
    the full band drawn behind it."""
    q = math.pi / 2
    return (ellipse_arc(center, outer[0], outer[1], rot_deg, [0, q, 2 * q])
            + ellipse_arc(center, inner[0], inner[1], rot_deg,
                          [2 * q, q, 0]))


# ---------------------------------------------------------------------------
# The design.
#
# Concept: a host world and the programs that come to it.  The planet is the
# host system; a ring orbits it, and program windows from other systems ride
# that orbit: a large amber window arriving in front of the planet (casting
# its shadow on it) and a small blue window on the near side of the ring.
# At 16 px the planet with its ring and the amber window are what remain.
#
# The ring and the windows lean slightly (the windows' right edges are
# shorter), the light comes from the top left, and every piece has a dark
# outline drawn as a slightly larger shape behind it.

PLANET_C = (30.0, 38.0)
PLANET_R = 17.0
RING_ROT = -10.0
RING_OUTER = (27.0, 8.5)
RING_INNER = (21.5, 5.0)
RING_LINE = 1.5

BIG = [(36, 4), (61, 6), (61, 25), (36, 27)]
SMALL = [(3, 45), (18, 46), (18, 56), (3, 57)]


def _window_paths(corners, line, radius, title_h):
    outline = rounded_path(corners, [radius] * 4)
    body_c = inset_quad(corners, line)
    r = radius - line
    body = rounded_path(body_c, [r] * 4)
    tl, tr = body_c[0], body_c[1]
    title_c = [tl, tr, (tr[0], tr[1] + title_h), (tl[0], tl[1] + title_h)]
    title = rounded_path(title_c, [r, r, 0, 0])
    return outline, body, title


def build_design():
    c, w = PLANET_C, RING_LINE
    ring_oo = closed_ellipse(c, RING_OUTER[0] + w, RING_OUTER[1] + w,
                             RING_ROT)
    ring_oi = closed_ellipse(c, RING_INNER[0] - w, RING_INNER[1] - w,
                             RING_ROT, reverse=True)
    ring_o = closed_ellipse(c, RING_OUTER[0], RING_OUTER[1], RING_ROT)
    ring_i = closed_ellipse(c, RING_INNER[0], RING_INNER[1], RING_ROT,
                            reverse=True)
    planet_out = closed_ellipse(c, PLANET_R + w, PLANET_R + w, 0)
    planet = closed_ellipse(c, PLANET_R, PLANET_R, 0)
    front_out = near_half_band(
        c, (RING_OUTER[0] + w, RING_OUTER[1] + w),
        (RING_INNER[0] - w, RING_INNER[1] - w), RING_ROT)
    front = near_half_band(c, RING_OUTER, RING_INNER, RING_ROT)
    small_out, small_body, small_title = _window_paths(SMALL, 1.5, 3, 3.5)
    big_out, big_body, big_title = _window_paths(BIG, 2.0, 4, 5.5)
    chevron = [(p, p, p) for p in
               [(39, 15.5), (40.5, 14), (45, 18.5), (40.5, 23), (39, 21.5),
                (42, 18.5)]]
    cursor = [(p, p, p) for p in [(46.5, 20.5), (52.5, 20.5), (52.5, 22.5),
                                  (46.5, 22.5)]]

    paths = [snap_path(p) for p in (
        ring_oo, ring_oi, ring_o, ring_i,          # 0-3
        planet_out, planet,                        # 4-5
        front_out, front,                          # 6-7
        small_out, small_body, small_title,        # 8-10
        big_out, big_body, big_title,              # 11-13
        chevron, cursor)]                          # 14-15

    def grad(p0, p1, stops):
        return {"type": "gradient", "kind": GRADIENT_LINEAR,
                "matrix": gradient_matrix(p0, p1), "stops": stops}

    styles = [
        # 0: outline, shared by every piece
        {"type": "solid", "rgba": (29, 33, 48, 255)},
        # 1: ring
        grad((4, 28), (56, 48),
             [(0, (240, 236, 255, 255)), (255, (118, 108, 182, 255))]),
        # 2: planet, lit from the top left
        {"type": "gradient", "kind": GRADIENT_CIRCULAR,
         "matrix": radial_matrix((23.0, 30.0), 27.0),
         "stops": [(0, (186, 246, 222, 255)), (110, (58, 164, 152, 255)),
                   (255, (16, 62, 84, 255))]},
        # 3: small window body
        grad((3, 45), (18, 57),
             [(0, (186, 220, 255, 255)), (255, (48, 106, 204, 255))]),
        # 4: small window title bar
        grad((3, 45), (18, 50),
             [(0, (46, 92, 178, 255)), (255, (22, 48, 116, 255))]),
        # 5: shadow the large window casts
        {"type": "solid", "rgba": (0, 0, 0, 80)},
        # 6: large window body
        grad((36, 4), (61, 27),
             [(0, (255, 228, 154, 255)), (255, (232, 120, 28, 255))]),
        # 7: large window title bar
        grad((36, 4), (61, 12),
             [(0, (200, 86, 26, 255)), (255, (138, 48, 12, 255))]),
        # 8: prompt
        {"type": "solid", "rgba": (60, 26, 6, 255)},
    ]

    def shape(style, refs, translate=None):
        return {"style": style, "paths": refs, "translate": translate}

    shapes = [
        shape(0, [0, 1]),            # ring outline, whole (back half shows)
        shape(1, [2, 3]),            # ring, whole
        shape(0, [4]),               # planet outline
        shape(2, [5]),               # planet
        shape(0, [6]),               # near half of the ring outline
        shape(1, [7]),               # near half of the ring
        shape(0, [8]),               # small window
        shape(3, [9]),
        shape(4, [10]),
        shape(5, [11], (2.0, 2.0)),  # large window: shadow, then window
        shape(0, [11]),
        shape(6, [12]),
        shape(7, [13]),
        shape(8, [14, 15]),          # prompt
    ]
    return {"styles": styles, "paths": paths, "shapes": shapes}


# ---------------------------------------------------------------------------
# HVIF writer.


def _is_line_point(cp):
    p, pin, pout = cp
    return p == pin == pout


def encode_hvif(design):
    out = bytearray(FLAT_ICON_MAGIC)

    styles = design["styles"]
    if len(styles) > 255:
        raise ValueError("too many styles")
    out.append(len(styles))
    for st in styles:
        if st["type"] == "solid":
            r, g, b, a = st["rgba"]
            gray = r == g == b
            if gray and a == 255:
                out += bytes((STYLE_TYPE_SOLID_GRAY_NO_ALPHA, r))
            elif gray:
                out += bytes((STYLE_TYPE_SOLID_GRAY, r, a))
            elif a == 255:
                out += bytes((STYLE_TYPE_SOLID_COLOR_NO_ALPHA, r, g, b))
            else:
                out += bytes((STYLE_TYPE_SOLID_COLOR, r, g, b, a))
        else:
            stops = st["stops"]
            no_alpha = all(c[3] == 255 for _, c in stops)
            grays = all(c[0] == c[1] == c[2] for _, c in stops)
            flags = 0
            if st["matrix"] is not None:
                flags |= GRADIENT_FLAG_TRANSFORM
            if no_alpha:
                flags |= GRADIENT_FLAG_NO_ALPHA
            if grays:
                flags |= GRADIENT_FLAG_GRAYS
            out += bytes((STYLE_TYPE_GRADIENT, st["kind"], flags, len(stops)))
            if st["matrix"] is not None:
                for v in st["matrix"]:
                    put_float24(out, v)
            for off, (r, g, b, a) in stops:
                out.append(off)
                if grays:
                    out.append(r)
                else:
                    out += bytes((r, g, b))
                if not no_alpha:
                    out.append(a)

    paths = design["paths"]
    out.append(len(paths))
    for pts in paths:
        if len(pts) > 255:
            raise ValueError("too many points")
        flags = PATH_FLAG_CLOSED
        lines = [_is_line_point(cp) for cp in pts]
        if all(lines):
            flags |= PATH_FLAG_NO_CURVES
            out += bytes((flags, len(pts)))
            for p, _, _ in pts:
                put_coord(out, p[0])
                put_coord(out, p[1])
        elif not any(lines):
            out += bytes((flags, len(pts)))
            for cp in pts:
                for x, y in cp:
                    put_coord(out, x)
                    put_coord(out, y)
        else:
            flags |= PATH_FLAG_USES_COMMANDS
            out += bytes((flags, len(pts)))
            commands = bytearray((len(pts) + 3) // 4)
            coords = bytearray()
            last = (0.0, 0.0)
            for i, cp in enumerate(pts):
                p = cp[0]
                if lines[i]:
                    if p[0] == last[0]:
                        cmd = PATH_COMMAND_V_LINE
                        put_coord(coords, p[1])
                    elif p[1] == last[1]:
                        cmd = PATH_COMMAND_H_LINE
                        put_coord(coords, p[0])
                    else:
                        cmd = PATH_COMMAND_LINE
                        put_coord(coords, p[0])
                        put_coord(coords, p[1])
                else:
                    cmd = PATH_COMMAND_CURVE
                    for x, y in cp:
                        put_coord(coords, x)
                        put_coord(coords, y)
                commands[i // 4] |= cmd << ((i % 4) * 2)
                last = p
            out += commands + coords

    shapes = design["shapes"]
    out.append(len(shapes))
    for sh in shapes:
        out += bytes((SHAPE_TYPE_PATH_SOURCE, sh["style"], len(sh["paths"])))
        out += bytes(sh["paths"])
        if sh["translate"] is not None:
            out.append(SHAPE_FLAG_TRANSLATION)
            put_coord(out, sh["translate"][0])
            put_coord(out, sh["translate"][1])
        else:
            out.append(0)
    return bytes(out)


# ---------------------------------------------------------------------------
# HVIF reader, written independently from the writer: it follows
# FlatIconImporter::_ParseSections and the helpers it calls, including the
# little-endian buffer's bounds checks.


class FormatError(Exception):
    pass


class Reader:
    def __init__(self, data):
        self.data = data
        self.pos = 0

    def u8(self):
        if self.pos >= len(self.data):
            raise FormatError("read past the end at %d" % self.pos)
        v = self.data[self.pos]
        self.pos += 1
        return v

    def u16(self):
        if self.pos + 1 >= len(self.data):
            raise FormatError("read past the end at %d" % self.pos)
        v = struct.unpack_from("<H", self.data, self.pos)[0]
        self.pos += 2
        return v

    def u32(self):
        if self.pos + 3 >= len(self.data):
            raise FormatError("read past the end at %d" % self.pos)
        v = struct.unpack_from("<I", self.data, self.pos)[0]
        self.pos += 4
        return v

    def f32(self):
        if self.pos + 3 >= len(self.data):
            raise FormatError("read past the end at %d" % self.pos)
        v = struct.unpack_from("<f", self.data, self.pos)[0]
        self.pos += 4
        return v

    def coord(self):
        """read_coord."""
        value = self.u8()
        if value & 128:
            low = self.u8()
            value &= 127
            return ((value << 8) | low) / 102.0 - 128.0
        return float(value) - 32.0

    def float24(self):
        """read_float_24, through IEEE bits like the C++ code."""
        b0, b1, b2 = self.u8(), self.u8(), self.u8()
        short = (b0 << 16) | (b1 << 8) | b2
        if short == 0:
            return 0.0
        sign = (short & 0x800000) >> 23
        exponent = ((short & 0x7E0000) >> 17) - 32
        mantissa = (short & 0x01FFFF) << 6
        bits = (sign << 31) | ((exponent + 127) << 23) | mantissa
        return struct.unpack("<f", struct.pack("<I", bits))[0]

    def color(self, alpha, gray):
        if alpha:
            if gray:
                r = self.u8()
                a = self.u8()
                return (r, r, r, a)
            v = self.u32()
            return (v & 0xFF, (v >> 8) & 0xFF, (v >> 16) & 0xFF, v >> 24)
        if gray:
            r = self.u8()
            return (r, r, r, 255)
        return (self.u8(), self.u8(), self.u8(), 255)


def decode_hvif(data):
    rd = Reader(data)
    if rd.u32() != struct.unpack("<I", FLAT_ICON_MAGIC)[0]:
        raise FormatError("bad magic")

    styles = []
    for _ in range(rd.u8()):
        t = rd.u8()
        if t == STYLE_TYPE_SOLID_COLOR:
            styles.append({"type": "solid", "rgba": rd.color(True, False)})
        elif t == STYLE_TYPE_SOLID_COLOR_NO_ALPHA:
            styles.append({"type": "solid", "rgba": rd.color(False, False)})
        elif t == STYLE_TYPE_SOLID_GRAY:
            styles.append({"type": "solid", "rgba": rd.color(True, True)})
        elif t == STYLE_TYPE_SOLID_GRAY_NO_ALPHA:
            styles.append({"type": "solid", "rgba": rd.color(False, True)})
        elif t == STYLE_TYPE_GRADIENT:
            kind, flags, count = rd.u8(), rd.u8(), rd.u8()
            matrix = None
            if flags & GRADIENT_FLAG_TRANSFORM:
                matrix = tuple(rd.float24() for _ in range(6))
            alpha = not flags & GRADIENT_FLAG_NO_ALPHA
            gray = bool(flags & GRADIENT_FLAG_GRAYS)
            stops = []
            for _ in range(count):
                off = rd.u8()
                stops.append((off, rd.color(alpha, gray)))
            styles.append({"type": "gradient", "kind": kind,
                           "matrix": matrix, "stops": stops})
        else:
            rd.pos += rd.u16()  # unknown style: skip its tag

    paths = []
    for _ in range(rd.u8()):
        flags, count = rd.u8(), rd.u8()
        pts = []
        if flags & PATH_FLAG_NO_CURVES:
            for _ in range(count):
                p = (rd.coord(), rd.coord())
                pts.append((p, p, p))
        elif flags & PATH_FLAG_USES_COMMANDS:
            ncmd = (count + 3) // 4
            if rd.pos + ncmd - 1 >= len(data):
                raise FormatError("command bytes past the end")
            cmds = data[rd.pos:rd.pos + ncmd]
            rd.pos += ncmd
            last = (0.0, 0.0)
            for i in range(count):
                cmd = (cmds[i // 4] >> ((i % 4) * 2)) & 3
                if cmd == PATH_COMMAND_H_LINE:
                    p = (rd.coord(), last[1])
                    cp = (p, p, p)
                elif cmd == PATH_COMMAND_V_LINE:
                    p = (last[0], rd.coord())
                    cp = (p, p, p)
                elif cmd == PATH_COMMAND_LINE:
                    p = (rd.coord(), rd.coord())
                    cp = (p, p, p)
                else:
                    cp = tuple((rd.coord(), rd.coord()) for _ in range(3))
                pts.append(cp)
                last = cp[0]
        else:
            for _ in range(count):
                pts.append(tuple((rd.coord(), rd.coord()) for _ in range(3)))
        paths.append({"closed": bool(flags & PATH_FLAG_CLOSED), "points": pts})

    shapes = []
    for _ in range(rd.u8()):
        t = rd.u8()
        if t != SHAPE_TYPE_PATH_SOURCE:
            rd.pos += rd.u16()
            continue
        style, count = rd.u8(), rd.u8()
        if style >= len(styles):
            raise FormatError("shape uses missing style %d" % style)
        refs = [rd.u8() for _ in range(count)]
        for r in refs:
            if r >= len(paths):
                raise FormatError("shape uses missing path %d" % r)
        flags = rd.u8()
        matrix = None
        translate = None
        if flags & SHAPE_FLAG_TRANSFORM:
            matrix = tuple(rd.float24() for _ in range(6))
        elif flags & SHAPE_FLAG_TRANSLATION:
            translate = (rd.coord(), rd.coord())
        lod = None
        if flags & SHAPE_FLAG_LOD_SCALE:
            lod = (rd.u8() / 63.75, rd.u8() / 63.75)
        if flags & SHAPE_FLAG_HAS_TRANSFORMERS:
            raise FormatError("transformers are not used by this icon")
        shapes.append({"style": style, "paths": refs, "flags": flags,
                       "matrix": matrix, "translate": translate, "lod": lod})
    if rd.pos != len(data):
        raise FormatError("%d trailing bytes" % (len(data) - rd.pos))
    return {"styles": styles, "paths": paths, "shapes": shapes}


def check_round_trip(design, decoded):
    """The decoded file must describe the design (to 1/102 for coordinates,
    exactly for colours, structure and flags)."""
    tol = 0.5 / 102.0
    errors = []
    if len(decoded["styles"]) != len(design["styles"]):
        errors.append("style count")
    for i, (a, b) in enumerate(zip(design["styles"], decoded["styles"])):
        if a["type"] != b["type"]:
            errors.append("style %d type" % i)
        elif a["type"] == "solid":
            if tuple(a["rgba"]) != tuple(b["rgba"]):
                errors.append("style %d colour" % i)
        else:
            if a["kind"] != b["kind"] or a["stops"] != b["stops"]:
                errors.append("style %d stops" % i)
            if any(abs(x - y) > 1e-6 * max(1.0, abs(x))
                   for x, y in zip(a["matrix"], b["matrix"])):
                errors.append("style %d matrix" % i)
    if len(decoded["paths"]) != len(design["paths"]):
        errors.append("path count")
    for i, (a, b) in enumerate(zip(design["paths"], decoded["paths"])):
        if not b["closed"] or len(a) != len(b["points"]):
            errors.append("path %d structure" % i)
            continue
        for ca, cb in zip(a, b["points"]):
            for (x0, y0), (x1, y1) in zip(ca, cb):
                if abs(x0 - x1) > tol or abs(y0 - y1) > tol:
                    errors.append("path %d point" % i)
    if len(decoded["shapes"]) != len(design["shapes"]):
        errors.append("shape count")
    for i, (a, b) in enumerate(zip(design["shapes"], decoded["shapes"])):
        if a["style"] != b["style"] or a["paths"] != b["paths"]:
            errors.append("shape %d references" % i)
        if b["matrix"] is not None or b["lod"] is not None:
            errors.append("shape %d flags" % i)
        if (a["translate"] is None) != (b["translate"] is None):
            errors.append("shape %d translation" % i)
        elif a["translate"] is not None and any(
                abs(x - y) > tol for x, y in zip(a["translate"],
                                                 b["translate"])):
            errors.append("shape %d translation" % i)
    return errors


# ---------------------------------------------------------------------------
# SVG writer and a reader for the subset it writes.


def fmt(v):
    s = "%.4f" % v
    s = s.rstrip("0").rstrip(".")
    return "0" if s in ("-0", "") else s


def hexcolor(rgba):
    return "#%02x%02x%02x" % tuple(rgba[:3])


def gauss(f):
    """The smoothing curve of the icon library's gradient (not a Gaussian)."""
    if f > 0.0:
        if f < 0.5:
            return 1.0 - 2.0 * f * f
        f = 1.0 - f
        return 2.0 * f * f
    return 1.0


def svg_stops(stops):
    """The icon library blends gradient stops along a smooth S curve; SVG
    blends linearly, so add samples of that curve between the stops."""
    out = []
    for (o0, c0), (o1, c1) in zip(stops, stops[1:]):
        out.append((o0 / 255.0, c0))
        for k in range(1, 8):
            u = k / 8.0
            w = gauss(u)
            c = tuple(int(math.floor(c0[j] * w + c1[j] * (1 - w) + 0.5))
                      for j in range(4))
            out.append(((o0 + (o1 - o0) * u) / 255.0, c))
    out.append((stops[-1][0] / 255.0, stops[-1][1]))
    return out


def path_d(pts):
    p0 = pts[0][0]
    d = ["M%s %s" % (fmt(p0[0]), fmt(p0[1]))]
    n = len(pts)
    for i in range(n):
        a, b = pts[i], pts[(i + 1) % n]
        if a[2] == a[0] and b[1] == b[0]:
            if i < n - 1:
                d.append("L%s %s" % (fmt(b[0][0]), fmt(b[0][1])))
        else:
            d.append("C%s %s %s %s %s %s" % (
                fmt(a[2][0]), fmt(a[2][1]), fmt(b[1][0]), fmt(b[1][1]),
                fmt(b[0][0]), fmt(b[0][1])))
    d.append("Z")
    return "".join(d)


def make_svg(design):
    lines = ['<svg xmlns="http://www.w3.org/2000/svg" '
             'viewBox="0 0 64 64" width="64" height="64">']
    lines.append("<defs>")
    for i, st in enumerate(design["styles"]):
        if st["type"] != "gradient":
            continue
        m = st["matrix"]
        # Only similarity matrices (rotation and uniform scale) map onto
        # plain SVG gradients; the design uses no others.
        if abs(m[0] - m[3]) > 1e-9 or abs(m[1] + m[2]) > 1e-9:
            raise ValueError("gradient %d is not a similarity transform" % i)
        if st["kind"] == GRADIENT_LINEAR:
            tag = "linearGradient"
            x1, y1 = -64 * m[0] + m[4], -64 * m[1] + m[5]
            x2, y2 = 64 * m[0] + m[4], 64 * m[1] + m[5]
            lines.append('<linearGradient id="s%d" '
                         'gradientUnits="userSpaceOnUse"'
                         ' x1="%s" y1="%s" x2="%s" y2="%s">'
                         % (i, fmt(x1), fmt(y1), fmt(x2), fmt(y2)))
        elif st["kind"] == GRADIENT_CIRCULAR:
            tag = "radialGradient"
            lines.append('<radialGradient id="s%d" '
                         'gradientUnits="userSpaceOnUse"'
                         ' cx="%s" cy="%s" r="%s">'
                         % (i, fmt(m[4]), fmt(m[5]),
                            fmt(64 * math.hypot(m[0], m[1]))))
        else:
            raise ValueError("gradient kind %d has no SVG form" % st["kind"])
        for off, c in svg_stops(st["stops"]):
            extra = ""
            if c[3] != 255:
                extra = ' stop-opacity="%s"' % fmt(c[3] / 255.0)
            lines.append('<stop offset="%s" stop-color="%s"%s/>'
                         % (fmt(off), hexcolor(c), extra))
        lines.append("</%s>" % tag)
    lines.append("</defs>")
    for sh in design["shapes"]:
        st = design["styles"][sh["style"]]
        d = "".join(path_d(design["paths"][p]) for p in sh["paths"])
        if st["type"] == "gradient":
            fill = 'fill="url(#s%d)"' % sh["style"]
        else:
            fill = 'fill="%s"' % hexcolor(st["rgba"])
            if st["rgba"][3] != 255:
                fill += ' fill-opacity="%s"' % fmt(st["rgba"][3] / 255.0)
        tr = ""
        if sh["translate"] is not None:
            tr = ' transform="translate(%s %s)"' % tuple(
                fmt(v) for v in sh["translate"])
        lines.append('<path %s%s d="%s"/>' % (fill, tr, d))
    lines.append("</svg>")
    return "\n".join(lines) + "\n"


def _attrs(tag):
    return dict(re.findall(r'([\w:-]+)="([^"]*)"', tag))


def _rgba(color, opacity):
    c = color.lstrip("#")
    return (int(c[0:2], 16), int(c[2:4], 16), int(c[4:6], 16),
            round(float(opacity) * 255))


def parse_svg(text):
    """Read back the SVG subset make_svg writes, into render items."""
    grads = {}
    for m in re.finditer(r"<(linear|radial)Gradient([^>]*)>(.*?)</\1Gradient>",
                         text, re.S):
        a = _attrs(m.group(2))
        stops = []
        for s in re.finditer(r"<stop([^>]*)/>", m.group(3)):
            sa = _attrs(s.group(1))
            stops.append((float(sa["offset"]),
                          _rgba(sa["stop-color"], sa.get("stop-opacity", 1))))
        if m.group(1) == "linear":
            grads[a["id"]] = {"type": "svg-linear",
                              "p0": (float(a["x1"]), float(a["y1"])),
                              "p1": (float(a["x2"]), float(a["y2"])),
                              "stops": stops}
        else:
            grads[a["id"]] = {"type": "svg-radial",
                              "c": (float(a["cx"]), float(a["cy"])),
                              "r": float(a["r"]), "stops": stops}
    items = []
    for m in re.finditer(r"<path([^>]*)/>", text):
        a = _attrs(m.group(1))
        fill = a["fill"]
        if fill.startswith("url(#"):
            paint = grads[fill[5:-1]]
        else:
            paint = {"type": "solid",
                     "rgba": _rgba(fill, a.get("fill-opacity", 1))}
        dx = dy = 0.0
        if "transform" in a:
            t = re.match(r"translate\(([-\d.]+)[ ,]+([-\d.]+)\)",
                         a["transform"])
            dx, dy = float(t.group(1)), float(t.group(2))
        toks = re.findall(r"[MLCZ]|-?[\d.]+", a["d"])
        polys, cur, cmd, i = [], None, None, 0
        pos = start = (0.0, 0.0)

        def num(k):
            return float(toks[k])
        while i < len(toks):
            if toks[i] in "MLCZ":
                cmd = toks[i]
                i += 1
                if cmd == "Z":
                    cur.append(("L", start))
                    polys.append(cur)
                    cur = None
                    pos = start
                continue
            if cmd == "M":
                pos = start = (num(i) + dx, num(i + 1) + dy)
                cur = [("M", pos)]
                i += 2
            elif cmd == "L":
                pos = (num(i) + dx, num(i + 1) + dy)
                cur.append(("L", pos))
                i += 2
            elif cmd == "C":
                c = [(num(i + 2 * k) + dx, num(i + 2 * k + 1) + dy)
                     for k in range(3)]
                cur.append(("C", c))
                pos = c[2]
                i += 6
        items.append({"paint": paint, "subpaths": polys})
    return items


def hvif_items(decoded):
    """Turn the decoded HVIF into render items, using get_path_storage's
    rule: a cubic from each point's out handle to the next point's in."""
    items = []
    for sh in decoded["shapes"]:
        dx, dy = sh["translate"] or (0.0, 0.0)
        subpaths = []
        for ref in sh["paths"]:
            pts = decoded["paths"][ref]["points"]
            n = len(pts)
            sp = [("M", (pts[0][0][0] + dx, pts[0][0][1] + dy))]
            for i in range(n):
                a, b = pts[i], pts[(i + 1) % n]
                sp.append(("C", [(a[2][0] + dx, a[2][1] + dy),
                                 (b[1][0] + dx, b[1][1] + dy),
                                 (b[0][0] + dx, b[0][1] + dy)]))
            subpaths.append(sp)
        st = decoded["styles"][sh["style"]]
        if st["type"] == "gradient":
            paint = {"type": "hvif-gradient", "kind": st["kind"],
                     "matrix": st["matrix"],
                     "lut": gradient_lut(st["stops"])}
        else:
            paint = {"type": "solid", "rgba": st["rgba"]}
        items.append({"paint": paint, "subpaths": subpaths})
    return items


def gradient_lut(stops, count=256):
    """Gradient::MakeGradient without gamma blending, smooth interpolation."""
    stops = sorted(stops, key=lambda s: s[0])
    colors = [None] * count
    frm = stops[0]
    index = int(math.floor(count * frm[0] / 255.0 + 0.5))
    index = max(0, min(count, index))
    for i in range(index):
        colors[i] = frm[1]
    for to in stops[1:]:
        offset = int(math.floor((count - 1) * to[0] / 255.0 + 0.5))
        offset = min(offset, count - 1)
        dist = offset - index
        if dist >= 0:
            for i in range(index, offset + 1):
                f = (offset - i) / float(dist + 1)
                f = gauss(1.0 - f)
                t = 1.0 - f
                colors[i] = tuple(int(math.floor(frm[1][j] * f
                                                 + to[1][j] * t + 0.5))
                                  for j in range(4))
        index = offset + 1
        frm = to
    for i in range(index, count):
        colors[i] = frm[1]
    return colors


# ---------------------------------------------------------------------------
# Rasterizer: non-zero winding, 16 sub-scanlines per pixel with exact
# horizontal coverage, straight-alpha "over" compositing.

SUBROWS = 16


def _flatten(subpath, scale):
    pts = []
    pos = None
    for kind, val in subpath:
        if kind == "M":
            pos = val
            pts.append(pos)
        elif kind == "L":
            pos = val
            pts.append(pos)
        else:
            c1, c2, p = val
            length = (math.hypot(c1[0] - pos[0], c1[1] - pos[1])
                      + math.hypot(c2[0] - c1[0], c2[1] - c1[1])
                      + math.hypot(p[0] - c2[0], p[1] - c2[1])) * scale
            n = max(1, min(64, int(length / 1.5) + 1))
            for k in range(1, n + 1):
                t = k / float(n)
                mt = 1 - t
                pts.append((mt ** 3 * pos[0] + 3 * mt * mt * t * c1[0]
                            + 3 * mt * t * t * c2[0] + t ** 3 * p[0],
                            mt ** 3 * pos[1] + 3 * mt * mt * t * c1[1]
                            + 3 * mt * t * t * c2[1] + t ** 3 * p[1]))
            pos = p
    return [(x * scale, y * scale) for x, y in pts]


def _coverage(item, size):
    scale = size / 64.0
    edges = []
    for sp in item["subpaths"]:
        poly = _flatten(sp, scale)
        for (x0, y0), (x1, y1) in zip(poly, poly[1:] + poly[:1]):
            if y0 == y1:
                continue
            w = 1
            if y0 > y1:
                x0, y0, x1, y1, w = x1, y1, x0, y0, -1
            edges.append((y0, y1, x0, (x1 - x0) / (y1 - y0), w))
    cov = [[0.0] * size for _ in range(size)]
    for py in range(size):
        row_edges = [e for e in edges if e[0] < py + 1 and e[1] > py]
        if not row_edges:
            continue
        row = cov[py]
        diff = [0.0] * (size + 1)
        for k in range(SUBROWS):
            sy = py + (k + 0.5) / SUBROWS
            xs = sorted((e[2] + (sy - e[0]) * e[3], e[4])
                        for e in row_edges if e[0] <= sy < e[1])
            wind = 0
            for j in range(len(xs) - 1):
                wind += xs[j][1]
                if wind == 0:
                    continue
                xa = min(max(xs[j][0], 0.0), size)
                xb = min(max(xs[j + 1][0], 0.0), size)
                if xb <= xa:
                    continue
                ia, ib = int(xa), int(xb)
                if ia == ib:
                    row[ia] += (xb - xa) / SUBROWS
                    continue
                row[ia] += (ia + 1 - xa) / SUBROWS
                diff[ia + 1] += 1.0 / SUBROWS
                diff[ib] -= 1.0 / SUBROWS
                if ib < size:
                    row[ib] += (xb - ib) / SUBROWS
        acc = 0.0
        for x in range(size):
            acc += diff[x]
            row[x] = min(1.0, row[x] + acc)
    return cov


def _paint_at(paint, x, y):
    t = paint["type"]
    if t == "solid":
        return paint["rgba"]
    if t == "hvif-gradient":
        sx, shy, shx, sy, tx, ty = paint["matrix"]
        det = sx * sy - shy * shx
        gx = (sy * (x - tx) - shx * (y - ty)) / det
        gy = (-shy * (x - tx) + sx * (y - ty)) / det
        if paint["kind"] == GRADIENT_CIRCULAR:
            # agg gradient_radial over 0..64
            idx = int(math.floor(math.hypot(gx, gy) * 256.0 / 64.0))
        else:
            # agg gradient_x over -64..64
            idx = int(math.floor((gx + 64.0) * 256.0 / 128.0))
        return paint["lut"][min(255, max(0, idx))]
    if t == "svg-radial":
        u = math.hypot(x - paint["c"][0], y - paint["c"][1]) / paint["r"]
    else:
        (x1, y1), (x2, y2) = paint["p0"], paint["p1"]
        dx, dy = x2 - x1, y2 - y1
        u = ((x - x1) * dx + (y - y1) * dy) / (dx * dx + dy * dy)
    stops = paint["stops"]
    if u <= stops[0][0]:
        return stops[0][1]
    for (o0, c0), (o1, c1) in zip(stops, stops[1:]):
        if u <= o1:
            f = 0.0 if o1 == o0 else (u - o0) / (o1 - o0)
            return tuple(c0[j] + (c1[j] - c0[j]) * f for j in range(4))
    return stops[-1][1]


def render(items, size):
    scale = size / 64.0
    px = [[(0.0, 0.0, 0.0, 0.0)] * size for _ in range(size)]
    for item in items:
        cov = _coverage(item, size)
        for y in range(size):
            crow, prow = cov[y], px[y]
            for x in range(size):
                c = crow[x]
                if c <= 0.0:
                    continue
                r, g, b, a = _paint_at(item["paint"], (x + 0.5) / scale,
                                       (y + 0.5) / scale)
                sa = a / 255.0 * c
                dr, dg, db, da = prow[x]
                oa = sa + da * (1 - sa)
                if oa <= 0:
                    continue
                k = da * (1 - sa)
                prow[x] = ((r * sa + dr * k) / oa, (g * sa + dg * k) / oa,
                           (b * sa + db * k) / oa, oa)
    out = []
    for row in px:
        orow = []
        for r, g, b, a in row:
            a8 = int(a * 255 + 0.5)
            if a8 == 0:
                orow.append((0, 0, 0, 0))
            else:
                orow.append((int(r + 0.5), int(g + 0.5), int(b + 0.5), a8))
        out.append(orow)
    return out


def write_png(path, rows):
    h, w = len(rows), len(rows[0])
    raw = bytearray()
    for row in rows:
        raw.append(0)
        for p in row:
            raw += bytes(p)

    def chunk(tag, data):
        c = tag + data
        return (struct.pack(">I", len(data)) + c
                + struct.pack(">I", zlib.crc32(c) & 0xFFFFFFFF))
    png = (b"\x89PNG\r\n\x1a\n"
           + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0))
           + chunk(b"IDAT", zlib.compress(bytes(raw), 9))
           + chunk(b"IEND", b""))
    with open(path, "wb") as f:
        f.write(png)


def compare(a, b):
    """Largest and mean difference of premultiplied channels, 0-255."""
    worst = total = n = 0
    for ra, rb in zip(a, b):
        for pa, pb in zip(ra, rb):
            for j in range(4):
                if j < 3:
                    d = abs(pa[j] * pa[3] - pb[j] * pb[3]) / 255.0
                else:
                    d = abs(pa[3] - pb[3])
                worst = max(worst, d)
                total += d
                n += 1
    return worst, total / n


def make_sheet(renders):
    """Two rows (SVG, HVIF) on a light and a dark backdrop: each size at
    1:1, then 16 and 32 enlarged 4x so their pixels can be inspected."""
    pad = 16
    cells = []
    for name in ("svg", "hvif"):
        row = [renders[name][s] for s in SIZES]
        for s in (16, 32):
            img = renders[name][s]
            row.append([[img[y // 4][x // 4] for x in range(s * 4)]
                        for y in range(s * 4)])
        cells.append(row)
    row_h = max(len(c) for c in cells[0]) + 2 * pad
    half_w = sum(len(c[0]) + pad for c in cells[0]) + pad
    width, height = 2 * half_w, 2 * row_h
    sheet = []
    for y in range(height):
        sheet.append([(236, 238, 242, 255)] * half_w
                     + [(40, 42, 50, 255)] * half_w)
    for r, row in enumerate(cells):
        for half in (0, 1):
            x0 = half * half_w + pad
            for img in row:
                ih, iw = len(img), len(img[0])
                y0 = r * row_h + (row_h - ih) // 2
                for y in range(ih):
                    srow = sheet[y0 + y]
                    for x in range(iw):
                        pr, pg, pb, pa = img[y][x]
                        if pa == 0:
                            continue
                        br, bg, bb, _ = srow[x0 + x]
                        a = pa / 255.0
                        srow[x0 + x] = (int(pr * a + br * (1 - a) + 0.5),
                                        int(pg * a + bg * (1 - a) + 0.5),
                                        int(pb * a + bb * (1 - a) + 0.5),
                                        255)
                x0 += iw + pad
    return sheet


# ---------------------------------------------------------------------------


def _f32(v):
    return struct.unpack("<f", struct.pack("<f", v))[0]


def dump(decoded):
    """Print the decoded icon in the format of cpp-check/dump_hvif.cpp."""
    lines = []
    for st in decoded["styles"]:
        if st["type"] == "solid":
            lines.append("style solid %d %d %d %d" % st["rgba"])
            continue
        m = ("none" if st["matrix"] is None
             else " ".join("%.9g" % v for v in st["matrix"]))
        stops = " ".join("%d:%d,%d,%d,%d" % ((off,) + tuple(c))
                         for off, c in st["stops"])
        lines.append("style gradient %d matrix %s stops %s"
                     % (st["kind"], m, stops))
    for p in decoded["paths"]:
        lines.append("path closed %d points %d"
                     % (1 if p["closed"] else 0, len(p["points"])))
        for cp in p["points"]:
            lines.append(" pt" + "".join(" %.4f %.4f" % (_f32(x), _f32(y))
                                          for x, y in cp))
    for sh in decoded["shapes"]:
        tr = ("none" if sh["translate"] is None
              else "%.4f %.4f" % tuple(_f32(v) for v in sh["translate"]))
        lines.append("shape style %d paths %s hinting %d translate %s "
                     "matrix %s transformers 0" % (
                         sh["style"], " ".join(str(r) for r in sh["paths"]),
                         1 if sh["flags"] & SHAPE_FLAG_HINTING else 0, tr,
                         "none" if sh["matrix"] is None else "set"))
    return "\n".join(lines) + "\n"


def main(argv):
    if "--dump" in argv:
        with open(os.path.join(HERE, "hyclone.hvif"), "rb") as f:
            sys.stdout.write(dump(decode_hvif(f.read())))
        return 0
    check_only = "--check" in argv
    design = build_design()
    hvif = encode_hvif(design)
    svg = make_svg(design)

    decoded = decode_hvif(hvif)
    errors = check_round_trip(design, decoded)
    if errors:
        print("round trip FAILED: " + ", ".join(errors))
        return 1
    print("round trip: OK (%d styles, %d paths, %d shapes)" % (
        len(decoded["styles"]), len(decoded["paths"]),
        len(decoded["shapes"])))
    print("hyclone.hvif: %d bytes" % len(hvif))
    print("hyclone.svg: %d bytes" % len(svg.encode()))

    hvif_path = os.path.join(HERE, "hyclone.hvif")
    svg_path = os.path.join(HERE, "hyclone.svg")
    if check_only:
        ok = True
        for path, want in ((hvif_path, hvif), (svg_path, svg.encode())):
            with open(path, "rb") as f:
                if f.read() != want:
                    print("%s is out of date" % os.path.basename(path))
                    ok = False
        # The committed file must also decode on its own.
        with open(hvif_path, "rb") as f:
            decode_hvif(f.read())
        print("files on disk: %s" % ("up to date" if ok else "STALE"))
        return 0 if ok else 1

    with open(hvif_path, "wb") as f:
        f.write(hvif)
    with open(svg_path, "w") as f:
        f.write(svg)

    preview = os.path.join(HERE, "preview")
    os.makedirs(preview, exist_ok=True)
    svg_items = parse_svg(svg)
    hv_items = hvif_items(decode_hvif(open(hvif_path, "rb").read()))
    renders = {"svg": {}, "hvif": {}}
    for s in SIZES:
        renders["svg"][s] = render(svg_items, s)
        renders["hvif"][s] = render(hv_items, s)
        for name in ("svg", "hvif"):
            write_png(os.path.join(preview, "%s-%d.png" % (name, s)),
                      renders[name][s])
        worst, mean = compare(renders["svg"][s], renders["hvif"][s])
        print("render %3d px: SVG vs HVIF max diff %.1f, mean %.3f"
              % (s, worst, mean))
        if worst > 8 or mean > 1.0:
            print("the SVG and HVIF renders differ too much")
            return 1
    write_png(os.path.join(preview, "sheet.png"), make_sheet(renders))
    print("previews written to %s" % preview)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
