//! The navigability raster and the search over it.
//!
//! §6.7's three spatial structures collapse to two here: the boolean raster
//! and the distance-to-hazard field, both on one grid in global Mercator
//! metres. The spec's third structure — an R-tree for segment-vs-obstacle
//! tests — is deliberately not built: the raster *is* the quilt (finer charts
//! overwrite coarser inside their own coverage), and a segment test against a
//! separate feature index would disagree with it exactly where quilting
//! matters. Segments are tested against the raster by supercover traversal,
//! which cannot miss a cell the rasterizer marked. Rasterization itself is
//! conservative: triangle interiors by centre-in-triangle, plus every
//! triangle *edge* stamped as a segment, so a sliver thinner than a cell
//! still blocks the cells it passes through.
//!
//! Distances are chamfer 3-4 — the spec says start there and MEASURE; the
//! build logs its cost so the Felzenszwalb upgrade is a decision, not a hunch.
//!
//! ## Tiles
//!
//! Cells live in 64×64 tiles (§4.9: "tiles + adaptive resolution"). A dense
//! grid has every tile; a sparse one ([`Grid::sparse`]) only those a caller
//! asks for — the fine corridor around a route — and a cell in a missing tile
//! is closed, uncharted and at distance 0 from a hazard. The search's own
//! working arrays ([`CellMap`]) are tiled the same way and allocated as the
//! search reaches them, so memory follows the water searched, not the box.
//!
//! ## Strict and loose
//!
//! Every hard stamp sets the *strict* flag: interiors by cell centre plus the
//! supercover of every edge. Only the centre-sampled part (and line and point
//! features, which are thin real obstacles) also sets the *loose* flag. The
//! coarse pass of a two-level plan searches the loose raster, where a channel
//! narrower than a couple of cells survives the erosion of its two shores;
//! the route itself only ever comes from a strict search.

/// Cells per tile side, and its shift.
const TILE_SHIFT: usize = 6;
const TILE: usize = 1 << TILE_SHIFT;
const TILE_CELLS: usize = TILE * TILE;

/// The strict hard flag: anything touches the cell.
const STRICT: u8 = 1;
/// The loose hard flag: a hazard covers the cell's centre.
const LOOSE: u8 = 2;
/// Closed by something an opening bridge does not move ([`Grid::hold`]).
const HELD: u8 = 4;
/// Only for the length of a [`Grid::cover`]: keep what is stamped here.
const KEEP: u8 = 8;
/// In an area the chart asks care in ([`Grid::care`]).
const CARE: u8 = 16;

/// What a chart vouches for: its coverage, as triangles.
pub struct Coverage {
    pub triangles: Vec<[[f64; 2]; 3]>,
    /// The edges that belong to one triangle only: where it ends.
    rim: Vec<[[f64; 2]; 2]>,
    min: [f64; 2],
    max: [f64; 2],
}

impl Coverage {
    pub fn new(triangles: Vec<[[f64; 2]; 3]>) -> Self {
        let key = |p: [f64; 2]| p.map(|v| (v * 100.0).round() as i64);
        let mut edges = std::collections::HashMap::<_, (u32, [[f64; 2]; 2])>::new();
        let mut seen = std::collections::HashSet::new();
        for t in &triangles {
            // The same area stated twice still ends where it ends.
            let mut corners = t.map(key);
            corners.sort();
            if !seen.insert(corners) {
                continue;
            }
            for (a, b) in [(t[0], t[1]), (t[1], t[2]), (t[2], t[0])] {
                let (ka, kb) = (key(a), key(b));
                edges.entry((ka.min(kb), ka.max(kb))).or_insert((0, [a, b])).0 += 1;
            }
        }
        let rim = edges.into_values().filter(|(n, _)| *n == 1).map(|(_, e)| e).collect();
        let of = |i: usize, f: fn(f64, f64) -> f64, from: f64| {
            triangles.iter().flatten().map(|p| p[i]).fold(from, f)
        };
        let min = [of(0, f64::min, f64::MAX), of(1, f64::min, f64::MAX)];
        let max = [of(0, f64::max, f64::MIN), of(1, f64::max, f64::MIN)];
        Self { triangles, rim, min, max }
    }

    /// Is `p` inside, or as good as: neighbours whose limits were rounded
    /// apart leave a slit between them that is nobody's water.
    fn holds(&self, p: [f64; 2]) -> bool {
        const SLIT_M: f64 = 1.5;
        (0..2).all(|i| (self.min[i] - SLIT_M..=self.max[i] + SLIT_M).contains(&p[i]))
            && [[0.0, 0.0], [SLIT_M, 0.0], [-SLIT_M, 0.0], [0.0, SLIT_M], [0.0, -SLIT_M]].iter().any(|d| {
                self.triangles.iter().any(|t| point_in_triangle([p[0] + d[0], p[1] + d[1]], *t))
            })
    }
}

struct Tile {
    /// [`STRICT`] | [`LOOSE`].
    blocked: Vec<u8>,
    /// Additive soft-cost units (0..=255) per cell.
    soft: Vec<u8>,
    /// Metres to the nearest strictly blocked cell, after [`Grid::finalize`].
    dist: Vec<f32>,
    /// Some chart's coverage reaches this cell. Outside every chart the
    /// grid is closed, and saying *why* an end cannot be reached ("outside
    /// your charts") needs to tell that apart from land.
    covered: Vec<bool>,
}

impl Tile {
    fn new() -> Box<Self> {
        Box::new(Self {
            blocked: vec![0; TILE_CELLS],
            soft: vec![0; TILE_CELLS],
            dist: vec![0.0; TILE_CELLS],
            covered: vec![false; TILE_CELLS],
        })
    }
}

/// A bridge the boat does not fit under, exactly as charted (Mercator).
#[derive(Debug, Clone, Default)]
pub struct LowBridge {
    pub triangles: Vec<[[f64; 2]; 3]>,
    pub lines: Vec<[[f64; 2]; 2]>,
}

impl LowBridge {
    fn covers(&self, p: [f64; 2]) -> bool {
        self.triangles.iter().any(|&t| point_in_triangle(p, t))
    }

    fn crosses(&self, way: &[[f64; 2]; 2]) -> bool {
        let edges = self.triangles.iter().flat_map(|t| [[t[0], t[1]], [t[1], t[2]], [t[2], t[0]]]);
        edges.chain(self.lines.iter().copied()).any(|e| super::locks::cross(way[0], way[1], e[0], e[1]))
    }
}

/// One routing grid.
pub struct Grid {
    /// Mercator metres of the south-west corner of cell (0,0).
    pub origin: [f64; 2],
    /// Metres per cell.
    pub res: f64,
    pub w: usize,
    pub h: usize,
    /// Tiles across and up.
    tw: usize,
    th: usize,
    /// Row-major; `None` is a tile the grid does not hold.
    tiles: Vec<Option<Box<Tile>>>,
    /// Centres of the opening bridge spans carved open by
    /// [`Grid::open_gate`], Mercator. A search fades its offing near them,
    /// as near its ends: a 30 m opening has no room for one.
    pub gates: Vec<[f64; 2]>,
    /// Those spans, each a line along its deck, Mercator.
    pub bridges: Vec<[[f64; 2]; 2]>,
    /// What is stamped now stays when a bridge is opened over it: a rock, a
    /// shoal, a cable.
    pub hold: bool,
    /// Under [`hold`](Self::hold), the cells an area only touches are held
    /// as well: an obstruction smaller than a cell is still in the way.
    pub hold_edges: bool,
    /// What is stamped now is an area the chart asks care in: the route may
    /// cross it, and says so.
    pub care: bool,
    /// Bridges the chart gives only a point for, and whether they open.
    pub spots: Vec<([f64; 2], bool)>,
    /// The gates of the locks opened by `locks::open_locks`, each a line
    /// across its chamber, Mercator.
    pub locks: Vec<[[f64; 2]; 2]>,
    /// The first and last row of a band cut off by [`Grid::split`]; every
    /// row otherwise.
    rows: (i64, i64),
}

/// Cap on held cells: past this the grid coarsens itself rather than eating
/// gigabytes. 12M cells is about 200 MB with the search's own arrays —
/// within a Raspberry Pi 5's means, and seconds to fill.
const MAX_CELLS: usize = 12_000_000;

/// A value per cell, in tiles allocated on first write — the search's
/// scores, parents and flood marks. Unwritten cells read as `fill`.
pub struct CellMap<T: Copy> {
    tw: usize,
    fill: T,
    tiles: Vec<Option<Box<[T]>>>,
}

impl<T: Copy> CellMap<T> {
    pub fn new(grid: &Grid, fill: T) -> Self {
        let mut tiles = Vec::new();
        tiles.resize_with(grid.tw * grid.th, || None);
        Self { tw: grid.tw, fill, tiles }
    }

    pub fn get(&self, x: usize, y: usize) -> T {
        match &self.tiles[(y >> TILE_SHIFT) * self.tw + (x >> TILE_SHIFT)] {
            Some(t) => t[(y & (TILE - 1)) * TILE + (x & (TILE - 1))],
            None => self.fill,
        }
    }

    pub fn set(&mut self, x: usize, y: usize, v: T) {
        let fill = self.fill;
        let t = self.tiles[(y >> TILE_SHIFT) * self.tw + (x >> TILE_SHIFT)]
            .get_or_insert_with(|| vec![fill; TILE_CELLS].into_boxed_slice());
        t[(y & (TILE - 1)) * TILE + (x & (TILE - 1))] = v;
    }
}

impl Grid {
    /// A grid covering `min..max` (Mercator metres) at `res`, every tile
    /// held, coarsened if the area demands it.
    pub fn new(min: [f64; 2], max: [f64; 2], res_m: f64) -> Self {
        Self::build(min, max, res_m, |tw, th, _| vec![true; tw * th])
    }

    /// A grid over `min..max` holding only the tiles within `radius` of
    /// `points` (Mercator) — a corridor round a route. Everything else is
    /// closed. Coarsened, like [`Grid::new`], if the corridor holds more
    /// than the cell budget. `points` must be closer together than a tile.
    pub fn corridor(
        min: [f64; 2],
        max: [f64; 2],
        res_m: f64,
        points: &[[f64; 2]],
        radius: f64,
    ) -> Self {
        Self::build(min, max, res_m, |tw, th, side| {
            let mut wanted = vec![false; tw * th];
            let tile = |v: f64, lo: f64, n: usize| {
                (((v - lo) / side).floor().max(0.0) as usize).min(n - 1)
            };
            for p in points {
                let (x0, x1) = (tile(p[0] - radius, min[0], tw), tile(p[0] + radius, min[0], tw));
                let (y0, y1) = (tile(p[1] - radius, min[1], th), tile(p[1] + radius, min[1], th));
                for ty in y0..=y1 {
                    for tx in x0..=x1 {
                        wanted[ty * tw + tx] = true;
                    }
                }
            }
            wanted
        })
    }

