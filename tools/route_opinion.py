#!/usr/bin/env python3
"""A second opinion on planned routes: GDAL reads the charts, this looks along
every route for what would stop the boat. It shares nothing with Manx.

  pip install pyogrio shapely numpy
  tools/route_opinion.py ask CHARTS N SEED > asks.txt
  MANX_PLANS=asks.txt MANX_PLANS_OUT=routes.txt MANX_CHARTS=CHARTS \\
      cargo test --release --lib -- --ignored plans_asked_for
  tools/route_opinion.py check CHARTS routes.txt

One ask a line: start lat lon, finish lat lon, draft, mast height."""
import collections, glob, json, math, os, random, sys
import numpy as np, pyogrio, shapely, shapely.ops
from pyogrio.raw import read
from shapely import STRtree, from_wkb
from shapely.geometry import LineString, Point

LAYERS = ("DEPARE DRGARE LNDARE UNSARE WRECKS OBSTRN UWTROC PONTON DAMCON SLCONS FLODOC HULKES DYKCON CAUSWY GATCON "
          "PYLONS PILPNT OFSPLF OILBAR LOGPON MARCUL BRIDGE CBLOHD PIPOHD CONVYR RESARE LNDMRK MORFAC M_COVR").split()
UKC, AIR = 0.5, 0.5   # kept under the keel and over the mast
END_M = 200           # the quay at either end is not looked at

def codes(v):
    if v is None or isinstance(v, float) and math.isnan(v): return set()
    return {int(x) for x in str(v if not isinstance(v, (list, np.ndarray)) else ','.join(map(str, v))).replace('(', '').split(',') if x.strip().lstrip('-').isdigit()}

def num(v):
    try: f = float(v)
    except (TypeError, ValueError): return None
    return None if math.isnan(f) else f

class Cell:
    def __init__(s, path):
        s.name = os.path.basename(path)[:-4]
        have = {l[0] for l in pyogrio.list_layers(path)}
        meta, _, _, f = read(path, layer='DSID', read_geometry=False)
        s.scale = int(f[list(meta['fields']).index('DSPM_CSCL')][0])
        s.cover, s.objects = None, []
        for layer in LAYERS:
            if layer not in have: continue
            meta, _, geo, f = read(path, layer=layer)
            names = list(meta['fields'])
            for i, wkb in enumerate(geo):
                if wkb is None: continue
                a = {n: f[j][i] for j, n in enumerate(names)}
                g = from_wkb(wkb)
                if layer == 'M_COVR':
                    if 1 in codes(a['CATCOV']): s.cover = g if s.cover is None else s.cover.union(g)
                else: s.objects.append((layer, a, g))
        s.tree = STRtree([o[2] for o in s.objects])

def danger(layer, a, draft, mast):
    """Why this object stops the boat, or nothing."""
    need = draft + UKC
    if layer in ('DEPARE', 'DRGARE'):
        d = num(a.get('DRVAL1'))
        return None if d is not None and d >= need else f'{layer} {d} m'
    if layer in ('WRECKS', 'OBSTRN', 'UWTROC'):
        d = num(a.get('VALSOU'))
        dry = codes(a.get('WATLEV')) & {1, 2, 4, 5}
        shows = layer == 'WRECKS' and codes(a.get('CATWRK')) & {2, 4, 5}
        return None if d is not None and d >= need and not dry and not shows else f'{layer} {d} m'
    if layer == 'BRIDGE':
        h = num(a.get('VERCLR')); h = num(a.get('VERCCL')) if h is None else h
        if h is not None and h >= mast + AIR: return None
        up = num(a.get('VERCOP'))
        if codes(a.get('CATBRG')) & {2, 3, 4, 5, 7} and (up is None or up >= mast + AIR): return None
        return f'BRIDGE {h} m'
    if layer in ('CBLOHD', 'PIPOHD', 'CONVYR'):
        h = num(a.get('VERCSA')); h = num(a.get('VERCLR')) if h is None else h
        return None if h is not None and h >= mast + AIR else f'{layer} {h} m'
    if layer == 'RESARE': return 'closed area' if 7 in codes(a.get('RESTRN')) else None
    if layer == 'LNDMRK': return 'wind turbine' if codes(a.get('CATLMK')) & {18, 19} else None
    if layer == 'MORFAC' and 7 in codes(a.get('CATMOR')): return None
    return layer

