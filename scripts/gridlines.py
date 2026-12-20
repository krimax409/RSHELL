#!/usr/bin/env python3
"""Gridlines probe for GPUI screenshots: the gridlines skill's probe.js, for UIs with no
DOM to measure. Reads PNGs (from bgwl shot / grim), finds the ink of every item against
its row's background and checks it against lines. Pure Python: no PIL on this machine.

  gridlines.py bar   IMG [--crop X,Y,W,H] [--out OVERLAY.png]
  gridlines.py list  IMG [--crop X,Y,W,H|popup] [--out OVERLAY.png]
  gridlines.py stable BASE.png OTHER.png... [--crop X,Y,W,H] [--out OVERLAY.png]

bar     One row of items (the taskbar). Per item: ink box, vertical centre of the box and
        the optical centre (ink mass) against the centre line, width, and for text the
        baseline. Then:
        - pitch: compare a named run to its intended step (e.g. --pitch 0:3:28:16
          for three tray cells, with an optional 16 px upper limit on their ink);
        - boxes: a filled plate (an active workspace, the Start button, a segment) must
          hold its content with equal padding left/right and top/bottom;
        - soft edges: a plate edge drawn half-covered over two pixels sits on a
          fractional coordinate or another cause of softening; review the cue;
        - baselines: estimate the ink baseline of neighbouring text (not font metrics).
list    Stacked rows: infer edges and centres, or check the RSHELL menu columns.
        --crop popup finds a popup on the plain headless desktop. --popup-lines uses
        the RSHELL popup guides; --start-lines SCALE draws the Start menu frame, text
        and tile axes. Keep the pointer off the surface.
stable  The same region in several states (another time, title, tray, layout). Every item
        whose pixels did not change must not move; moved ones are misses. Changed items
        are listed, not judged. With --vary X0 X1, the widget inside that range must
        change, and all pixels outside it must stay identical.

Ink is a pixel more than --thresh from its row's most common colour. Edges are ink edges,
so 0-1 px is glyph side bearing, 2 px or more is a miss (the skill's rule). Tracked caps
split at their letter gaps: read those from the overlay.

Overlay colours: red dashed = centre line / lead lines, blue dashed = trailing lines and
pitch columns, amber = item ink boxes, cyan cross = optical centre, green = plate and its
content box, magenta = soft (fractional) edge, red box = miss.
"""

import argparse
import hashlib
import struct
import sys
import zlib
from collections import Counter

RED, BLUE, AMBER, CYAN, GREEN, MAGENTA = (255, 60, 60), (70, 150, 255), (255, 170, 0), (0, 230, 230), (60, 220, 90), (255, 0, 255)


# ---------- PNG ----------

def read_png(path):
    with open(path, 'rb') as image:
        return decode_png(image.read(), label=str(path))