    /// `want(tw, th, tile side in metres)` says which tiles to hold.
    fn build(
        min: [f64; 2],
        max: [f64; 2],
        res_m: f64,
        want: impl Fn(usize, usize, f64) -> Vec<bool>,
    ) -> Self {
        let span = [max[0] - min[0], max[1] - min[1]];
        let mut res = res_m.max(1.0);
        loop {
            let w = (span[0] / res).ceil() as usize + 1;
            let h = (span[1] / res).ceil() as usize + 1;
            let (tw, th) = (w.div_ceil(TILE), h.div_ceil(TILE));
            let wanted = want(tw, th, TILE as f64 * res);
            let held = wanted.iter().filter(|&&k| k).count() * TILE_CELLS;
            // Cell indices travel as u32 through the search.
            if held <= MAX_CELLS && tw * th * TILE_CELLS < u32::MAX as usize {
                if res != res_m {
                    log::warn!(
                        "routing grid coarsened {res_m:.0} m → {res:.0} m to fit {w}×{h}"
                    );
                }
                let tiles = wanted.into_iter().map(|k| k.then(Tile::new)).collect();
                return Self { origin: min, res, w, h, tw, th, tiles, gates: Vec::new(), bridges: Vec::new(), hold: false, hold_edges: false, care: false, spots: Vec::new(), locks: Vec::new(), rows: (0, i64::MAX) };
            }
            res *= 1.5;
        }
    }

    /// The tile holding a cell, and the cell's index in it.
    #[inline]
    fn at(&self, x: usize, y: usize) -> Option<(&Tile, usize)> {
        self.tiles[(y >> TILE_SHIFT) * self.tw + (x >> TILE_SHIFT)]
            .as_deref()
            .map(|t| (t, (y & (TILE - 1)) * TILE + (x & (TILE - 1))))
    }

    #[inline]
    fn at_mut(&mut self, x: i64, y: i64) -> Option<(&mut Tile, usize)> {
        if x < 0 || y < 0 || x as usize >= self.w || y as usize >= self.h {
            return None;
        }
        let (x, y) = (x as usize, y as usize);
        self.tiles[(y >> TILE_SHIFT) * self.tw + (x >> TILE_SHIFT)]
            .as_deref_mut()
            .map(|t| (t, (y & (TILE - 1)) * TILE + (x & (TILE - 1))))
    }

    /// Does the grid hold this cell's tile?
    pub fn holds(&self, x: usize, y: usize) -> bool {
        self.at(x, y).is_some()
    }

    /// Mark every held cell as an obstacle: the start state of a grid on
    /// which only charted coverage is water.
    pub fn close_all(&mut self) {
        for t in self.tiles.iter_mut().flatten() {
            t.blocked.fill(STRICT | LOOSE);
        }
    }

    /// Move the tiles into `n` bands of rows, each a grid of its own with the
    /// same cells, so that as many threads can stamp the same charts at once.
    /// [`join`](Self::join) puts them back.
    pub fn split(&mut self, n: usize) -> Vec<Grid> {
        let held = self.tiles.iter().flatten().count();
        let share = held.div_ceil(n.max(1)).max(1);
        let mut bands: Vec<Grid> = Vec::new();
        let mut taken = usize::MAX;
        for ty in 0..self.th {
            let row = (ty * TILE) as i64;
            if taken >= share {
                let mut tiles = Vec::new();
                tiles.resize_with(self.tiles.len(), || None);
                bands.push(Grid { tiles, gates: Vec::new(), bridges: Vec::new(), locks: Vec::new(), spots: Vec::new(), rows: (row, row), ..*self });
                taken = 0;
            }
            let band = bands.last_mut().unwrap();
            band.rows.1 = row + TILE as i64 - 1;
            for i in ty * self.tw..(ty + 1) * self.tw {
                band.tiles[i] = self.tiles[i].take();
                taken += band.tiles[i].is_some() as usize;
            }
        }
        bands
    }

    pub fn join(&mut self, bands: Vec<Grid>) {
        for band in bands {
            for (mine, theirs) in self.tiles.iter_mut().zip(band.tiles) {
                if theirs.is_some() {
                    *mine = theirs;
                }
            }
        }
    }

    /// The cell containing a Mercator position, if it is on the grid.
    pub fn cell_of(&self, p: [f64; 2]) -> Option<(usize, usize)> {
        let x = ((p[0] - self.origin[0]) / self.res).floor();
        let y = ((p[1] - self.origin[1]) / self.res).floor();
        (x >= 0.0 && y >= 0.0 && (x as usize) < self.w && (y as usize) < self.h)
            .then(|| (x as usize, y as usize))
    }

    /// The Mercator centre of a cell.
    pub fn centre(&self, x: usize, y: usize) -> [f64; 2] {
        [
            self.origin[0] + (x as f64 + 0.5) * self.res,
            self.origin[1] + (y as f64 + 0.5) * self.res,
        ]
    }

    /// Strictly blocked: anything the chart forbids touches the cell. A cell
    /// the grid does not hold is blocked.
    pub fn is_blocked(&self, x: usize, y: usize) -> bool {
        self.at(x, y).is_none_or(|(t, i)| t.blocked[i] & STRICT != 0)
    }

    /// Loosely blocked: a hazard covers the cell's centre.
    pub fn is_blocked_loose(&self, x: usize, y: usize) -> bool {
        self.at(x, y).is_none_or(|(t, i)| t.blocked[i] & LOOSE != 0)
    }

    /// Close a cell in the loose raster too — the coarse pass giving up on
    /// water the fine one could not get through.
    pub fn block_loose(&mut self, x: usize, y: usize) {
        if let Some((t, i)) = self.at_mut(x as i64, y as i64) {
            t.blocked[i] |= LOOSE;
        }
    }

    /// Metres to the nearest hard obstacle. Valid after [`Grid::finalize`].
    pub fn hazard_distance(&self, x: usize, y: usize) -> f64 {
        self.at(x, y).map_or(0.0, |(t, i)| t.dist[i] as f64)
    }

    pub fn soft_cost(&self, x: usize, y: usize) -> f64 {
        self.at(x, y).map_or(0.0, |(t, i)| t.soft[i] as f64 / 255.0)
    }

    /// `loose`: the stamp covers the cell's centre (or is a thin line or
    /// point feature), so it closes the loose raster as well.
    fn mark(&mut self, x: i64, y: i64, hard: bool, loose: bool) {
        let held = if self.hold { HELD } else { 0 };
        let (self_edges, care) = (self.hold_edges, if self.care { CARE } else { 0 });
        let Some((t, i)) = self.at_mut(x, y) else { return };
        t.blocked[i] |= care;
        if hard {
            t.blocked[i] |= match loose {
                true => STRICT | LOOSE | held,
                false if self_edges => STRICT | held,
                false => STRICT,
            };
        } else {
            t.soft[i] = t.soft[i].saturating_add(128);
        }
    }

    /// Open an opening bridge span (its triangles, Mercator): the cells it
    /// covers become water again, at a soft cost — the bridge opens on its
    /// own schedule — whatever the fixed spans and piers either side
    /// stamped over them.
    ///
    /// A 30 m opening is about a cell, and the fixed spans' and fenders'
    /// cells crowd it from every side, so the span alone would join the water
    /// either side only corner to corner, which no hull (and no search step)
    /// squeezes through. The opening is carved as the span's own box,
    /// stretched a cell and a half up and down the channel — the channel runs
    /// across the span's short side — which always leaves a straight way
    /// through. What was stamped under [`hold`](Self::hold) stays closed.
    /// Remembered in [`gates`](Self::gates) and [`bridges`](Self::bridges);
    /// false when the span is empty, its middle is held shut, or one of the
    /// `low` bridges the boat does not fit under crosses that way.
    pub fn open_gate(&mut self, span: &[[[f64; 2]; 3]], low: &[LowBridge]) -> bool {
        let pts: Vec<[f64; 2]> = span.iter().flatten().copied().collect();
        if pts.is_empty() {
            return false;
        }
        let n = pts.len() as f64;
        let c = [
            pts.iter().map(|p| p[0]).sum::<f64>() / n,
            pts.iter().map(|p| p[1]).sum::<f64>() / n,
        ];
        // The span's axes: the long one along the deck (the opening's
        // width), the short one along the channel.
        let (mut sxx, mut syy, mut sxy) = (0.0, 0.0, 0.0);
        for p in &pts {
            let (dx, dy) = (p[0] - c[0], p[1] - c[1]);
            sxx += dx * dx;
            syy += dy * dy;
            sxy += dx * dy;
        }
        let angle = 0.5 * (2.0 * sxy).atan2(sxx - syy);
        let along = [angle.cos(), angle.sin()];
        let across = [-along[1], along[0]];
        let extent = |axis: [f64; 2]| {
            pts.iter()
                .map(|p| ((p[0] - c[0]) * axis[0] + (p[1] - c[1]) * axis[1]).abs())
                .fold(0.0, f64::max)
        };
        let half_deck = extent(along);
        let half_span = extent(across);
        let half_channel = half_span + 1.5 * self.res;
        let corner = |u: f64, v: f64| {
            [
                c[0] + along[0] * u + across[0] * v,
                c[1] + along[1] * u + across[1] * v,
            ]
        };
        let quad = [
            corner(-half_deck, -half_channel),
            corner(half_deck, -half_channel),
            corner(half_deck, half_channel),
            corner(-half_deck, half_channel),
        ];
        // Another bridge beside this one, closer than the way made for it is
        // long: the grid cannot tell its cells from this bridge's own fixed
        // spans, but its lines can. This bridge's spans lie beside the
        // opening, or under it when the chart draws the deck in one piece.
        let ways = [-1.0, 1.0].map(|s| [corner(0.0, s * (half_span + 1.0)), corner(0.0, s * half_channel)]);
        // Named wherever a route crosses its deck (and a cell beyond, for a
        // route goes by whole cells), carved open or not: past
        // the pier it turns on there may be water the grid finds open.
        let end = half_deck + self.res;
        self.bridges.push([corner(-end, 0.0), corner(end, 0.0)]);
        if low.iter().any(|b| !b.covers(c) && ways.iter().any(|w| b.crosses(w))) {
            return false;
        }
        // Something held in the very middle: the opening leads nowhere, and
        // the cells beside it are only room made for a way through it.
        let mut shut = false;
        self.walk_segment(corner(0.0, -half_channel), corner(0.0, half_channel), |g, x, y| {
            shut |= g.at_mut(x, y).is_some_and(|(t, i)| t.blocked[i] & HELD != 0);
        });
        if shut {
            return false;
        }
        let open = |g: &mut Self, x: i64, y: i64| {
            if g.at_mut(x, y).is_some_and(|(t, i)| t.blocked[i] & HELD != 0) {
                return;
            }
            g.clear_cell(x, y);
            g.mark(x, y, false, false);
        };
        for t in [[quad[0], quad[1], quad[2]], [quad[0], quad[2], quad[3]]] {
            self.triangle_cells(t, open);
        }
        for i in 0..4 {
            self.walk_segment(quad[i], quad[(i + 1) % 4], open);
        }
        self.gates.push(c);
        true
    }

    /// Open every cell a lane touches.
    pub fn open_lane(&mut self, a: [f64; 2], b: [f64; 2]) {
        self.walk_segment(a, b, |g, x, y| g.clear_cell(x, y));
    }

    /// Clear a cell back to open water — the quilting eraser a finer chart
    /// runs over its own coverage before stamping its own truth.
    fn clear_cell(&mut self, x: i64, y: i64) {
        let Some((t, i)) = self.at_mut(x, y) else { return };
        t.blocked[i] = 0;
        t.soft[i] = 0;
        t.covered[i] = true;
    }

