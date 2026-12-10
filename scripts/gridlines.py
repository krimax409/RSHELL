#!/usr/bin/env python3
"""Gridlines probe for GPUI screenshots: the `probe.js` of the gridlines skill, for UIs
that have no DOM to measure. Reads a PNG (from `bgwl shot` / grim), finds the ink of
every item against the background, and reports the lines items sit on and the ones
that miss them. Pure Python: no PIL on this machine.

  scripts/gridlines.py IMAGE [--crop X,Y,W,H] [--mode bar|list] [--out OVERLAY.png]

bar   One row of items (the taskbar, a header strip). Lists every item left to right with
      its ink box, the gap to the previous item and how far its vertical centre is off the
      region's centre line (--centre-y, default the middle).
list  Stacked rows (a menu, a list). Splits the region into text rows, each row into
      items, clusters the items' left edges into lines (number column, icon column, label
      line, ...) and right edges into trailing lines, then prints every edge that is 2-3 px
      off its line (MISS). Hover off: an accent frame counts as ink.

Ink is any pixel more than --thresh away from its row's most common colour, so a header
strip on another background still measures its text, and a boxed control (a filled pill)
is measured as its box. Edges are ink edges, so 0-1 px is glyph side bearing, 2 px or
more is a miss (the skill's rule).
"""

import argparse
import struct
import sys
import zlib
from collections import Counter