def decode_png(data, *, label="frame"):
    assert data[:8] == b'\x89PNG\r\n\x1a\n', f'{label}: not a PNG'
    pos, idat = 8, bytearray()
    while pos < len(data):
        n, kind = struct.unpack('>I4s', data[pos:pos + 8])
        body = data[pos + 8:pos + 8 + n]
        pos += 12 + n
        if kind == b'IHDR':
            w, h, depth, ctype, _, _, interlace = struct.unpack('>IIBBBBB', body)
            assert depth == 8 and ctype in (2, 6) and interlace == 0, 'need 8-bit RGB(A), not interlaced'
            bpp = 3 if ctype == 2 else 4
        elif kind == b'IDAT':
            idat.extend(body)
        elif kind == b'IEND':
            break
    raw = zlib.decompress(idat)
    stride = w * bpp
    rows, prev, i = [], bytearray(stride), 0
    for _ in range(h):
        f = raw[i]
        line = bytearray(raw[i + 1:i + 1 + stride])
        i += 1 + stride
        # Dispatch per scanline; filter 0 needs no reconstruction.
        if f == 1:
            for x in range(bpp, stride):
                line[x] = (line[x] + line[x - bpp]) & 255
        elif f == 2:
            for x in range(stride):
                line[x] = (line[x] + prev[x]) & 255
        elif f == 3:
            for x in range(bpp):
                line[x] = (line[x] + prev[x] // 2) & 255
            for x in range(bpp, stride):
                line[x] = (line[x] + (line[x - bpp] + prev[x]) // 2) & 255
        elif f == 4:
            for x in range(bpp):
                line[x] = (line[x] + prev[x]) & 255
            for x in range(bpp, stride):
                a, b, c = line[x - bpp], prev[x], prev[x - bpp]
                p = a + b - c
                pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                line[x] = (line[x] + (a if pa <= pb and pa <= pc else b if pb <= pc else c)) & 255
        rows.append(list(zip(line[0::bpp], line[1::bpp], line[2::bpp])))
        prev = line
    return rows


def write_png(path, rows):
    h, w = len(rows), len(rows[0])
    raw = b''.join(b'\x00' + bytes(c for px in row for c in px) for row in rows)

    def chunk(kind, body):
        return struct.pack('>I', len(body)) + kind + body + struct.pack('>I', zlib.crc32(kind + body))

    with open(path, 'wb') as f:
        f.write(b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>IIBBBBB', w, h, 8, 2, 0, 0, 0))
                + chunk(b'IDAT', zlib.compress(raw, 6)) + chunk(b'IEND', b''))


def crop(rows, spec):
    if spec == 'popup':
        # A popup on the plain headless desktop: everything not the desktop's colour,
        # inside its 1 px frame.
        bg = rows[0][0]
        ys = [y for y, r in enumerate(rows) if any(diff(p, bg) > 12 for p in r)]
        if not ys:
            raise ValueError("no popup found: check that the capture opened a popup")
        xs = [x for x in range(len(rows[0])) if any(diff(rows[y][x], bg) > 12 for y in ys)]
        x, y, w, h = xs[0] + 1, ys[0] + 1, xs[-1] - xs[0] - 1, ys[-1] - ys[0] - 1
        print(f'popup at x{xs[0]} y{ys[0]} {w + 2}x{h + 2}; inside the frame from here on')
    elif spec:
        x, y, w, h = map(int, spec.split(','))
    else:
        return rows
    if min(x, y) < 0 or min(w, h) < 1 or x + w > len(rows[0]) or y + h > len(rows):
        raise ValueError(f"crop {(x, y, w, h)} outside {len(rows[0])}x{len(rows)} image")
    return [r[x:x + w] for r in rows[y:y + h]]


# ---------- ink ----------

def diff(p, q):
    return max(abs(p[0] - q[0]), abs(p[1] - q[1]), abs(p[2] - q[2]))


class Ink:
    def __init__(self, rows, thresh):
        self.rows, self.h, self.w = rows, len(rows), len(rows[0])
        self.bg = [Counter(r).most_common(1)[0][0] for r in rows]
        self.d = [[diff(p, self.bg[y]) for p in r] for y, r in enumerate(rows)]
        self.mask = [[v > thresh for v in r] for r in self.d]
        self.thresh = thresh

    def cov(self, x, y):
        return min(1.0, self.d[y][x] / 160)


def runs(flags, gap):
    """[start, end] runs of true flags, joining runs separated by fewer than gap falses."""
    out = []
    for i, f in enumerate(flags):
        if not f:
            continue
        if out and i - out[-1][1] - 1 < gap:
            out[-1][1] = i
        else:
            out.append([i, i])
    return out


def box_of(ink, x0, x1, y0, y1):
    ys = [y for y in range(y0, y1 + 1) if any(ink.mask[y][x0:x1 + 1])]
    return {'x0': x0, 'x1': x1, 'y0': ys[0], 'y1': ys[-1]}


def clusters(values, tol=3):
    groups = []
    for v in sorted(values):
        if groups and v - groups[-1][-1] <= tol:
            groups[-1].append(v)
        else:
            groups.append([v])
    return [(Counter(g).most_common(1)[0][0], g) for g in groups]


# ---------- per-item measures ----------

def optical(ink, it):
    sx = sy = s = 0.0
    for y in range(it['y0'], it['y1'] + 1):
        for x in range(it['x0'], it['x1'] + 1):
            c = ink.cov(x, y)
            if c > 0.05:
                sx += c * x
                sy += c * y
                s += c
    return (sx / s, sy / s) if s else ((it['x0'] + it['x1']) / 2, (it['y0'] + it['y1']) / 2)


def plate(ink, it):
    """A filled plate inside the item: its bounds, its content box (content touching the
    plate's edge, like the corner marker, does not count), and soft edges."""
    rows = ink.rows
    area = (it['x1'] - it['x0'] + 1) * (it['y1'] - it['y0'] + 1)
    colours = Counter(rows[y][x] for y in range(it['y0'], it['y1'] + 1) for x in range(it['x0'], it['x1'] + 1)
                      if ink.mask[y][x])
    if not colours:
        return None
    fill, n = colours.most_common(1)[0]
    if n < 0.4 * area or area < 80:
        return None
    pts = [(x, y) for y in range(it['y0'], it['y1'] + 1) for x in range(it['x0'], it['x1'] + 1) if diff(rows[y][x], fill) <= 6]
    bx0, bx1 = min(p[0] for p in pts), max(p[0] for p in pts)
    by0, by1 = min(p[1] for p in pts), max(p[1] for p in pts)
    inside = {(x, y) for y in range(by0, by1 + 1) for x in range(bx0, bx1 + 1) if diff(rows[y][x], fill) > ink.thresh}
    # Drop content connected to the plate's edge (a marker in the corner).
    edge = [p for p in inside if p[0] in (bx0, bx1) or p[1] in (by0, by1)]
    seen = set(edge)
    while edge:
        x, y = edge.pop()
        for q in ((x + 1, y), (x - 1, y), (x, y + 1), (x, y - 1)):
            if q in inside and q not in seen:
                seen.add(q)
                edge.append(q)
    content = inside - seen
    # A solid icon without interior content is not a plate.
    if not content:
        return None
    xs, ys = zip(*content)
    out = {'box': (bx0, by0, bx1, by1), 'content': (min(xs), min(ys), max(xs), max(ys)), 'soft': []}
    # Soft edges: the pixel line just outside the plate half-covered along most of it.
    span = abs(diff(fill, ink.bg[(by0 + by1) // 2])) or 1

    def partial(points):
        vals = [diff(rows[y][x], ink.bg[y]) / span for x, y in points]
        return vals and sum(1 for v in vals if 0.15 < v < 0.85) > 0.6 * len(vals)

    mid_y = range(by0 + 2, by1 - 1)
    mid_x = range(bx0 + 2, bx1 - 1)
    if bx0 > 0 and partial([(bx0 - 1, y) for y in mid_y]):
        out['soft'].append(('left', bx0 - 1))
    if bx1 < ink.w - 1 and partial([(bx1 + 1, y) for y in mid_y]):
        out['soft'].append(('right', bx1 + 1))
    if by0 > 0 and partial([(x, by0 - 1) for x in mid_x]):
        out['soft'].append(('top', by0 - 1))
    if by1 < ink.h - 1 and partial([(x, by1 + 1) for x in mid_x]):
        out['soft'].append(('bottom', by1 + 1))
    return out


def baseline(ink, it):
    """Text: 2+ glyph runs and at most 18 px tall. The baseline is the most common bottom
    of the glyph columns (descenders are the minority)."""
    cols = [any(ink.mask[y][x] for y in range(it['y0'], it['y1'] + 1)) for x in range(it['x0'], it['x1'] + 1)]
    if len(runs(cols, 1)) < 2 or it['y1'] - it['y0'] > 17:
        return None
    strong = max(ink.d[y][x] for y in range(it['y0'], it['y1'] + 1) for x in range(it['x0'], it['x1'] + 1)) / 2
    bottoms = []
    for x in range(it['x0'], it['x1'] + 1):
        ys = [y for y in range(it['y0'], it['y1'] + 1) if ink.d[y][x] > strong]
        if ys:
            bottoms.append(ys[-1])
    # The lowest bottom shared by a fifth of the columns: descenders (p, g) are fewer, and
    # a crossbar (the 4) sits above the real baseline.
    counts = Counter(bottoms)
    shared = [y for y, n in counts.items() if n >= 0.2 * len(bottoms)]
    return max(shared) if shared else None


def soft_lines(ink):
    """Hairlines (borders, separators, rules) drawn on a fractional coordinate: a line
    lighter or darker than both sides that spreads over 2+ rows (columns) of partial
    contrast. Row values are medians over the middle 60 % of the region, so a long line
    counts and short glyph strokes do not. Returns (axis, at, width, peak)."""
    def luma(p):
        return 0.299 * p[0] + 0.587 * p[1] + 0.114 * p[2]

    def scan(n, sample, axis):
        s = [sample(i) for i in range(n)]
        m = [v for v, _ in s]
        flat = [u >= 0.8 for _, u in s]  # a line is even along its length; text is not
        out, i = [], 3
        while i < n - 3:
            a, b = m[i - 3], m[i + 3]
            lo, hi = min(a, b), max(a, b)
            dev = lambda j: (m[j] - hi) if m[j] > hi else (m[j] - lo) if m[j] < lo else 0.0
            if abs(dev(i)) > 4 and flat[i]:
                j = i
                while j + 1 < n - 3 and flat[j + 1] and abs(dev(j + 1)) > 4 and (dev(j + 1) > 0) == (dev(i) > 0):
                    j += 1
                peak = max(abs(dev(k)) for k in range(i, j + 1))
                width = sum(1 for k in range(i, j + 1) if abs(dev(k)) > 0.35 * peak)
                if width >= 2 and j - i < 3:
                    out.append((axis, i, width, round(peak)))
                i = j + 1
            else:
                i += 1
        return out

    xs = range(int(ink.w * 0.2), int(ink.w * 0.8))
    ys = range(int(ink.h * 0.2), int(ink.h * 0.8))
    def med(vals):
        v = sorted(vals)[len(vals) // 2]
        return v, sum(1 for u in vals if abs(u - v) <= 6) / len(vals)

    rows = scan(ink.h, lambda y: med([luma(ink.rows[y][x]) for x in xs]), 'row') if ink.h > 8 and len(xs) > 8 else []
    cols = scan(ink.w, lambda x: med([luma(ink.rows[y][x]) for y in ys]), 'column') if ink.w > 8 and len(ys) > 8 else []
    return rows + cols


def items_in_row(ink, gap, cy=None):
    """Items of a bar: runs of ink columns. Inside a run, a blob at most 3 px tall beside
    a bigger one (a task's active indicator, an underline) is decoration and left out of
    the item's box. A run that stays in one half of the bar next to a run that crosses the
    centre line is the second line of a stack (the clock's date) and joins it."""
    cols = [any(ink.mask[y][x] for y in range(ink.h)) for x in range(ink.w)]
    items = []
    for a, b in runs(cols, gap):
        blobs = runs([any(ink.mask[y][a:b + 1]) for y in range(ink.h)], 2)
        big = [bl for bl in blobs if bl[1] - bl[0] >= 3]
        deco = [bl for bl in blobs if bl[1] - bl[0] < 3] if big else []
        keep = big or blobs
        items.append({'x0': a, 'x1': b, 'y0': keep[0][0], 'y1': keep[-1][1], 'deco': deco})
    if cy is None:
        return items
    crosses = lambda it: it['y0'] <= cy + 2 and it['y1'] >= cy - 2
    changed = True
    while changed:
        changed = False
        for i, it in enumerate(items):
            if crosses(it):
                continue
            near = [j for j in (i - 1, i + 1) if 0 <= j < len(items) and crosses(items[j])
                    and items[j]['y1'] - items[j]['y0'] >= 2 * (it['y1'] - it['y0'] + 1)
                    and min(abs(items[j]['x0'] - it['x1']), abs(it['x0'] - items[j]['x1'])) <= 14]
            if near:
                j = near[0]
                o = items[j]
                o['x0'], o['x1'] = min(o['x0'], it['x0']), max(o['x1'], it['x1'])
                o['y0'], o['y1'] = min(o['y0'], it['y0']), max(o['y1'], it['y1'])
                o['stack'] = True
                del items[i]
                changed = True
                break
    return items


def item_hash(ink, it):
    h = hashlib.sha256()
    h.update(struct.pack('>II', it['x1'] - it['x0'] + 1, it['y1'] - it['y0'] + 1))
    for y in range(it['y0'], it['y1'] + 1):
        h.update(bytes(c for p in ink.rows[y][it['x0']:it['x1'] + 1] for c in p))
    return h.hexdigest()


# ---------- reports ----------

def pitch_grid(items, spec):
    first, count, step, *limits = spec
    group = items[first:first + count]
    if len(group) != count:
        raise ValueError(f"pitch group {first}:{count} does not fit {len(items)} detected items")
    # Align the guide to the first member, not each observed centre.
    grid = [group[0]['pc'] + i * step for i in range(count)]
    widths = [it['x1'] - it['x0'] + 1 for it in group]
    steps = [b['pc'] - a['pc'] for a, b in zip(group, group[1:])]
    print(f"   pitch {first:02d}..{first + count - 1:02d}: steps {steps}; target {step:g}px; ink widths {widths}")
    misses = []
    for it, x, width in zip(group, grid, widths):
        if abs(it['pc'] - x) > 1:
            misses.append((it, f"pitch: centre x{it['pc']:g} vs guide x{x:g} (step {step:g}px)"))
        if limits and width > limits[0]:
            misses.append((it, f"ink width {width}px exceeds {limits[0]:g}px"))
    return grid, misses


def bar_report(ink, gap, centre_y, pitches=()):
    cy = (ink.h - 1) / 2 if centre_y is None else centre_y
    items = items_in_row(ink, gap, cy)
    if not items:
        raise ValueError('no bar items detected; check the capture and crop')
    misses, notes = [], []
    print(f'## bar  w{ink.w} h{ink.h}  centre line y{cy:g}')
    if items:
        print(f'   lead {items[0]["x0"]}px  trailing {ink.w - 1 - items[-1]["x1"]}px')
    print('   #  x0..x1        w   y0..y1  box-c  optic-c  base  gap')
    prev = None
    for i, it in enumerate(items):
        it['i'] = i
        it['cx'], it['cy'] = (it['x0'] + it['x1']) / 2, (it['y0'] + it['y1']) / 2
        it['ox'], it['oy'] = optical(ink, it)
        it['plate'] = plate(ink, it)
        it['base'] = None if it['plate'] or it.get('stack') else baseline(ink, it)
        it['punct'] = it['x1'] - it['x0'] < 3 and it['y1'] - it['y0'] < 3
        g = '' if prev is None else f'{it["x0"] - prev["x1"] - 1:4d}'
        b = '' if it['base'] is None else f'y{it["base"]}'
        print(f'   {i:02d} x{it["x0"]:5d}..{it["x1"]:<5d} {it["x1"] - it["x0"] + 1:3d}  {it["y0"]:3d}..{it["y1"]:<3d} {it["cy"] - cy:+5.1f}  {it["oy"] - cy:+6.1f}  {b:>5} {g}')
        if it['punct']:
            notes.append(f'{i:02d} punctuation ({it["x1"] - it["x0"] + 1}x{it["y1"] - it["y0"] + 1}): sits where its glyph puts it')
        else:
            p = it['plate']
            center = (p['box'][1] + p['box'][3]) / 2 if p else it['cy']
            if abs(center - cy) > 1:
                misses.append((it, f'vertical-centre: {center - cy:+.1f}px off the centre line'))
        icon = it['base'] is None and not (it['punct'] or it['plate'] or it.get('stack'))
        if icon and max(abs(it['ox'] - it['cx']), abs(it['oy'] - cy)) >= 1.5:
            notes.append(f'{i:02d} optical centre Δx {it["ox"] - it["cx"]:+.1f}px from box, Δy {it["oy"] - cy:+.1f}px from guide: check by eye')
        p = it['plate']
        if p and p['content']:
            bx0, by0, bx1, by1 = p['box']
            cx0, cy0, cx1, cy1 = p['content']
            L, R, T, B = cx0 - bx0, bx1 - cx1, cy0 - by0, by1 - cy1
            print(f'      plate x{bx0}..{bx1} y{by0}..{by1}  padding L{L} R{R} T{T} B{B}')
            if abs(L - R) >= 2:
                misses.append((it, f'plate padding: left {L} vs right {R}'))
            if abs(T - B) >= 2:
                misses.append((it, f'plate padding: top {T} vs bottom {B}'))
        if p:
            for side, at in p['soft']:
                notes.append(f'{i:02d} possible fractional {side} edge at {at}: check layout')
        prev = it
    guides = []
    for it in items:
        p = it['plate']
        it['pc'] = (p['box'][0] + p['box'][2]) / 2 if p else it['cx']
    for spec in pitches:
        grid, problems = pitch_grid(items, spec)
        guides.extend(grid)
        misses.extend(problems)
    # A separator dot belongs to the status text and does not break its baseline.
    neighbours = [it for it in items if not it['punct']]
    for a, b in zip(neighbours, neighbours[1:]):
        if a['base'] is not None and b['base'] is not None and b['x0'] - a['x1'] <= 24 and abs(a['base'] - b['base']) > 1:
            misses.append((b, f'baseline y{b["base"]} vs y{a["base"]} of the text before it'))
    soft = soft_lines(ink)
    report_soft(soft)
    for it, why in misses:
        print(f"   MISS {it['i']:02d} x{it['x0']}: {why}")
    for n in notes:
        print(f'   note {n}')
    return items, guides, misses, cy, soft


def report_soft(soft):
    for axis, at, width, peak in soft:
        print(f"   note soft {axis} line at {at}: {width}px of partial contrast ({peak}); verify device coordinates")


def popup_columns(rows, width):
    # Guide coordinates inside the 1 px frame; see DESIGN.md.
    lead, icon, label, trail = 12, 41.5, 59, width - 1 - 12
    print(f"   reference: number/title x{lead}, icon axis x{icon}, label x{label}, tag/check x{trail}")
    misses = []

    def check(it, name, edge, target):
        if abs(it[edge] - target) > 1:
            msg = f"{name} {it[edge]}px vs {target}px"
            print(f"   MISS y{it['y0']} {msg}")
            misses.append((it, msg))

    if len(rows) < 2 or len(rows[0]) < 2:
        raise ValueError("missing popup header, tag or rows")
    header, *body = rows
    check(header[0], "header title", "x0", lead)
    check(header[-1], "header tag", "x1", trail)
    for row in body:
        check(row[0], "row number", "x0", lead)
        text = next((it for it in row if it["x0"] >= 52), None)
        if text is None:
            raise ValueError("missing popup row label")
        check(text, "row label", "x0", label)
        for it in row:
            if 29 <= it["x0"] < 52:
                cx = (it["x0"] + it["x1"]) / 2
                size = it['x1'] - it['x0'] + 1
                print(f"   icon y{it['y0']}: width {size}px; centre Δx {cx - icon:+.1f}px")
                check(dict(it, cx=cx), 'icon centre', 'cx', icon)
                if size > 14:
                    msg = f"icon ink width {size}px exceeds 14px at y{it['y0']}"
                    print(f"   MISS {msg}")
                    misses.append((it, msg))
            if it is not text and it['x0'] >= trail - 14 and it['x1'] - it['x0'] < 12:
                check(it, "trailing mark", "x1", trail)
    return [lead, label], [trail], [icon], misses


def start_columns(rows, width, scale):
    # Standard Start capture, cropped just inside the panel outline. The menu uses the
    # bar's 32 px frame line for the masthead, search field, section headings and footer;
    # app tiles keep their 96 px column pitch.
    frame, text, pitch = round(32 * scale), round(32 * scale), round(96 * scale)
    centres = [frame + (i + 0.5) * pitch - 0.5 for i in range(6)]
    print(f"   reference: frame x{frame}, text x{text}, tile centres {centres} (step {pitch}px)")
    misses = []
    for label, y0, y1 in (('search', 54, 100), ('pinned heading', 106, 140),
                          ('all heading', 330, 368), ('footer avatar', 660, 718)):
        row = next((r for r in rows if y0 * scale <= r[0]["y0"] < y1 * scale), None)
        if row is None:
            raise ValueError(f"Start capture missing {label} ink; check panel crop and scale")
        # The translucent panel treats its own tint and a field border as separate ink
        # boxes; accept whichever edge of the box nearest the line falls on it.
        it = next((b for b in row if b["x0"] <= text <= b["x1"] or abs(b["x0"] - text) <= 1 or abs(b["x1"] - text) <= 1), row[0])
        edge = it["x0"] if abs(it["x0"] - text) <= abs(it["x1"] - text) else it["x1"]
        if abs(edge - text) > 1:
            msg = f"{label} edge at x{edge} vs x{text}"
            print(f"   MISS {msg}")
            misses.append((it, msg))
    return [text], [frame, width - 1 - frame], centres, misses


def list_report(ink, gap, vgap, popup=False, start=None):
    bands = runs([any(r) for r in ink.mask], vgap)
    rows = []
    for y0, y1 in bands:
        cols = [any(ink.mask[y][x] for y in range(y0, y1 + 1)) for x in range(ink.w)]
        rows.append([box_of(ink, a, b, y0, y1) for a, b in runs(cols, gap)])
    if not rows:
        raise ValueError("no visible rows in this crop")
    every = [it for row in rows for it in row]
    print(f"## list  w{ink.w} h{ink.h}  rows {len(rows)}")
    for row, (y0, y1) in zip(rows, bands):
        print(f"   y{y0:3d}..{y1:<3d} " + " ".join(f"[{it['x0']}..{it['x1']}]" for it in row))
    soft = soft_lines(ink)
    report_soft(soft)
    if popup:
        lead, trail, centres, misses = popup_columns(rows, ink.w)
        return every, lead, trail, centres, misses, soft
    if start is not None:
        lead, trail, centres, misses = start_columns(rows, ink.w, start)
        return every, lead, trail, centres, misses, soft

    # ponytail: inferred guides for arbitrary lists and grids are observations only.
    # Give items with different widths a shared centre (centring tiles, not row numbers).
    cx = lambda it: (it["x0"] + it["x1"]) / 2
    centres = [(x, g) for x, g in clusters([cx(it) for it in every], tol=1.5)
               if len(g) >= 3 and len({it["x0"] for it in every if cx(it) in g}) >= 3]
    centred = {c for _, g in centres for c in g}
    edge_rows = [[it for it in row if cx(it) not in centred] for row in rows]
    leading = [x for x, g in clusters([it["x0"] for row in edge_rows for it in row[:3]]) if len(g) >= 2]
    trailing = [x for x, g in clusters([row[-1]["x1"] for row in edge_rows if row]) if len(g) >= 2]
    centre_lines = [x for x, _ in centres]
    print(f"   inferred leads {leading}; centres {centre_lines}; trails {trailing}")
    return every, leading, trailing, centre_lines, [], soft


# ---------- overlay ----------

class Canvas:
    def __init__(self, rows, scale):
        self.s = scale
        self.px = []
        for row in rows:
            line = [p for p in row for _ in range(scale)]
            self.px.extend([list(line) for _ in range(scale)])
        self.H, self.W = len(self.px), len(self.px[0])

    def put(self, x, y, c):
        if 0 <= x < self.W and 0 <= y < self.H:
            self.px[y][x] = c

    def vline(self, x, c, dashed=True, y0=0, y1=None):
        X = int(x * self.s + self.s / 2)
        for Y in range(y0, self.H if y1 is None else y1):
            if not dashed or (Y // 3) % 2 == 0:
                self.put(X, Y, c)

    def hline(self, y, c, dashed=True, x0=0, x1=None):
        Y = int(y * self.s + self.s / 2)
        for X in range(x0, self.W if x1 is None else x1):
            if not dashed or (X // 4) % 2 == 0:
                self.put(X, Y, c)

    def rect(self, x0, y0, x1, y1, c, pad=0):
        s = self.s
        X0, Y0, X1, Y1 = x0 * s - pad, y0 * s - pad, (x1 + 1) * s - 1 + pad, (y1 + 1) * s - 1 + pad
        for X in range(X0, X1 + 1):
            self.put(X, Y0, c)
            self.put(X, Y1, c)
        for Y in range(Y0, Y1 + 1):
            self.put(X0, Y, c)
            self.put(X1, Y, c)

    def cross(self, x, y, c):
        X, Y = int(x * self.s + self.s / 2), int(y * self.s + self.s / 2)
        for d in range(-3, 4):
            self.put(X + d, Y, c)
            self.put(X, Y + d, c)

    def save(self, path):
        write_png(path, self.px)


def draw_soft(cv, soft):
    for axis, at, width, _ in soft:
        line = cv.vline if axis == "column" else cv.hline
        line(at + (width - 1) / 2, MAGENTA)


def bar_overlay(rows, items, guides, misses, cy, soft, scale, path):
    cv = Canvas(rows, scale)
    cv.hline(cy, RED)
    for x in guides:
        cv.vline(x, BLUE)
    draw_soft(cv, soft)
    for it in items:
        cv.rect(it['x0'], it['y0'], it['x1'], it['y1'], AMBER)
        if not it.get('stack'):
            cv.cross(it['ox'], it['oy'], CYAN)
        if it['base'] is not None:
            cv.hline(it['base'] + 0.5, (196, 135, 245), False, it['x0'] * scale, (it['x1'] + 1) * scale)
        for y0, y1 in it.get('deco', []):
            cv.rect(it['x0'], y0, it['x1'], y1, BLUE)
        p = it.get('plate')
        if p:
            cv.rect(*p['box'], GREEN, pad=2)
            if p['content']:
                cv.rect(*p['content'], GREEN)
            for side, at in p['soft']:
                (cv.vline if side in ('left', 'right') else cv.hline)(at, MAGENTA, dashed=False)
    for it, _ in misses:
        cv.rect(it['x0'], it['y0'], it['x1'], it['y1'], RED, pad=3)
    cv.save(path)


def list_overlay(rows, items, lead, trail, centres, misses, soft, scale, path):
    cv = Canvas(rows, scale)
    for x in lead:
        cv.vline(x, RED)
    for x in [*trail, *centres]:
        cv.vline(x, BLUE)
    draw_soft(cv, soft)
    for it in items:
        cv.rect(it['x0'], it['y0'], it['x1'], it['y1'], AMBER)
    for it, _ in misses:
        cv.rect(it['x0'], it['y0'], it['x1'], it['y1'], RED, pad=3)
    cv.save(path)


def stable_region(paths, inks, span, out, scale):
    """Deterministic fixture: only the widget under test may change."""
    base = inks[0]
    left, right = span
    if not 0 <= left < right <= base.w:
        raise ValueError("--vary expects a half-open x range within the crop")
    stack, boxes = list(base.rows), []
    failures = 0
    for path, ink in zip(paths[1:], inks[1:]):
        inside, outside = [], []
        for y, (a, b) in enumerate(zip(base.rows, ink.rows)):
            for x, (p, q) in enumerate(zip(a, b)):
                if p != q:
                    (inside if left <= x < right else outside).append((x, y))
        print(f"## {path} vs {paths[0]}: {len(inside)} px changed inside x[{left},{right}), {len(outside)} outside")
        stack.extend([[(0, 0, 0)] * base.w for _ in range(4)])
        yoff = len(stack)
        stack.extend(ink.rows)
        if not inside:
            print("   MISS expected visible change did not occur")
            failures += 1
        for points, color in ((inside, AMBER), (outside, RED)):
            if points:
                xs, ys = zip(*points)
                x0, y0, x1, y1 = min(xs), min(ys), max(xs), max(ys)
                boxes.append((x0, y0 + yoff, x1, y1 + yoff, color))
                if color == RED:
                    print(f"   MISS unexpected change outside widget: x{x0}..{x1} y{y0}..{y1}")
                    failures += 1
    if out:
        cv = Canvas(stack, scale)
        for x in (left - 0.5, right - 0.5):
            cv.vline(x, BLUE)
        for box in boxes:
            cv.rect(*box, pad=1)
        cv.save(out)
    return failures


def stable(paths, spec, thresh, gap, out, scale, span=None):
    inks = [Ink(crop(read_png(p), spec), thresh) for p in paths]
    base = inks[0]
    if any((ink.w, ink.h) != (base.w, base.h) for ink in inks[1:]):
        raise ValueError("stability compares same-sized crops")
    if span is not None:
        return stable_region(paths, inks, span, out, scale)
    items0 = items_in_row(base, gap, (base.h - 1) / 2)
    for it in items0:
        it['hash'] = item_hash(base, it)
    total = 0
    moved_all = []
    for path, ink in zip(paths[1:], inks[1:]):
        items = items_in_row(ink, gap, (ink.h - 1) / 2)
        for it in items:
            it['hash'] = item_hash(ink, it)
        moved, changed, used = [], [], set()
        for a in items0:
            same = [b for b in items if b['hash'] == a['hash'] and id(b) not in used]
            if not same:
                changed.append(a)
                continue
            b = min(same, key=lambda b: abs(b['x0'] - a['x0']))
            used.add(id(b))
            if (b['x0'], b['y0']) != (a['x0'], a['y0']):
                moved.append((a, b))
        new = [b for b in items if id(b) not in used]
        if not used:
            print("   MISS no comparable items; choose a crop with common content")
            total += 1
        print(f'## {path} vs {paths[0]}: {len(items0) - len(changed)} items kept, {len(changed)} changed, {len(new)} new/changed in this state')
        for a, b in moved:
            print(f'   MISS moved x{a["x0"]}..{a["x1"]} y{a["y0"]}: dx {b["x0"] - a["x0"]:+d} dy {b["y0"] - a["y0"]:+d}')
        for a in changed:
            print(f'   changed x{a["x0"]}..{a["x1"]} (content differs: not judged)')
        total += len(moved)
        moved_all.append((ink, items, moved, changed))
    if out:
        # Base on top, every state under it; the base's item edges run through all.
        gapv = [[(0, 0, 0)] * base.w for _ in range(4)]
        stack = list(base.rows)
        offsets = []
        for ink, _, _, _ in moved_all:
            stack += gapv
            offsets.append(len(stack))
            stack += ink.rows
        cv = Canvas(stack, scale)
        for it in items0:
            cv.vline(it['x0'] - 0.5, BLUE)
            cv.vline(it['x1'] + 0.5, BLUE)
        for off, (ink, items, moved, changed) in zip(offsets, moved_all):
            for a in changed:
                cv.rect(a['x0'], a['y0'], a['x1'], a['y1'], AMBER)
            for a, b in moved:
                cv.rect(b['x0'], b['y0'] + off, b['x1'], b['y1'] + off, RED, pad=2)
        cv.save(out)
    return total


def pitch_spec(text):
    fields = text.split(':')
    try:
        start, count = map(int, fields[:2])
        widths = tuple(map(float, fields[2:]))
        if start >= 0 and count >= 2 and len(widths) in (1, 2) and all(0 < n < 4096 for n in widths):
            return (start, count, *widths)
    except ValueError:
        pass
    raise argparse.ArgumentTypeError('use FIRST:COUNT:STEP[:MAX_INK_WIDTH]')


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('mode', choices=['bar', 'list', 'stable'])
    p.add_argument('images', nargs='+')
    p.add_argument('--crop', help='X,Y,W,H inside the image, or "popup" (list)')
    p.add_argument('--gap', type=int, default=0, help='blank columns that still join one item (bar 6, list 8)')
    p.add_argument('--vgap', type=int, default=3, help='blank rows that still join one text row (list)')
    p.add_argument('--thresh', type=int, default=40)
    p.add_argument('--centre-y', type=float)
    p.add_argument('--pitch', type=pitch_spec, action='append', default=[], help='bar grid: FIRST:COUNT:STEP[:MAX_INK_WIDTH]')
    lines = p.add_mutually_exclusive_group()
    lines.add_argument('--popup-lines', action='store_true', help='use the RSHELL popup columns in DESIGN.md')
    lines.add_argument('--start-lines', type=float, metavar='SCALE', help='use the RSHELL Start menu columns in DESIGN.md')
    p.add_argument('--vary', nargs=2, type=int, metavar=('X0', 'X1'), help='require changes inside one stable-test range and no change outside')
    p.add_argument('--out', help='overlay PNG with the guides')
    p.add_argument('--scale', type=int, default=3)
    args = sys.argv[1:]
    # Keep the original IMAGE --mode list invocation working.
    if args and not args[0].startswith("-") and args[0] not in ("bar", "list", "stable"):
        mode = "bar"
        if "--mode" in args:
            i = args.index("--mode")
            if i + 1 >= len(args):
                p.error("--mode expects a value")
            mode = args[i + 1]
            del args[i:i + 2]
        args.insert(0, mode)
    a = p.parse_args(args)
    if not 1 <= a.scale <= 8:
        p.error("--scale must be between 1 and 8")
    if (a.mode == "stable" and len(a.images) < 2) or (a.mode != "stable" and len(a.images) != 1):
        p.error("stable needs at least two images; bar and list need one")
    if a.start_lines is not None and not 0.75 <= a.start_lines <= 1.25:
        p.error('--start-lines expects a scale between 0.75 and 1.25')
    if a.mode == 'stable':
        return 1 if stable(a.images, a.crop, a.thresh, a.gap or 6, a.out, a.scale, a.vary) else 0
    rows = crop(read_png(a.images[0]), a.crop)
    ink = Ink(rows, a.thresh)
    if a.mode == 'bar':
        items, guides, misses, cy, soft = bar_report(ink, a.gap or 6, a.centre_y, a.pitch)
        if a.out:
            bar_overlay(rows, items, guides, misses, cy, soft, a.scale, a.out)
    else:
        items, lead, trail, centres, misses, soft = list_report(ink, a.gap or 8, a.vgap, a.popup_lines, a.start_lines)
        if a.out:
            list_overlay(rows, items, lead, trail, centres, misses, soft, a.scale, a.out)
    return 1 if misses else 0


if __name__ == '__main__':
    try:
        sys.exit(main())
    except (ValueError, OSError, AssertionError, struct.error, zlib.error) as err:
        print(f"gridlines: {err}", file=sys.stderr)
        sys.exit(2)