    /// Draw the grid as a PNG, for seeing why a route goes where it goes:
    /// grey uncharted (or not held), black unsafe, orange soft cost, blue
    /// deepening with distance from hazards, and `path` (Mercator) in red.
    /// Downsampled to at most `max_px` on the long side.
    pub fn debug_png(&self, path: &[[f64; 2]], out: &std::path::Path, max_px: usize) {
        let step = (self.w.max(self.h) / max_px.max(1)).max(1);
        let (iw, ih) = (self.w / step, self.h / step);
        let mut img = image::RgbImage::new(iw as u32, ih as u32);
        for py in 0..ih {
            for px in 0..iw {
                let (x, y) = (px * step, self.h - 1 - py * step);
                img.put_pixel(px as u32, py as u32, image::Rgb(self.debug_colour(x, y)));
            }
        }
        for w in path.windows(2) {
            let n = 400;
            for i in 0..=n {
                let t = i as f64 / n as f64;
                let p = [w[0][0] + (w[1][0] - w[0][0]) * t, w[0][1] + (w[1][1] - w[0][1]) * t];
                if let Some((x, y)) = self.cell_of(p) {
                    let (px, py) = (x / step, (self.h - 1 - y) / step);
                    if px < iw && py < ih {
                        img.put_pixel(px as u32, py as u32, image::Rgb([230, 30, 30]));
                    }
                }
            }
        }
        if let Err(e) = img.save(out) {
            log::warn!("could not write {}: {e}", out.display());
        }
    }

    /// [`debug_png`](Self::debug_png) of a `half`-cell window round
    /// `centre` (Mercator) at one pixel per cell — for looking at a fine
    /// corridor, which the whole-grid picture shrinks to a hair.
    pub fn debug_png_at(&self, path: &[[f64; 2]], centre: [f64; 2], half: usize, out: &std::path::Path) {
        let Some((cx, cy)) = self.cell_of(centre) else { return };
        let (x0, y0) = (cx.saturating_sub(half), cy.saturating_sub(half));
        let (x1, y1) = ((cx + half).min(self.w - 1), (cy + half).min(self.h - 1));
        let (iw, ih) = (x1 - x0 + 1, y1 - y0 + 1);
        let mut img = image::RgbImage::new(iw as u32, ih as u32);
        for y in y0..=y1 {
            for x in x0..=x1 {
                img.put_pixel((x - x0) as u32, (y1 - y) as u32, image::Rgb(self.debug_colour(x, y)));
            }
        }
        for w in path.windows(2) {
            let n = ((w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]) / (self.res * 0.5)).ceil() as usize + 1;
            for i in 0..=n {
                let t = i as f64 / n as f64;
                let p = [w[0][0] + (w[1][0] - w[0][0]) * t, w[0][1] + (w[1][1] - w[0][1]) * t];
                if let Some((x, y)) = self.cell_of(p) {
                    if (x0..=x1).contains(&x) && (y0..=y1).contains(&y) {
                        img.put_pixel((x - x0) as u32, (y1 - y) as u32, image::Rgb([230, 30, 30]));
                    }
                }
            }
        }
        if let Err(e) = img.save(out) {
            log::warn!("could not write {}: {e}", out.display());
        }
    }

    fn debug_colour(&self, x: usize, y: usize) -> [u8; 3] {
        match self.at(x, y) {
            None => [110, 110, 110],
            Some((t, i)) if !t.covered[i] && t.blocked[i] != 0 => [110, 110, 110],
            Some((t, i)) if t.blocked[i] & STRICT != 0 => [20, 20, 20],
            Some((t, i)) if t.soft[i] != 0 => [240, 160, 60],
            Some((t, i)) => {
                let f = (t.dist[i] as f64 / 2_000.0).min(1.0);
                [(230.0 - 150.0 * f) as u8, (240.0 - 110.0 * f) as u8, 255]
            }
        }
    }

    /// Some chart's coverage reaches this cell.
    pub fn is_covered(&self, x: usize, y: usize) -> bool {
        self.at(x, y).is_some_and(|(t, i)| t.covered[i])
    }

    /// Every cell reachable from `from` through water that is not blocked,
    /// 8-connected without cutting blocked corners — the same moves the
    /// search makes, with no offing at all. A marina basin shut in by fixed
    /// bridges is its own component, and an end snapped into it can never
    /// be reached from outside. `loose`: in the loose raster, corners cut —
    /// the coarse pass's moves.
    pub fn component(&self, from: (usize, usize), loose: bool) -> CellMap<bool> {
        let blocked = |x: usize, y: usize| {
            if loose { self.is_blocked_loose(x, y) } else { self.is_blocked(x, y) }
        };
        let mut seen = CellMap::new(self, false);
        if blocked(from.0, from.1) {
            return seen;
        }
        let mut stack = vec![from];
        seen.set(from.0, from.1, true);
        while let Some((x, y)) = stack.pop() {
            for (dx, dy) in [(1i64, 0i64), (-1, 0), (0, 1), (0, -1), (1, 1), (1, -1), (-1, 1), (-1, -1)] {
                let (nx, ny) = (x as i64 + dx, y as i64 + dy);
                if nx < 0 || ny < 0 || nx as usize >= self.w || ny as usize >= self.h {
                    continue;
                }
                let (nx, ny) = (nx as usize, ny as usize);
                if seen.get(nx, ny) || blocked(nx, ny) {
                    continue;
                }
                if !loose && dx != 0 && dy != 0 && (blocked(nx, y) || blocked(x, ny)) {
                    continue;
                }
                seen.set(nx, ny, true);
                stack.push((nx, ny));
            }
        }
        seen
    }

    /// Stamp a filled triangle (Mercator metres): interior by cell centre,
    /// plus all three edges, so slivers cannot slip between centres. Only
    /// the interior closes the loose raster.
    pub fn stamp_triangle(&mut self, t: [[f64; 2]; 3], hard: bool) {
        self.triangle_cells(t, |g, x, y| g.mark(x, y, hard, true));
        for (a, b) in [(t[0], t[1]), (t[1], t[2]), (t[2], t[0])] {
            self.walk_segment(a, b, |g, x, y| g.mark(x, y, hard, false));
        }
    }

    /// Open the water `charts` vouch for, wiping what coarser charts said
    /// there. A cell their edge runs through is wiped only if they, and the
    /// finer ones still to come (`all` of them together), cover the whole of
    /// it: what stands in the rest of it is known to the coarser chart alone.
    pub fn cover(&mut self, charts: &[&Coverage], all: &[&Coverage]) {
        for [a, b] in charts.iter().flat_map(|c| &c.rim) {
            self.walk_segment(*a, *b, |g, x, y| {
                let (o, res) = (g.origin, g.res);
                let Some((t, i)) = g.at_mut(x, y) else { return };
                if !t.covered[i] || t.blocked[i] & STRICT == 0 || t.blocked[i] & KEEP != 0 {
                    return;
                }
                let whole = (0..9).all(|n| {
                    let p = [
                        o[0] + (x as f64 + (n % 3) as f64 * 0.5) * res,
                        o[1] + (y as f64 + (n / 3) as f64 * 0.5) * res,
                    ];
                    all.iter().any(|c| c.holds(p))
                });
                if !whole {
                    t.blocked[i] |= KEEP;
                }
            });
        }
        let clear = |g: &mut Self, x: i64, y: i64| {
            if g.at_mut(x, y).is_some_and(|(t, i)| t.blocked[i] & KEEP == 0) {
                g.clear_cell(x, y);
            }
        };
        for t in charts.iter().flat_map(|c| &c.triangles) {
            self.triangle_cells(*t, clear);
            for (a, b) in [(t[0], t[1]), (t[1], t[2]), (t[2], t[0])] {
                self.walk_segment(a, b, clear);
            }
        }
        for [a, b] in charts.iter().flat_map(|c| &c.rim) {
            self.walk_segment(*a, *b, |g, x, y| {
                if let Some((t, i)) = g.at_mut(x, y) {
                    t.blocked[i] &= !KEEP;
                }
            });
        }
    }

    fn triangle_cells(&mut self, t: [[f64; 2]; 3], mut f: impl FnMut(&mut Self, i64, i64)) {
        let min_x = t.iter().map(|p| p[0]).fold(f64::MAX, f64::min);
        let max_x = t.iter().map(|p| p[0]).fold(f64::MIN, f64::max);
        let min_y = t.iter().map(|p| p[1]).fold(f64::MAX, f64::min);
        let max_y = t.iter().map(|p| p[1]).fold(f64::MIN, f64::max);
        // Clamped to the grid: an overview chart's land triangle can be
        // hundreds of kilometres across, and walking its whole bounding box
        // cell by cell — almost all of it off the grid — took longer than
        // everything else in the plan put together. Walked a tile at a time,
        // so the tiles a sparse grid does not hold cost nothing.
        let x0 = (((min_x - self.origin[0]) / self.res).floor() as i64).max(0);
        let x1 = (((max_x - self.origin[0]) / self.res).ceil() as i64).min(self.w as i64 - 1);
        let y0 = (((min_y - self.origin[1]) / self.res).floor() as i64).max(0);
        let y1 = (((max_y - self.origin[1]) / self.res).ceil() as i64).min(self.h as i64 - 1);
        if x0 > x1 || y0 > y1 {
            return;
        }
        let (tx0, tx1) = (x0 as usize >> TILE_SHIFT, x1 as usize >> TILE_SHIFT);
        let (ty0, ty1) = (y0 as usize >> TILE_SHIFT, y1 as usize >> TILE_SHIFT);
        for ty in ty0..=ty1 {
            for tx in tx0..=tx1 {
                if self.tiles[ty * self.tw + tx].is_none() {
                    continue;
                }
                let cy0 = (ty * TILE) as i64;
                let cx0 = (tx * TILE) as i64;
                self.fill(
                    t,
                    [x0.max(cx0), y0.max(cy0), x1.min(cx0 + TILE as i64 - 1), y1.min(cy0 + TILE as i64 - 1)],
                    &mut f,
                );
            }
        }
    }

    /// The cells of a block whose centres the triangle covers. A block wholly
    /// inside or outside it is settled by its corners; one it cuts is
    /// quartered, down to a few cells asked one by one.
    fn fill(&mut self, t: [[f64; 2]; 3], [x0, y0, x1, y1]: [i64; 4], f: &mut impl FnMut(&mut Self, i64, i64)) {
        let centre = |g: &Self, x: i64, y: i64| {
            [g.origin[0] + (x as f64 + 0.5) * g.res, g.origin[1] + (y as f64 + 0.5) * g.res]
        };
        if (x1 - x0).max(y1 - y0) < 6 {
            for y in y0..=y1 {
                for x in x0..=x1 {
                    if point_in_triangle(centre(self, x, y), t) {
                        f(self, x, y);
                    }
                }
            }
            return;
        }
        let corners = [(x0, y0), (x1, y0), (x0, y1), (x1, y1)].map(|(x, y)| centre(self, x, y));
        let side = |a: [f64; 2], b: [f64; 2], p: [f64; 2]| {
            (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])
        };
        let area = side(t[0], t[1], t[2]);
        // Closer to an edge than rounding can tell (the products run to the
        // square of the distances), a block is not settled by its corners.
        let far = t.iter().chain(&corners).map(|p| (p[0] - t[0][0]).abs().max((p[1] - t[0][1]).abs())).fold(1.0, f64::max);
        let slack = far * far * 1e-12;
        let mut inside = area != 0.0;
        for (a, b) in [(t[0], t[1]), (t[1], t[2]), (t[2], t[0])] {
            let d = corners.map(|c| side(a, b, c) * area.signum());
            if area != 0.0 && d.iter().all(|d| *d < -slack) {
                return;
            }
            inside &= d.iter().all(|d| *d > slack);
        }
        if inside {
            for y in y0..=y1 {
                for x in x0..=x1 {
                    f(self, x, y);
                }
            }
            return;
        }
        let (mx, my) = ((x0 + x1) / 2, (y0 + y1) / 2);
        for block in [[x0, y0, mx, my], [mx + 1, y0, x1, my], [x0, my + 1, mx, y1], [mx + 1, my + 1, x1, y1]] {
            if block[0] <= block[2] && block[1] <= block[3] {
                self.fill(t, block, f);
            }
        }
    }

    /// Stamp a line segment: every cell the segment passes through. A line
    /// feature is a thin real obstacle — a pier, a breakwater, a fender —
    /// so it closes the loose raster too.
    pub fn stamp_segment(&mut self, a: [f64; 2], b: [f64; 2], hard: bool) {
        self.walk_segment(a, b, |g, x, y| g.mark(x, y, hard, true));
    }

    pub fn stamp_point(&mut self, p: [f64; 2], hard: bool) {
        let x = ((p[0] - self.origin[0]) / self.res).floor() as i64;
        let y = ((p[1] - self.origin[1]) / self.res).floor() as i64;
        self.mark(x, y, hard, true);
    }

    /// Supercover walk: visit every cell a segment touches, no diagonal gaps.
    fn walk_segment(
        &mut self,
        a: [f64; 2],
        b: [f64; 2],
        mut f: impl FnMut(&mut Self, i64, i64),
    ) {
        // Nothing of it in this band, give or take a row for rounding.
        let row = |p: [f64; 2]| ((p[1] - self.origin[1]) / self.res).floor() as i64;
        if row(a).max(row(b)) < self.rows.0 - 1 || row(a).min(row(b)) - 1 > self.rows.1 {
            return;
        }
        // Only the part on the grid (plus a cell) is walked: an overview
        // chart's coastline edge can be a hundred kilometres long.
        let lo = [self.origin[0] - self.res, self.origin[1] - self.res];
        let hi = [
            self.origin[0] + (self.w as f64 + 1.0) * self.res,
            self.origin[1] + (self.h as f64 + 1.0) * self.res,
        ];
        let Some((a, b)) = clip_segment(a, b, lo, hi) else {
            return;
        };
        let (origin, res) = (self.origin, self.res);
        traverse(origin, res, a, b, |x, y| {
            f(self, x, y);
            true
        });
    }

    /// Build the distance-to-hazard field. Chamfer 3-4: two passes, ~2 %
    /// error, which against a 370 m offing is metres. A cell the grid does
    /// not hold counts as a hazard, so a sparse corridor's edge is kept off
    /// like a shore — the route stays in the water it was given.
    pub fn finalize(&mut self) {
        let start = std::time::Instant::now();
        let orth = self.res as f32;
        let diag = self.res as f32 * std::f32::consts::SQRT_2;
        let big = f32::MAX / 4.0;
        for t in self.tiles.iter_mut().flatten() {
            for (d, &b) in t.dist.iter_mut().zip(&t.blocked) {
                *d = if b & STRICT != 0 { 0.0 } else { big };
            }
        }
        let (w, h) = (self.w as i64, self.h as i64);
        // Out of bounds: nothing there. Not held: a hazard.
        let get = |g: &Self, x: i64, y: i64| -> Option<f32> {
            if x < 0 || y < 0 || x >= w || y >= h {
                return None;
            }
            Some(g.at(x as usize, y as usize).map_or(0.0, |(t, i)| t.dist[i]))
        };
        let held_row = |g: &Self, y: i64, tx: usize| g.tiles[(y as usize >> TILE_SHIFT) * g.tw + tx].is_some();
        // Forward: SW → NE.
        for y in 0..h {
            for tx in 0..self.tw {
                if !held_row(self, y, tx) {
                    continue;
                }
                let xs = (tx * TILE) as i64;
                for x in xs..(xs + TILE as i64).min(w) {
                    let mut d = get(self, x, y).unwrap();
                    for (nx, ny, c) in [(x - 1, y, orth), (x, y - 1, orth), (x - 1, y - 1, diag), (x + 1, y - 1, diag)] {
                        if let Some(n) = get(self, nx, ny) {
                            d = d.min(n + c);
                        }
                    }
                    let (t, i) = self.at_mut(x, y).unwrap();
                    t.dist[i] = d;
                }
            }
        }
        // Backward: NE → SW.
        for y in (0..h).rev() {
            for tx in (0..self.tw).rev() {
                if !held_row(self, y, tx) {
                    continue;
                }
                let xs = (tx * TILE) as i64;
                for x in (xs..(xs + TILE as i64).min(w)).rev() {
                    let mut d = get(self, x, y).unwrap();
                    for (nx, ny, c) in [(x + 1, y, orth), (x, y + 1, orth), (x + 1, y + 1, diag), (x - 1, y + 1, diag)] {
                        if let Some(n) = get(self, nx, ny) {
                            d = d.min(n + c);
                        }
                    }
                    let (t, i) = self.at_mut(x, y).unwrap();
                    t.dist[i] = d;
                }
            }
        }
        // The spec says MEASURE this, so it is measured, every build.
        let held = self.tiles.iter().flatten().count() * TILE_CELLS;
        log::info!(
            "routing distance field: {}×{} cells ({} held) in {} ms",
            self.w,
            self.h,
            held,
            start.elapsed().as_millis()
        );
    }

    /// Is this cell somewhere a boat may be?
    pub fn passable(&self, x: usize, y: usize, offing_min_m: f64) -> bool {
        !self.is_blocked(x, y) && self.hazard_distance(x, y) >= offing_min_m
    }

    /// Is this cell somewhere a boat may be, under a search's rules — the
    /// hard offing, faded near the endpoints? A loose search asks only that
    /// the loose raster be open there.
    pub fn passable_by(&self, x: usize, y: usize, params: &SearchParams) -> bool {
        if params.loose {
            return !self.is_blocked_loose(x, y);
        }
        !self.is_blocked(x, y)
            && {
                let d = self.hazard_distance(x, y);
                // The floor only ever fades down from the hard offing.
                d >= params.offing_hard_m || d >= params.floor_at(self.centre(x, y))
            }
    }

    /// [`segment_clear`](Self::segment_clear) under a search's rules.
    pub fn segment_clear_by(&self, a: [f64; 2], b: [f64; 2], params: &SearchParams) -> bool {
        self.segment_clear_with(a, b, |g, x, y| g.passable_by(x, y, params))
    }

    /// What the straight segment costs by the search's reckoning: its length,
    /// each metre weighed by the offing kept there and any soft area. Stops
    /// adding once past `limit`.
    fn segment_cost(&self, a: [f64; 2], b: [f64; 2], params: &SearchParams, limit: f64) -> f64 {
        let length = (b[0] - a[0]).hypot(b[1] - a[1]);
        let steps = (length / (self.res * 0.5)).ceil().max(1.0) as usize;
        let mut cost = 0.0;
        for i in 0..steps {
            let f = (i as f64 + 0.5) / steps as f64;
            let p = [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f];
            let Some((x, y)) = self.cell_of(p) else { return f64::MAX };
            let weight = params.weight(self.hazard_distance(x, y), p) + self.soft_cost(x, y);
            cost += weight * length / steps as f64;
            if cost > limit {
                break;
            }
        }
        cost
    }

    /// Does the segment pass through a caution area, a restricted area short
    /// of prohibition, an exercise area? The route may, but the skipper
    /// should be told.
    pub fn segment_asks_care(&self, a: [f64; 2], b: [f64; 2]) -> bool {
        !self.segment_clear_with(a, b, |g, x, y| g.at(x, y).is_none_or(|(t, i)| t.blocked[i] & CARE == 0))
    }

    /// Stamp an area that asks for care and costs nothing.
    pub fn stamp_care(&mut self, t: [[f64; 2]; 3]) {
        self.triangle_cells(t, |g, x, y| {
            if let Some((t, i)) = g.at_mut(x, y) {
                t.blocked[i] |= CARE;
            }
        });
    }

    /// Is the straight segment between two Mercator points clear, offing
    /// included? The same supercover the rasterizer used, so the answer
    /// cannot disagree with the stamping.
    pub fn segment_clear(&self, a: [f64; 2], b: [f64; 2], offing_min_m: f64) -> bool {
        self.segment_clear_with(a, b, |g, x, y| g.passable(x, y, offing_min_m))
    }

    fn segment_clear_with(
        &self,
        a: [f64; 2],
        b: [f64; 2],
        ok: impl Fn(&Self, usize, usize) -> bool,
    ) -> bool {
        let mut clear = true;
        traverse(self.origin, self.res, a, b, |x, y| {
            clear = x >= 0
                && y >= 0
                && (x as usize) < self.w
                && (y as usize) < self.h
                && ok(self, x as usize, y as usize);
            clear
        });
        clear
    }
}