def load(charts):
    cells = [Cell(p) for p in sorted(glob.glob(charts + '/**/*.000', recursive=True))]
    cells = [c for c in cells if c.cover is not None]
    return sorted(cells, key=lambda c: c.scale), STRtree([c.cover for c in sorted(cells, key=lambda c: c.scale)])

def stretches(line, cells, tree):
    """The parts of the line and the charts that show each best."""
    left, near = line, sorted(tree.query(line))
    for scale in sorted({cells[i].scale for i in near}):
        covered = None
        for i in near:
            if cells[i].scale != scale: continue
            part = left.intersection(cells[i].cover)
            if not part.is_empty and part.length > 0:
                yield part, cells[i]
                covered = cells[i].cover if covered is None else covered.union(cells[i].cover)
        if covered is not None: left = left.difference(covered)
        if left.is_empty: return
    if left.length > 0: yield left, None

def check(charts, routes):
    cells, tree = load(charts)
    n = legs = 0; found = collections.Counter()
    for no, raw in enumerate(open(routes)):
        r = json.loads(raw)
        if not r.get('points'): found['no route'] += 1; continue
        n += 1
        pts = [(lon, lat) for lat, lon in r['points']]
        kx, ky = 111320 * math.cos(math.radians(pts[0][1])), 111320
        metres = lambda p, q: math.hypot((p[0] - q[0]) * kx, (p[1] - q[1]) * ky)
        said = set()
        for a, b in zip(pts, pts[1:]):
            legs += 1
            for part, cell in stretches(LineString([a, b]), cells, tree):
                if cell is None:
                    c = part.centroid; if_far = min(metres((c.x, c.y), pts[0]), metres((c.x, c.y), pts[-1]))
                    if part.length * ky > 5 and if_far > END_M: said.add(('no chart', '', 0, 0, round(c.y, 5), round(c.x, 5), round(part.length * ky)))
                    continue
                for i in cell.tree.query(part.buffer(12 / ky)):
                    layer, at, g = cell.objects[i]
                    why = danger(layer, at, r['draft'], r['mast'])
                    if not why: continue
                    hit = part.intersection(g)
                    if g.geom_type in ('Point', 'MultiPoint'):
                        # Nearer than the nine metres always kept.
                        near = shapely.ops.nearest_points(g, part)
                        gap = metres((near[0].x, near[0].y), (near[1].x, near[1].y))
                        if gap > 8: continue
                        spot, much = near[0], gap
                    elif hit.is_empty: continue
                    else: spot, much = hit.representative_point(), hit.length * ky
                    if min(metres((spot.x, spot.y), pts[0]), metres((spot.x, spot.y), pts[-1])) < END_M: continue
                    said.add((why, cell.name, cell.scale, int(at['RCID']), round(spot.y, 5), round(spot.x, 5), round(much, 1)))
        for s in sorted(said):
            found[s[0].split()[0]] += 1
            print(f'route {no} draft {r["draft"]} mast {r["mast"]}:', *s, '|', '; '.join(w[:60] for w in r['warnings']))
    print(f'{n} routes, {legs} legs;', dict(found))
    return sum(v for k, v in found.items() if k != 'no route')

def ask(charts, n, seed):
    cells, tree = load(charts); rnd = random.Random(seed); out = 0
    def water(box):
        for _ in range(50):
            p = Point(rnd.uniform(box[0], box[2]), rnd.uniform(box[1], box[3]))
            for i in sorted(tree.query(p, 'intersects')):
                at = [cells[i].objects[j] for j in cells[i].tree.query(p, 'intersects')]
                if any(o[0] in ('DEPARE', 'DRGARE') and (num(o[1]['DRVAL1']) or -1) >= 3 for o in at): return p
                break
        return None
    harbours = [c for c in cells if c.scale <= 50000]
    while out < n:
        a = water(rnd.choice(harbours).cover.bounds)
        if a is None: continue
        reach = rnd.choice([.03, .08, .08, .2, .2, .6])
        b = water((a.x - reach, a.y - reach, a.x + reach, a.y + reach))
        if b is None: continue
        print(a.y, a.x, b.y, b.x, rnd.choice([.6, 1.2, 1.8, 2.4, 3.5]), rnd.choice([0, 4, 10, 16, 22, 30])); out += 1

if __name__ == '__main__':
    if sys.argv[1] == 'ask': ask(sys.argv[2], int(sys.argv[3]), int(sys.argv[4]))
    else: sys.exit(1 if check(sys.argv[2], sys.argv[3]) else 0)
