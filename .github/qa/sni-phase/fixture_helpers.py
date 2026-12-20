import hashlib
from bench_classic_parity import BASE_REGIONS, H, W, rectangle
from ui_lab import pointer_command

BAR = rectangle(BASE_REGIONS["bar"])

COLORS = ((117,194,181), (146,171,239), (242,190,109), (202,153,214))

def fingerprints(rows,scale,colors=COLORS):
    result = []
    for color in colors:
        coords = [(x,y) for y, row in enumerate(rows) for x, pixel in enumerate(row)
                  if pixel[:3] == color]
        if len(coords) < 10:
            return None
        xs, ys = zip(*coords)
        if max(xs)-min(xs) > 24*scale or max(ys)-min(ys) > 24*scale:
            return None
        # The bounding box must really belong to one small, separate tray cell.
        h = hashlib.sha256(";".join(f"{x},{y}" for x,y in coords).encode("ascii")).hexdigest()
        bounds = [min(xs),min(ys),max(xs),max(ys)]
        cx, cy = (bounds[0]+bounds[2])//2, (bounds[1]+bounds[3])//2
        radius = round(10*scale)
        x0, x1 = max(0,cx-radius), min(len(rows[0]),cx+radius+1)
        y0, y1 = max(0,cy-radius), min(len(rows),cy+radius+1)
        rgba = bytes(c for row in rows[y0:y1] for px in row[x0:x1] for c in px)
        result.append(dict(rgb=color, count=len(coords), box=bounds, sha256=h,
                           crop_px=[x0,y0,x1-x0,y1-y0],
                           full_rgba_sha256=hashlib.sha256(rgba).hexdigest()))
    if len({tuple(r["box"]) for r in result}) != len(colors):
        return None
    return result