/// Every grid cell the segment `a`→`b` passes through, in order — an exact
/// traversal (Amanatides & Woo), stopped early when `visit` returns false.
///
/// Where the segment passes exactly through a cell corner, both cells beside
/// that corner are visited as well: a line grazing the corner of a wall
/// touches the wall. This replaced sampling the segment every 0.45 cells and
/// patching diagonal hops with one of the two elbow cells, which let a leg
/// cut a metre into the corner of a charted wall whenever the elbow it
/// skipped was the blocked one.
fn traverse(
    origin: [f64; 2],
    res: f64,
    a: [f64; 2],
    b: [f64; 2],
    mut visit: impl FnMut(i64, i64) -> bool,
) {
    let cell = |v: f64, o: f64| ((v - o) / res).floor() as i64;
    let (mut x, mut y) = (cell(a[0], origin[0]), cell(a[1], origin[1]));
    let (ex, ey) = (cell(b[0], origin[0]), cell(b[1], origin[1]));
    if !visit(x, y) {
        return;
    }
    let d = [b[0] - a[0], b[1] - a[1]];
    let sign = |v: f64| (v > 0.0) as i64 - (v < 0.0) as i64;
    let (sx, sy) = (sign(d[0]), sign(d[1]));
    // The segment parameter at which it next crosses a vertical (x) or
    // horizontal (y) grid line, and the parameter step between lines.
    let first = |c: i64, s: i64, o: f64, av: f64, dv: f64| {
        if s == 0 {
            return (f64::INFINITY, f64::INFINITY);
        }
        let line = o + (c + (s > 0) as i64) as f64 * res;
        ((line - av) / dv, res / dv.abs())
    };
    let (mut tx, dtx) = first(x, sx, origin[0], a[0], d[0]);
    let (mut ty, dty) = first(y, sy, origin[1], a[1], d[1]);
    // A corner is "exact" to within a billionth of the segment: closer than
    // that, floating-point rounding decides which side it passed.
    const CORNER: f64 = 1e-9;
    // Each step moves one cell nearer the end in x or y; the bound only
    // guards against rounding leaving the walk a cell short.
    let mut budget = (ex - x).abs() + (ey - y).abs() + 2;
    while (x, y) != (ex, ey) && budget > 0 {
        budget -= 1;
        if (tx - ty).abs() <= CORNER {
            if !visit(x + sx, y) || !visit(x, y + sy) {
                return;
            }
            x += sx;
            y += sy;
            tx += dtx;
            ty += dty;
        } else if tx < ty {
            x += sx;
            tx += dtx;
        } else {
            y += sy;
            ty += dty;
        }
        if !visit(x, y) {
            return;
        }
    }
    if (x, y) != (ex, ey) {
        visit(ex, ey);
    }
}