def read_png(path):
    data = open(path, 'rb').read()
    assert data[:8] == b'\x89PNG\r\n\x1a\n', 'not a PNG'
    pos, idat, w = 8, b'', 0
    while pos < len(data):
        n, kind = struct.unpack('>I4s', data[pos:pos + 8])
        body = data[pos + 8:pos + 8 + n]
        pos += 12 + n
        if kind == b'IHDR':
            w, h, depth, ctype, _, _, interlace = struct.unpack('>IIBBBBB', body)
            assert depth == 8 and ctype in (2, 6) and interlace == 0, 'need 8-bit RGB(A), not interlaced'
            bpp = 3 if ctype == 2 else 4
        elif kind == b'IDAT':
            idat += body
        elif kind == b'IEND':
            break
    raw = zlib.decompress(idat)
    stride = w * bpp
    rows, prev, i = [], bytearray(stride), 0
    for _ in range(h):
        f = raw[i]
        line = bytearray(raw[i + 1:i + 1 + stride])
        i += 1 + stride
        for x in range(stride):
            a = line[x - bpp] if x >= bpp else 0
            b = prev[x]
            c = prev[x - bpp] if x >= bpp else 0
            if f == 1:
                line[x] = (line[x] + a) & 255
            elif f == 2:
                line[x] = (line[x] + b) & 255
            elif f == 3:
                line[x] = (line[x] + (a + b) // 2) & 255
            elif f == 4:
                p = a + b - c
                pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                line[x] = (line[x] + (a if pa <= pb and pa <= pc else b if pb <= pc else c)) & 255
        rows.append([tuple(line[x * bpp:x * bpp + 3]) for x in range(w)])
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


def ink_mask(rows, thresh):
    mask = []
    for row in rows:
        bg = Counter(row).most_common(1)[0][0]
        mask.append([max(abs(p[0] - bg[0]), abs(p[1] - bg[1]), abs(p[2] - bg[2])) > thresh for p in row])
    return mask


def runs(flags, gap):
    """[start, end] runs of true flags, joining runs separated by fewer than `gap` falses."""
    out = []
    for i, f in enumerate(flags):
        if not f:
            continue
        if out and i - out[-1][1] - 1 < gap:
            out[-1][1] = i
        else:
            out.append([i, i])
    return out


def item(mask, x0, x1, y0, y1):
    ys = [y for y in range(y0, y1 + 1) if any(mask[y][x0:x1 + 1])]
    return {'x0': x0, 'x1': x1, 'y0': ys[0], 'y1': ys[-1]}


def clusters(values, tol=3):
    """Groups values within `tol` of the previous one; the line is the group's mode."""
    groups = []
    for v in sorted(values):
        if groups and v - groups[-1][-1] <= tol:
            groups[-1].append(v)
        else:
            groups.append([v])
    return [(Counter(g).most_common(1)[0][0], g) for g in groups]


def bar_report(mask, gap, centre_y):
    h, w = len(mask), len(mask[0])
    cols = [any(mask[y][x] for y in range(h)) for x in range(w)]
    items = [item(mask, a, b, 0, h - 1) for a, b in runs(cols, gap)]
    cy = (h - 1) / 2 if centre_y is None else centre_y
    print(f'## bar  w{w} h{h}  centre line y{cy:g}  (tracked caps split at their letter gaps: read them from the overlay)')
    print(f'   lead {items[0]["x0"] if items else "-"}px  trailing {w - 1 - items[-1]["x1"] if items else "-"}px')
    prev = None
    for i, it in enumerate(items):
        c = (it['y0'] + it['y1']) / 2
        off = c - cy
        flag = '  MISS vertical-centre' if abs(off) >= 1.5 else ''
        g = '' if prev is None else f'gap {it["x0"] - prev["x1"] - 1:3d}'
        print(f'   {i:02d} x{it["x0"]:5d}..{it["x1"]:<5d} w{it["x1"] - it["x0"] + 1:3d}  y{it["y0"]:3d}..{it["y1"]:<3d} centre {off:+5.1f}  {g}{flag}')
        prev = it
    return items, [], []


def list_report(mask, gap, vgap):
    h, w = len(mask), len(mask[0])
    bands = runs([any(r) for r in mask], vgap)
    rows = []
    for y0, y1 in bands:
        cols = [any(mask[y][x] for y in range(y0, y1 + 1)) for x in range(w)]
        rows.append([item(mask, a, b, y0, y1) for a, b in runs(cols, gap)])
    # Only the first items of a row make columns (number, icon, label); later words of a
    # label would add noise.
    lead = clusters([it['x0'] for r in rows for it in r[:3]])
    trail = clusters([r[-1]['x1'] for r in rows if r])
    lead_lines = [(line, g) for line, g in lead if len(g) >= 2]
    trail_lines = [(line, g) for line, g in trail if len(g) >= 2]
    print(f'## list  w{w} h{h}  rows {len(rows)}')
    print('   lead lines   ' + '  '.join(f'{l}px(x{len(g)}{" spread " + str(g[0]) + ".." + str(g[-1]) if g[0] != g[-1] else ""})' for l, g in lead_lines))
    print('   trail lines  ' + '  '.join(f'{w - 1 - l}px from right(x{len(g)})' for l, g in trail_lines))
    misses = []
    for r, (y0, y1) in zip(rows, bands):
        desc = ' '.join(f'[{it["x0"]}..{it["x1"]} c{(it["y0"] + it["y1"]) / 2 - (y0 + y1) / 2:+.1f}]' for it in r[:4])
        print(f'   y{y0:4d}..{y1:<4d} {desc}')
        for it in r[:3]:
            for line, g in lead_lines:
                if 2 <= abs(it['x0'] - line) <= 3:
                    misses.append(it)
                    print(f'   MISS y{y0} leading: {it["x0"]}px vs {line}px')
    return [it for r in rows for it in r], [l for l, _ in lead_lines], [l for l, _ in trail_lines]


def overlay(rows, items, lead, trail, scale, path, centre_y=None):
    out = []
    for row in rows:
        line = [px for px in row for _ in range(scale)]
        out.extend([list(line) for _ in range(scale)])
    H, W = len(out), len(out[0])

    def vline(x, colour):
        for y in range(0, H, 2):
            out[y][x * scale] = colour

    for x in lead:
        vline(x, (255, 40, 40))
    for x in trail:
        vline(x, (60, 140, 255))
    if centre_y is not None:
        for x in range(0, W, 2):
            out[int(centre_y * scale + scale / 2)][x] = (255, 40, 40)
    for it in items:
        for x in range(it['x0'] * scale, (it['x1'] + 1) * scale):
            out[it['y0'] * scale][x] = out[(it['y1'] + 1) * scale - 1][x] = (255, 170, 0)
        for y in range(it['y0'] * scale, (it['y1'] + 1) * scale):
            out[y][it['x0'] * scale] = out[y][(it['x1'] + 1) * scale - 1] = (255, 170, 0)
    write_png(path, out)


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('image')
    p.add_argument('--crop', help='X,Y,W,H inside the image, or "popup" for a popup on the plain headless desktop')
    p.add_argument('--mode', choices=['bar', 'list'], default='bar')
    p.add_argument('--gap', type=int, default=0, help='blank columns that still join one item (bar 6, list 8)')
    p.add_argument('--vgap', type=int, default=3, help='blank rows that still join one text row')
    p.add_argument('--thresh', type=int, default=40)
    p.add_argument('--centre-y', type=float)
    p.add_argument('--out', help='overlay PNG with the guides')
    p.add_argument('--scale', type=int, default=3)
    a = p.parse_args()
    rows = read_png(a.image)
    if a.crop == 'popup':
        # A popup on the plain headless desktop: the box of everything not the desktop's
        # colour, inside its 1 px frame.
        bg = rows[0][0]
        ys = [y for y, r in enumerate(rows) if any(p != bg for p in r)]
        xs = [x for x in range(len(rows[0])) if any(rows[y][x] != bg for y in ys)]
        x, y, w, h = xs[0] + 1, ys[0] + 1, xs[-1] - xs[0] - 1, ys[-1] - ys[0] - 1
        print(f'popup at x{xs[0]} y{ys[0]} {w + 2}x{h + 2}; inside the frame from here on')
        rows = [r[x:x + w] for r in rows[y:y + h]]
    elif a.crop:
        x, y, w, h = map(int, a.crop.split(','))
        rows = [r[x:x + w] for r in rows[y:y + h]]
    mask = ink_mask(rows, a.thresh)
    if a.mode == 'bar':
        items, lead, trail = bar_report(mask, a.gap or 6, a.centre_y)
        cy = (len(rows) - 1) / 2 if a.centre_y is None else a.centre_y
    else:
        items, lead, trail = list_report(mask, a.gap or 8, a.vgap)
        cy = None
    if a.out:
        overlay(rows, items, lead, trail, a.scale, a.out, cy)


if __name__ == '__main__':
    sys.exit(main())