/// Liang–Barsky: the part of segment `a`–`b` inside the box, if any.
fn clip_segment(
    a: [f64; 2],
    b: [f64; 2],
    lo: [f64; 2],
    hi: [f64; 2],
) -> Option<([f64; 2], [f64; 2])> {
    let d = [b[0] - a[0], b[1] - a[1]];
    let (mut t0, mut t1) = (0.0f64, 1.0f64);
    for axis in 0..2 {
        for (p, q) in [(-d[axis], a[axis] - lo[axis]), (d[axis], hi[axis] - a[axis])] {
            if p == 0.0 {
                if q < 0.0 {
                    return None;
                }
            } else {
                let r = q / p;
                if p < 0.0 {
                    t0 = t0.max(r);
                } else {
                    t1 = t1.min(r);
                }
            }
        }
    }
    (t0 <= t1).then(|| {
        (
            [a[0] + d[0] * t0, a[1] + d[1] * t0],
            [a[0] + d[0] * t1, a[1] + d[1] * t1],
        )
    })
}

pub(super) fn point_in_triangle(p: [f64; 2], t: [[f64; 2]; 3]) -> bool {
    let sign = |a: [f64; 2], b: [f64; 2], c: [f64; 2]| {
        (a[0] - c[0]) * (b[1] - c[1]) - (b[0] - c[0]) * (a[1] - c[1])
    };
    let d1 = sign(p, t[0], t[1]);
    let d2 = sign(p, t[1], t[2]);
    let d3 = sign(p, t[2], t[0]);
    let has_neg = d1 < 0.0 || d2 < 0.0 || d3 < 0.0;
    let has_pos = d1 > 0.0 || d2 > 0.0 || d3 > 0.0;
    !(has_neg && has_pos)
}

/// Why a search failed.
#[derive(Debug, PartialEq)]
pub enum SearchError {
    /// No passable path exists between the endpoints at this offing.
    Unreachable,
    /// An endpoint was off the grid entirely.
    OffGrid,
    /// The user cancelled the plan.
    Cancelled,
}

/// How the search weighs comfort against distance — and where it may go.
///
/// Three distances from unsafe water, all Mercator-plane metres:
/// - `offing_hard_m`: never closer. Small — a cell or so — so a dredged
///   channel or a sound a few hundred metres wide stays open;
/// - `offing_min_m`: the offing a skipper wants. Closer costs steeply (up
///   to four times the distance), so the route keeps it wherever the chart
///   allows and gives it up only where the water itself is narrower;
/// - `offing_soft_m`: sea room is cheap; below this the cost rises gently.
///
/// A berth is inside every offing by definition. Within `taper_m` of an
/// endpoint the floor and the penalties fade to nothing, so the route can
/// leave a harbour through its own entrance instead of failing, or being
/// teleported to open water it does not connect to.
pub struct SearchParams {
    pub offing_hard_m: f64,
    pub offing_min_m: f64,
    pub offing_soft_m: f64,
    /// The start and finish, Mercator.
    pub ends: Vec<[f64; 2]>,
    pub taper_m: f64,
    /// Opening bridges ([`Grid::gates`]): the floor and penalties fade near
    /// them too, so the route can pass the opening.
    pub gates: Gates,
    /// Search the loose raster: the coarse pass of a two-level plan. No
    /// offing floor, and diagonal moves may cut a blocked corner — its path
    /// only says which way to go; the route comes from a strict search.
    pub loose: bool,
}

/// How near `p` is to the nearest of `points`: 0 on it, 1 at `taper` or more.
fn nearness(points: &[[f64; 2]], taper: f64, p: [f64; 2]) -> f64 {
    if taper <= 0.0 {
        return 1.0;
    }
    points
        .iter()
        .map(|e| ((p[0] - e[0]).hypot(p[1] - e[1]) / taper).min(1.0))
        .fold(1.0, f64::min)
}

/// The opening bridges and locks, looked up by place. A search asks how near
/// they are at every cell it touches, and a coast has hundreds: asking each
/// of them every time was four fifths of the time a long plan took.
#[derive(Default)]
pub struct Gates {
    points: Vec<[f64; 2]>,
    taper_m: f64,
    /// Squares of at least `taper_m` over all the points and one square
    /// round them, each with the points in it and its eight neighbours.
    min: [f64; 2],
    side: f64,
    w: usize,
    h: usize,
    squares: Vec<Vec<u32>>,
}

impl Gates {
    pub fn new(points: Vec<[f64; 2]>, taper_m: f64) -> Self {
        if points.is_empty() || taper_m <= 0.0 {
            return Self { points, taper_m, ..Self::default() };
        }
        let lo = |i: usize| points.iter().map(|p| p[i]).fold(f64::MAX, f64::min);
        let hi = |i: usize| points.iter().map(|p| p[i]).fold(f64::MIN, f64::max);
        let (lo, hi) = ([lo(0), lo(1)], [hi(0), hi(1)]);
        let side = taper_m.max((hi[0] - lo[0]).max(hi[1] - lo[1]) / 500.0);
        let min = [lo[0] - side, lo[1] - side];
        let count = |i: usize| ((hi[i] - min[i]) / side) as usize + 2;
        let (w, h) = (count(0), count(1));
        let mut squares = vec![Vec::new(); w * h];
        for (n, p) in points.iter().enumerate() {
            let (x, y) = (((p[0] - min[0]) / side) as usize, ((p[1] - min[1]) / side) as usize);
            for sy in y.saturating_sub(1)..=(y + 1).min(h - 1) {
                for sx in x.saturating_sub(1)..=(x + 1).min(w - 1) {
                    squares[sy * w + sx].push(n as u32);
                }
            }
        }
        Self { points, taper_m, min, side, w, h, squares }
    }

    #[cfg(test)]
    pub fn taper_m(&self) -> f64 {
        self.taper_m
    }

    /// 0 at a gate, rising to 1 at the taper's length from the nearest.
    pub fn near(&self, p: [f64; 2]) -> f64 {
        let (x, y) = ((p[0] - self.min[0]) / self.side, (p[1] - self.min[1]) / self.side);
        if self.squares.is_empty() || x < 0.0 || y < 0.0 || x >= self.w as f64 || y >= self.h as f64 {
            return 1.0;
        }
        self.squares[y as usize * self.w + x as usize]
            .iter()
            .map(|&n| nearness(&[self.points[n as usize]], self.taper_m, p))
            .fold(1.0, f64::min)
    }
}

impl SearchParams {
    /// One fixed offing, no fading: the old behaviour, and the analytic
    /// tests'.
    pub fn fixed(offing_min_m: f64, offing_soft_m: f64) -> Self {
        Self {
            offing_hard_m: offing_min_m,
            offing_min_m,
            offing_soft_m,
            ends: Vec::new(),
            taper_m: 0.0,
            gates: Gates::default(),
            loose: false,
        }
    }

    /// 0 at an endpoint or a gate, rising to 1 at `taper_m` from it
    /// (or the gates' own taper).
    pub fn fade(&self, p: [f64; 2]) -> f64 {
        nearness(&self.ends, self.taper_m, p).min(self.gates.near(p))
    }

    /// The hard offing at a place.
    pub fn floor_at(&self, p: [f64; 2]) -> f64 {
        self.offing_hard_m * self.fade(p)
    }

    /// [`multiplier`](Self::multiplier) at a place. With sea room there is
    /// nothing to fade.
    fn weight(&self, d: f64, p: [f64; 2]) -> f64 {
        if d >= self.offing_min_m && d >= self.offing_soft_m {
            return 1.0;
        }
        self.multiplier(d, self.fade(p))
    }

    /// The cost of a metre of water `d` from the nearest hazard, as a
    /// multiplier ≥ 1 (so Euclidean distance stays an admissible heuristic).
    fn multiplier(&self, d: f64, fade: f64) -> f64 {
        let pen = if d < self.offing_min_m && self.offing_min_m > self.offing_hard_m {
            1.0 + 3.0 * ((self.offing_min_m - d) / (self.offing_min_m - self.offing_hard_m))
                .clamp(0.0, 1.0)
        } else if d < self.offing_soft_m && self.offing_soft_m > self.offing_min_m {
            ((self.offing_soft_m - d) / (self.offing_soft_m - self.offing_min_m)).clamp(0.0, 1.0)
        } else {
            0.0
        };
        1.0 + pen * fade
    }
}

/// A* over the grid, 8-connected.
///
/// Costs are step length times a multiplier ≥ 1 (offing discomfort, soft
/// areas), so plain Euclidean distance stays an admissible heuristic and the
/// first arrival at the goal is optimal. The length of the shortest
/// eight-way walk is a tighter one, and was tried: no faster on a long coast
/// passage, and among ways that cost the same it leaves the straight one.
pub fn find_path(
    grid: &Grid,
    start: (usize, usize),
    goal: (usize, usize),
    params: &SearchParams,
) -> Result<Vec<(usize, usize)>, SearchError> {
    use std::cmp::Reverse;
    use std::collections::BinaryHeap;

    let (w, h) = (grid.w, grid.h);
    let index = |c: (usize, usize)| c.1 * w + c.0;
    let mut g_score = CellMap::new(grid, f32::MAX);
    let mut parent = CellMap::new(grid, u32::MAX);
    let mut heap: BinaryHeap<Reverse<(u64, u32)>> = BinaryHeap::new();

    let hcost = |c: (usize, usize)| {
        let dx = c.0 as f64 - goal.0 as f64;
        let dy = c.1 as f64 - goal.1 as f64;
        (dx.hypot(dy) * grid.res) as f32
    };
    // f-scores go through a u64 key because f32 is not Ord; millimetre
    // quantization is far below anything the grid resolves.
    let key = |f: f32| (f as f64 * 1000.0) as u64;

    g_score.set(start.0, start.1, 0.0);
    heap.push(Reverse((key(hcost(start)), index(start) as u32)));

    const NEIGHBOURS: [(i64, i64); 8] = [
        (1, 0),
        (-1, 0),
        (0, 1),
        (0, -1),
        (1, 1),
        (1, -1),
        (-1, 1),
        (-1, -1),
    ];

    let mut popped = 0u32;
    while let Some(Reverse((f_key, current))) = heap.pop() {
        // A cancelled plan stops here too, rather than finishing a search
        // nobody will read. Checked now and then: it is a thread-local read.
        popped = popped.wrapping_add(1);
        if popped % 65_536 == 0 && crate::nav::isochrone::this_plan_cancelled() {
            return Err(SearchError::Cancelled);
        }
        let c = (current as usize % w, current as usize / w);
        // A node is pushed again each time a cheaper way to it is found; the
        // older entries are stale and would only re-expand it.
        if f_key != key(g_score.get(c.0, c.1) + hcost(c)) {
            continue;
        }
        if c == goal {
            // Walk parents back.
            let mut path = vec![c];
            let mut i = current;
            loop {
                let p = parent.get(i as usize % w, i as usize / w);
                if p == u32::MAX {
                    break;
                }
                i = p;
                path.push((i as usize % w, i as usize / w));
            }
            path.reverse();
            return Ok(path);
        }
        let g_here = g_score.get(c.0, c.1);
        for (dx, dy) in NEIGHBOURS {
            let nx = c.0 as i64 + dx;
            let ny = c.1 as i64 + dy;
            if nx < 0 || ny < 0 || nx as usize >= w || ny as usize >= h {
                continue;
            }
            let n = (nx as usize, ny as usize);
            if !grid.passable_by(n.0, n.1, params) {
                continue;
            }
            // Diagonal moves must not cut a blocked corner (a loose search's
            // may: it only picks the way).
            if dx != 0 && dy != 0 && !params.loose {
                let a = ((c.0 as i64 + dx) as usize, c.1);
                let b = (c.0, (c.1 as i64 + dy) as usize);
                if !grid.passable_by(a.0, a.1, params) || !grid.passable_by(b.0, b.1, params) {
                    continue;
                }
            }
            let step = if dx != 0 && dy != 0 {
                grid.res * std::f64::consts::SQRT_2
            } else {
                grid.res
            };
            let d = grid.hazard_distance(n.0, n.1);
            let mult = params.weight(d, grid.centre(n.0, n.1)) + grid.soft_cost(n.0, n.1);
            let tentative = g_here + (step * mult) as f32;
            let ni = index(n);
            if tentative < g_score.get(n.0, n.1) {
                g_score.set(n.0, n.1, tentative);
                parent.set(n.0, n.1, current);
                heap.push(Reverse((key(tentative + hcost(n)), ni as u32)));
            }
        }
    }
    Err(SearchError::Unreachable)
}

/// The nearest passable cell to a point, spiralling outward — §7.7's nudge
/// for an endpoint on the hard (a pontoon, a quay, a charted shoal). With
/// the endpoint fading in `params`, any water off the hard will do. `None`
/// within `max_m` means the endpoint is truly buried.
pub fn nudge(
    grid: &Grid,
    from: (usize, usize),
    params: &SearchParams,
    max_m: f64,
) -> Option<(usize, usize)> {
    nudge_into(grid, from, params, max_m, None)
}

/// [`nudge`], but only to a cell inside `component` when one is given.
pub fn nudge_into(
    grid: &Grid,
    from: (usize, usize),
    params: &SearchParams,
    max_m: f64,
    component: Option<&CellMap<bool>>,
) -> Option<(usize, usize)> {
    let ok = |x: usize, y: usize| {
        grid.passable_by(x, y, params) && component.is_none_or(|c| c.get(x, y))
    };
    if ok(from.0, from.1) {
        return Some(from);
    }
    let max_r = (max_m / grid.res).ceil() as i64;
    for r in 1..=max_r {
        let mut best: Option<((usize, usize), i64)> = None;
        for dy in -r..=r {
            for dx in -r..=r {
                if dx.abs().max(dy.abs()) != r {
                    continue; // ring only
                }
                let x = from.0 as i64 + dx;
                let y = from.1 as i64 + dy;
                if x < 0 || y < 0 || x as usize >= grid.w || y as usize >= grid.h {
                    continue;
                }
                if ok(x as usize, y as usize) {
                    let d2 = dx * dx + dy * dy;
                    if best.map(|(_, b)| d2 < b).unwrap_or(true) {
                        best = Some(((x as usize, y as usize), d2));
                    }
                }
            }
        }
        if let Some((cell, _)) = best {
            return Some(cell);
        }
    }
    None
}

/// Pull the cell path taut: keep only the corners that matter.
///
/// Every surviving leg is verified clear by the same supercover the
/// rasterizer used, and costs no more than the piece of path it replaces, by
/// the search's own reckoning. Clear alone is not enough: the search goes
/// round a point at the offing the skipper asked for, and the straight line
/// that merely misses the rocks would undo it.
pub fn string_pull(grid: &Grid, path: &[(usize, usize)], params: &SearchParams) -> Vec<[f64; 2]> {
    if path.is_empty() {
        return Vec::new();
    }
    let pts: Vec<[f64; 2]> = path.iter().map(|&(x, y)| grid.centre(x, y)).collect();
    // What the path has cost up to each of its cells.
    let mut spent = vec![0.0];
    for w in pts.windows(2) {
        spent.push(spent.last().unwrap() + grid.segment_cost(w[0], w[1], params, f64::MAX));
    }
    let good = |i: usize, j: usize| {
        // A hundredth and a cell over: the straight line crosses other cells
        // than the path did, and their distances are rounded to the grid.
        let limit = (spent[j] - spent[i]) * 1.01 + grid.res;
        j == i + 1
            || (grid.segment_clear_by(pts[i], pts[j], params)
                && grid.segment_cost(pts[i], pts[j], params, limit) <= limit)
    };

    // Split where the path strays furthest from a leg that will not do …
    let mut corners = vec![0];
    let mut todo = vec![(0, pts.len() - 1)];
    while let Some((i, j)) = todo.pop() {
        if i == j {
            continue;
        }
        if good(i, j) {
            corners.push(j);
            continue;
        }
        let (a, b) = (pts[i], pts[j]);
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let off = |m: &usize| ((pts[*m][0] - a[0]) * dy - (pts[*m][1] - a[1]) * dx).abs();
        // The middle one of equals, so that a straight run is halved.
        let mid = (i + j) as i64 / 2;
        let m = (i + 1..j)
            .max_by(|p, q| {
                let near = |m: &usize| -(*m as i64 - mid).abs();
                off(p).total_cmp(&off(q)).then(near(p).cmp(&near(q)))
            })
            .unwrap();
        todo.push((m, j));
        todo.push((i, m));
    }
    // … then, from each corner, go to the furthest one that will.
    let mut out = vec![pts[0]];
    let mut at = 0;
    while at + 1 < corners.len() {
        at = (at + 2..corners.len())
            .rev()
            .find(|&next| good(corners[at], corners[next]))
            .unwrap_or(at + 1);
        out.push(pts[corners[at]]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clear(g: &mut Grid, t: [[f64; 2]; 3]) {
        let c = Coverage::new(vec![t]);
        g.cover(&[&c], &[&c]);
    }

    /// 10 km × 10 km of open water at 50 m.
    fn open() -> Grid {
        Grid::new([0.0, 0.0], [10_000.0, 10_000.0], 50.0)
    }

    fn params() -> SearchParams {
        SearchParams::fixed(150.0, 400.0)
    }

    /// The lookup answers what measuring to every gate would, everywhere:
    /// on them, between them, at the taper's edge and far outside.
    #[test]
    fn gates_looked_up_by_place_are_as_near_as_measured_one_by_one() {
        let mut seed = 7u64;
        let mut next = |span: f64| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) as f64 / (1u64 << 31) as f64 * span
        };
        for (count, span) in [(1, 1.0), (40, 5_000.0), (300, 400_000.0)] {
            let points: Vec<[f64; 2]> = (0..count).map(|_| [1e6 + next(span), 7e6 + next(span)]).collect();
            let gates = Gates::new(points.clone(), 600.0);
            for i in 0..4_000 {
                let g = points[i % count];
                let p = match i % 2 {
                    0 => [g[0] + next(1_600.0) - 800.0, g[1] + next(1_600.0) - 800.0],
                    _ => [1e6 + next(span * 1.4) - span * 0.2, 7e6 + next(span * 1.4) - span * 0.2],
                };
                assert_eq!(gates.near(p), nearness(&points, 600.0, p), "{p:?}");
            }
            assert_eq!(gates.near(points[0]), 0.0);
        }
        assert_eq!(Gates::default().near([0.0, 0.0]), 1.0);
    }

    /// Bands stamped apart and joined are the grid stamped whole, and a
    /// triangle's cells are those whose centres it covers plus those its
    /// edges touch: slivers, giants reaching far off the grid, and corners
    /// exactly on cell centres.
    #[test]
    fn stamping_in_bands_and_blocks_changes_no_cell() {
        let mut seed = 11u64;
        let mut next = |lo: f64, hi: f64| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            lo + (seed >> 33) as f64 / (1u64 << 31) as f64 * (hi - lo)
        };
        let blank = || Grid::new([0.0, 0.0], [10_000.0, 15_000.0], 50.0);
        for round in 0..60 {
            let t: Vec<[[f64; 2]; 3]> = (0..3)
                .map(|i| {
                    let reach = [15_000.0, 200_000.0, 900.0][(round + i) % 3];
                    let c = [next(0.0, 10_000.0), next(0.0, 15_000.0)];
                    [(); 3].map(|_| {
                        let p = [c[0] + next(-reach, reach), c[1] + next(-reach, reach)];
                        if round % 4 == 0 { p.map(|v| (v / 50.0).floor() * 50.0 + 25.0) } else { p }
                    })
                })
                .collect();
            let stamp = |g: &mut Grid| {
                g.stamp_triangle(t[0], true);
                clear(g, t[1]);
                g.stamp_triangle(t[2], round % 2 == 0);
            };
            let mut whole = blank();
            stamp(&mut whole);
            let mut banded = blank();
            let mut bands = banded.split(3);
            assert_eq!(bands.len(), 3);
            bands.iter_mut().for_each(stamp);
            banded.join(bands);
            for y in 0..whole.h {
                for x in 0..whole.w {
                    let ((a, i), (b, j)) = (whole.at(x, y).unwrap(), banded.at(x, y).unwrap());
                    assert_eq!((a.blocked[i], a.soft[i]), (b.blocked[j], b.soft[j]), "{x},{y} of {t:?}");
                }
            }
            // Against the plain definition, cell by cell.
            let mut one = blank();
            one.stamp_triangle(t[0], true);
            for y in 0..one.h {
                for x in 0..one.w {
                    assert_eq!(one.is_blocked_loose(x, y), point_in_triangle(one.centre(x, y), t[0]), "{x},{y} of {:?}", t[0]);
                }
            }
        }
    }

    /// A square island in the middle, as two triangles.
    fn island(grid: &mut Grid) {
        let (a, b, c, d) = (
            [4_000.0, 4_000.0],
            [6_000.0, 4_000.0],
            [6_000.0, 6_000.0],
            [4_000.0, 6_000.0],
        );
        grid.stamp_triangle([a, b, c], true);
        grid.stamp_triangle([a, c, d], true);
        grid.finalize();
    }

    #[test]
    fn a_route_goes_around_an_island_not_through_it() {
        let mut grid = open();
        island(&mut grid);
        let start = grid.cell_of([500.0, 5_000.0]).unwrap();
        let goal = grid.cell_of([9_500.0, 5_000.0]).unwrap();
        let path = find_path(&grid, start, goal, &params()).expect("a way round exists");

        // The DoD: never inside the hard, never inside the offing.
        for &(x, y) in &path {
            assert!(grid.passable(x, y, params().offing_min_m), "cell ({x},{y})");
        }
        // And the pulled legs hold the same guarantee.
        let pulled = string_pull(&grid, &path, &params());
        assert!(pulled.len() >= 3, "must dodge: {} points", pulled.len());
        for w in pulled.windows(2) {
            assert!(grid.segment_clear(w[0], w[1], params().offing_min_m));
        }
        // It went around: some point clears the island's band vertically.
        assert!(pulled
            .iter()
            .any(|p| p[1] < 3_800.0 || p[1] > 6_200.0));
    }

    /// With the default offings — never within 0.005 NM, 0.2 NM wanted,
    /// 0.5 NM better — and open sea all round, the route passes an island at
    /// the 370 m asked for. The search did; the pulled line used to shave the
    /// corner at 13 m.
    #[test]
    fn pulling_the_route_taut_keeps_the_offing_the_search_kept() {
        let mut grid = Grid::new([0.0, 0.0], [20_000.0, 20_000.0], 50.0);
        let (a, b, c, d) =
            ([9_000.0, 9_000.0], [11_000.0, 9_000.0], [11_000.0, 11_000.0], [9_000.0, 11_000.0]);
        grid.stamp_triangle([a, b, c], true);
        grid.stamp_triangle([a, c, d], true);
        grid.finalize();
        let p = SearchParams { offing_hard_m: 9.0, ..SearchParams::fixed(370.0, 926.0) };
        // Aimed so that the straight line just misses the island's corner.
        let start = grid.cell_of([1_000.0, 11_000.0]).unwrap();
        let goal = grid.cell_of([19_000.0, 11_300.0]).unwrap();
        let path = find_path(&grid, start, goal, &p).unwrap();
        let pulled = string_pull(&grid, &path, &p);
        for w in pulled.windows(2) {
            assert!(grid.segment_clear(w[0], w[1], 370.0), "{pulled:?}");
        }
        assert!(pulled.len() <= 8, "and still taut: {} points", pulled.len());
    }

    #[test]
    fn open_water_pulls_to_a_single_leg() {
        let mut grid = open();
        grid.finalize();
        let start = grid.cell_of([500.0, 500.0]).unwrap();
        let goal = grid.cell_of([9_500.0, 8_500.0]).unwrap();
        let path = find_path(&grid, start, goal, &params()).unwrap();
        let pulled = string_pull(&grid, &path, &params());
        assert_eq!(pulled.len(), 2, "no obstacles, no corners: {pulled:?}");
    }

    #[test]
    fn a_wall_with_no_gap_is_unreachable_not_a_hang() {
        let mut grid = open();
        // A full-height wall.
        grid.stamp_segment([5_000.0, -100.0], [5_000.0, 10_100.0], true);
        grid.finalize();
        let start = grid.cell_of([1_000.0, 5_000.0]).unwrap();
        let goal = grid.cell_of([9_000.0, 5_000.0]).unwrap();
        assert_eq!(
            find_path(&grid, start, goal, &params()),
            Err(SearchError::Unreachable)
        );
    }

    #[test]
    fn the_supercover_leaves_no_diagonal_gap() {
        let mut grid = Grid::new([0.0, 0.0], [1_000.0, 1_000.0], 50.0);
        // A thin diagonal breakwater.
        grid.stamp_segment([0.0, 0.0], [1_000.0, 1_000.0], true);
        grid.finalize();
        // No 8-connected path from below the line to above it may exist
        // without offing — the wall must be watertight against diagonal
        // slipping.
        let start = grid.cell_of([900.0, 100.0]).unwrap();
        let goal = grid.cell_of([100.0, 900.0]).unwrap();
        let p = SearchParams::fixed(0.0, 0.0);
        assert_eq!(find_path(&grid, start, goal, &p), Err(SearchError::Unreachable));
        // The loose pass may cut a blocked corner, so only a truly
        // edge-connected stamp stops it: a breakwater is a line feature and
        // closes the loose raster too.
        let mut loose = SearchParams::fixed(0.0, 0.0);
        loose.loose = true;
        assert_eq!(find_path(&grid, start, goal, &loose), Err(SearchError::Unreachable));
    }

    /// A wall of cells that touch only at their corners — a row of charted
    /// rocks or piles, stamped one cell each — is still a wall: no search
    /// step and no straight leg may slip between two cells across their
    /// shared corner.
    #[test]
    fn cells_touching_only_at_corners_still_make_a_wall() {
        let mut grid = Grid::new([0.0, 0.0], [1_000.0, 1_000.0], 50.0);
        for i in 0..grid.w.max(grid.h) {
            let c = grid.centre(i, i);
            grid.stamp_point(c, true);
        }
        grid.finalize();
        let (below, above) = ([900.0, 100.0], [100.0, 900.0]);
        let p = SearchParams::fixed(0.0, 0.0);
        assert_eq!(
            find_path(&grid, grid.cell_of(below).unwrap(), grid.cell_of(above).unwrap(), &p),
            Err(SearchError::Unreachable)
        );
        // Straight legs across the wall at every offset along it, crossing
        // close to the corners as well as through the middle of cells. (The
        // legs are lopsided about the wall so that the walk's samples do not
        // land on the diagonal itself, where any walk would find the wall.)
        for i in 0..400 {
            let s = 100.0 + i as f64 * 2.0;
            let (a, b) = ([s + 60.0, s - 60.0], [s - 43.0, s + 43.0]);
            assert!(!grid.segment_clear(a, b, 0.0), "a leg crossed the wall at {s} m");
        }
    }

    #[test]
    fn quilting_a_finer_chart_reopens_water_a_coarse_one_blocked() {
        let mut grid = open();
        // Coarse chart: generalized land covering the strait.
        let (a, b, c, d) = (
            [4_000.0, 0.0],
            [6_000.0, 0.0],
            [6_000.0, 10_000.0],
            [4_000.0, 10_000.0],
        );
        grid.stamp_triangle([a, b, c], true);
        grid.stamp_triangle([a, c, d], true);
        // The finer chart's coverage spans the whole coarse band east–west
        // and restates it as two shores with an 800 m channel between —
        // cutting the coarse "land" horizontally, the way a real survey opens
        // a sound an overview chart paints solid.
        let (ca, cb, cc, cd) = (
            [3_500.0, 3_000.0],
            [6_500.0, 3_000.0],
            [6_500.0, 7_000.0],
            [3_500.0, 7_000.0],
        );
        clear(&mut grid, [ca, cb, cc]);
        clear(&mut grid, [ca, cc, cd]);
        // South shore: y 3000..4600 across the old band.
        grid.stamp_triangle([[4_000.0, 3_000.0], [6_000.0, 3_000.0], [6_000.0, 4_600.0]], true);
        grid.stamp_triangle([[4_000.0, 3_000.0], [6_000.0, 4_600.0], [4_000.0, 4_600.0]], true);
        // North shore: y 5400..7000.
        grid.stamp_triangle([[4_000.0, 5_400.0], [6_000.0, 5_400.0], [6_000.0, 7_000.0]], true);
        grid.stamp_triangle([[4_000.0, 5_400.0], [6_000.0, 7_000.0], [4_000.0, 7_000.0]], true);
        grid.finalize();

        let start = grid.cell_of([1_000.0, 5_000.0]).unwrap();
        let goal = grid.cell_of([9_000.0, 5_000.0]).unwrap();
        // Through the channel with a modest offing.
        let p = SearchParams::fixed(100.0, 200.0);
        let path = find_path(&grid, start, goal, &p).expect("the fine chart's channel is open");
        for &(x, y) in &path {
            assert!(grid.passable(x, y, p.offing_min_m));
        }
    }

    /// A bridge across the water at an angle to the grid: fixed spans the
    /// boat cannot pass, and a 30 m bascule opening in the middle — under a
    /// cell wide, crowded by the spans either side. Carved as a gate, it is a
    /// way through even with an offing far wider than the opening.
    #[test]
    fn an_opening_bridge_narrower_than_a_cell_is_a_way_through() {
        let mut grid = open();
        let c = [5_000.0, 5_000.0];
        let deck = [0.5f64, 0.866]; // the bridge runs 30° off north
        let channel = [deck[1], -deck[0]];
        let at = |u: f64, v: f64| [c[0] + deck[0] * u + channel[0] * v, c[1] + deck[1] * u + channel[1] * v];
        let rect = |u0: f64, u1: f64| {
            let q = [at(u0, -10.0), at(u1, -10.0), at(u1, 10.0), at(u0, 10.0)];
            [[q[0], q[1], q[2]], [q[0], q[2], q[3]]]
        };
        // Fixed spans from shore to shore, either side of the opening.
        for t in rect(-8_000.0, -15.0).into_iter().chain(rect(15.0, 8_000.0)) {
            grid.stamp_triangle(t, true);
        }
        let opening = rect(-15.0, 15.0);
        for t in opening {
            grid.stamp_triangle(t, false);
        }
        let west = grid.cell_of([2_000.0, 5_000.0]).unwrap();
        let east = grid.cell_of([8_000.0, 5_000.0]).unwrap();
        grid.finalize();
        assert!(!grid.component(west, false).get(east.0, east.1), "the spans bleed over the opening");

        assert!(grid.open_gate(&opening, &[]));
        grid.finalize();
        assert!(grid.component(west, false).get(east.0, east.1), "the carved opening joins the water");
        let mut p = params();
        p.gates = Gates::new(grid.gates.clone(), 400.0);
        find_path(&grid, west, east, &p).expect("through the opening");
        // And without the fade, the offing alone closes it again.
        assert!(find_path(&grid, west, east, &params()).is_err());
    }

    /// A 60 m channel at 30° across a 50 m grid: no cell fits between the
    /// shores, so the strict raster has no channel at all — the old failure
    /// east of Aalborg. The loose raster keeps a chain of cell centres in
    /// it, and a 10 m corridor grid along that chain finds the channel open
    /// under the strict rules.
    #[test]
    fn a_channel_the_strict_raster_closes_is_found_loosely_and_passed_finely() {
        let (sin, cos) = (30f64.to_radians().sin(), 30f64.to_radians().cos());
        let along = |t: f64, off: f64| [t * cos - off * sin, 1_000.0 + t * sin + off * cos];
        let shores = |g: &mut Grid| {
            for (near, far) in [(30.0, 3_000.0), (-30.0, -3_000.0)] {
                let q = [along(-500.0, near), along(4_000.0, near), along(4_000.0, far), along(-500.0, far)];
                g.stamp_triangle([q[0], q[1], q[2]], true);
                g.stamp_triangle([q[0], q[2], q[3]], true);
            }
        };
        let (west, east) = (along(200.0, 0.0), along(3_000.0, 0.0));

        let mut coarse = Grid::new([0.0, 0.0], [3_000.0, 3_000.0], 50.0);
        shores(&mut coarse);
        coarse.finalize();
        // The ends' own cells may have their centres on a shore: freed into
        // the loose water, as the planner frees them.
        let mut way_params = SearchParams::fixed(0.0, 0.0);
        way_params.loose = true;
        let w = nudge(&coarse, coarse.cell_of(west).unwrap(), &way_params, 100.0).unwrap();
        let e = nudge(&coarse, coarse.cell_of(east).unwrap(), &way_params, 100.0).unwrap();
        assert!(coarse.is_blocked(w.0, w.1), "strictly, the channel is shut");
        assert!(!coarse.component(w, false).get(e.0, e.1));
        assert!(coarse.component(w, true).get(e.0, e.1), "loosely, it is open");
        let way = find_path(&coarse, w, e, &way_params).expect("the loose way");

        let along_way: Vec<[f64; 2]> = way.iter().map(|&(x, y)| coarse.centre(x, y)).collect();
        let mut fine = Grid::corridor([0.0, 0.0], [3_000.0, 3_000.0], 10.0, &along_way, 300.0);
        shores(&mut fine);
        fine.finalize();
        let (fw, fe) = (fine.cell_of(west).unwrap(), fine.cell_of(east).unwrap());
        let path = find_path(&fine, fw, fe, &SearchParams::fixed(10.0, 10.0)).expect("the fine route");
        assert!(path.iter().all(|&(x, y)| !fine.is_blocked(x, y)));
    }

    /// A corridor grid holds the tiles near its points and nothing else, and
    /// what it does not hold is closed.
    #[test]
    fn a_corridor_grid_holds_only_the_way() {
        let g = Grid::corridor([0.0, 0.0], [10_000.0, 10_000.0], 10.0, &[[500.0, 500.0]], 100.0);
        let near = g.cell_of([520.0, 480.0]).unwrap();
        let far = g.cell_of([9_000.0, 9_000.0]).unwrap();
        assert!(g.holds(near.0, near.1) && !g.is_blocked(near.0, near.1));
        assert!(!g.holds(far.0, far.1) && g.is_blocked(far.0, far.1));
        assert_eq!(g.hazard_distance(far.0, far.1), 0.0);
    }

    #[test]
    fn nudging_finds_the_water_beside_a_marina() {
        let mut grid = open();
        island(&mut grid);
        // A start inside the island.
        let buried = grid.cell_of([5_000.0, 5_000.0]).unwrap();
        let freed = nudge(&grid, buried, &params(), 3_000.0)
            .expect("open water within 3 km");
        assert!(grid.passable(freed.0, freed.1, params().offing_min_m));
        // And a hopeless case gives None, not a spin.
        assert!(nudge(&grid, buried, &params(), 200.0).is_none());
    }

    /// Land as an axis-aligned block.
    fn block(grid: &mut Grid, x0: f64, y0: f64, x1: f64, y1: f64) {
        grid.stamp_triangle([[x0, y0], [x1, y0], [x1, y1]], true);
        grid.stamp_triangle([[x0, y0], [x1, y1], [x0, y1]], true);
    }

    /// A leg exactly through the corner where four cells meet touches all
    /// four: two walls that meet at a corner leave no way between them.
    #[test]
    fn a_leg_through_a_corner_touches_both_cells_beside_it() {
        for (from, to) in [([0.5, 0.5], [1.5, 1.5]), ([1.5, 0.5], [0.5, 1.5])] {
            for shut in [None, Some((0, 0)), Some((1, 0)), Some((0, 1)), Some((1, 1))] {
                let mut hit = false;
                traverse([0.0, 0.0], 1.0, from, to, |x, y| {
                    hit |= Some((x, y)) == shut;
                    !hit
                });
                assert_eq!(hit, shut.is_some(), "{from:?} to {to:?}, {shut:?} shut");
            }
        }
    }

    /// The harbour the old router could not leave: a basin with a 150 m
    /// entrance, well inside any sensible offing. Tapered at the ends, the
    /// route leaves through the entrance; far from the ends the offing is
    /// still kept.
    #[test]
    fn a_marina_with_a_narrow_entrance_can_be_left() {
        let mut grid = Grid::new([0.0, 0.0], [10_000.0, 10_000.0], 25.0);
        // Basin walls round (1000..3000, 1000..3000), entrance on the east
        // side at y 1925..2075.
        block(&mut grid, 800.0, 800.0, 3200.0, 1000.0);
        block(&mut grid, 800.0, 3000.0, 3200.0, 3200.0);
        block(&mut grid, 800.0, 800.0, 1000.0, 3200.0);
        block(&mut grid, 3000.0, 800.0, 3200.0, 1925.0);
        block(&mut grid, 3000.0, 2075.0, 3200.0, 3200.0);
        grid.finalize();
        let (a, b) = ([2000.0, 2000.0], [9000.0, 9000.0]);
        let start = grid.cell_of(a).unwrap();
        let goal = grid.cell_of(b).unwrap();

        // A fixed 370 m offing: the entrance is closed and the berth with it.
        assert!(find_path(&grid, start, goal, &SearchParams::fixed(370.0, 900.0)).is_err());

        let params = SearchParams {
            offing_hard_m: 20.0,
            offing_min_m: 370.0,
            offing_soft_m: 900.0,
            ends: vec![a, b],
            taper_m: 1_850.0,
            gates: Gates::default(),
            loose: false,
        };
        let path = find_path(&grid, start, goal, &params).expect("out through the entrance");
        let pulled = string_pull(&grid, &path, &params);
        for w in pulled.windows(2) {
            assert!(grid.segment_clear_by(w[0], w[1], &params));
        }
        // Away from the ends the preferred offing is kept where the water
        // allows it.
        for &(x, y) in &path {
            let p = grid.centre(x, y);
            if params.fade(p) >= 1.0 {
                assert!(grid.hazard_distance(x, y) >= 370.0, "cell ({x},{y}) hugs the shore");
            }
        }
    }

    /// Where the only water is a channel narrower than the preferred offing,
    /// the route uses it rather than calling the passage impossible.
    #[test]
    fn a_narrow_channel_is_used_when_it_is_the_only_way() {
        let mut grid = Grid::new([0.0, 0.0], [20_000.0, 10_000.0], 25.0);
        // A wall across the middle with a 200 m channel through it.
        block(&mut grid, 9_000.0, -100.0, 11_000.0, 4_900.0);
        block(&mut grid, 9_000.0, 5_100.0, 11_000.0, 10_100.0);
        grid.finalize();
        let (a, b) = ([2_000.0, 5_000.0], [18_000.0, 5_000.0]);
        let params = SearchParams {
            offing_hard_m: 20.0,
            offing_min_m: 370.0,
            offing_soft_m: 900.0,
            ends: vec![a, b],
            taper_m: 1_850.0,
            gates: Gates::default(),
            loose: false,
        };
        let path = find_path(&grid, grid.cell_of(a).unwrap(), grid.cell_of(b).unwrap(), &params)
            .expect("through the channel");
        assert!(path.iter().all(|&(x, y)| !grid.is_blocked(x, y)));
    }

    /// A basin shut by a fixed bridge is its own water: an end snapped into
    /// it could never be reached, so the snap must look for connected water.
    #[test]
    fn an_end_snaps_to_water_that_connects() {
        let mut grid = Grid::new([0.0, 0.0], [10_000.0, 10_000.0], 25.0);
        // A closed basin (1000..2000)² next to the start point on land.
        block(&mut grid, 800.0, 800.0, 2200.0, 1000.0);
        block(&mut grid, 800.0, 2000.0, 2200.0, 2200.0);
        block(&mut grid, 800.0, 800.0, 1000.0, 2200.0);
        block(&mut grid, 2000.0, 800.0, 2200.0, 2200.0);
        // Land between the basin and the open sea, the start on it.
        block(&mut grid, 2200.0, 800.0, 2700.0, 2200.0);
        grid.finalize();
        let on_land = grid.cell_of([2150.0, 1500.0]).unwrap();
        let loose = SearchParams::fixed(0.0, 0.0);
        let sea = grid.component(grid.cell_of([9_000.0, 9_000.0]).unwrap(), false);
        let snapped = nudge_into(&grid, on_land, &loose, 1_000.0, Some(&sea)).expect("the sea");
        assert!(sea.get(snapped.0, snapped.1));
        // The plain nearest water is the closed basin — the old answer.
        let nearest = nudge(&grid, on_land, &loose, 1_000.0).unwrap();
        assert!(!sea.get(nearest.0, nearest.1));
    }

    /// On a grid that starts closed, only charted coverage is water, and
    /// the grid can say which closed cells are merely uncharted.
    #[test]
    fn uncharted_water_is_closed_and_known_as_uncharted() {
        let mut grid = open();
        grid.close_all();
        clear(&mut grid, [[0.0, 0.0], [5_000.0, 0.0], [5_000.0, 10_000.0]]);
        clear(&mut grid, [[0.0, 0.0], [5_000.0, 10_000.0], [0.0, 10_000.0]]);
        grid.finalize();
        let (x, y) = grid.cell_of([8_000.0, 5_000.0]).unwrap();
        assert!(grid.is_blocked(x, y) && !grid.is_covered(x, y));
        let (x, y) = grid.cell_of([2_000.0, 5_000.0]).unwrap();
        assert!(!grid.is_blocked(x, y) && grid.is_covered(x, y));
    }

    #[test]
    fn segments_are_clipped_to_the_grid_before_they_are_walked() {
        let (lo, hi) = ([0.0, 0.0], [10.0, 10.0]);
        let (a, b) = clip_segment([-10.0, 5.0], [20.0, 5.0], lo, hi).unwrap();
        assert_eq!((a, b), ([0.0, 5.0], [10.0, 5.0]));
        assert!(clip_segment([-10.0, -10.0], [-5.0, 20.0], lo, hi).is_none());
    }

    /// A soft area is a cost, not a wall: a band across the whole passage is
    /// crossed, and the crossing is reported.
    #[test]
    fn a_soft_band_across_the_whole_passage_is_crossed_not_a_wall() {
        let mut grid = open();
        // A soft band across the middle (an exercise area, say).
        let (a, b, c, d) = (
            [0.0, 4_500.0],
            [10_000.0, 4_500.0],
            [10_000.0, 5_500.0],
            [0.0, 5_500.0],
        );
        grid.care = true;
        grid.stamp_triangle([a, b, c], false);
        grid.stamp_triangle([a, c, d], false);
        grid.care = false;
        grid.finalize();
        let (x, y) = grid.cell_of([5_000.0, 5_000.0]).unwrap();
        assert!(!grid.is_blocked(x, y) && grid.soft_cost(x, y) > 0.0);

        let start = grid.cell_of([5_000.0, 1_000.0]).unwrap();
        let goal = grid.cell_of([5_000.0, 9_000.0]).unwrap();
        let path = find_path(&grid, start, goal, &params()).expect("soft is not hard");
        let pulled = string_pull(&grid, &path, &params());
        assert!(pulled.windows(2).any(|w| grid.segment_asks_care(w[0], w[1])));
    }

    /// Where going round a soft area costs little, the route goes round.
    /// The straight line here runs four kilometres through it; the way
    /// round, a few hundred metres longer, touches it at most at a corner.
    #[test]
    fn soft_areas_are_avoided_when_avoidance_is_cheap() {
        let mut grid = open();
        block_soft(&mut grid, 3_000.0, 4_500.0, 7_000.0, 5_500.0);
        grid.finalize();
        let start = grid.cell_of([500.0, 5_000.0]).unwrap();
        let goal = grid.cell_of([9_500.0, 5_000.0]).unwrap();
        let path = find_path(&grid, start, goal, &params()).unwrap();
        let soft_cells = path.iter().filter(|&&(x, y)| grid.soft_cost(x, y) > 0.0).count();
        assert!(soft_cells <= 2, "{soft_cells} cells of the route lie in the soft area");
    }

    /// A soft axis-aligned block.
    fn block_soft(grid: &mut Grid, x0: f64, y0: f64, x1: f64, y1: f64) {
        grid.stamp_triangle([[x0, y0], [x1, y0], [x1, y1]], false);
        grid.stamp_triangle([[x0, y0], [x1, y1], [x0, y1]], false);
    }
}
