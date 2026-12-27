//! Locks: the way in and out of most of the world's canals.
//!
//! A lock is drawn as a chamber a boat's width or two across, walled on both
//! sides and shut by a gate at each end, so on a routing grid it is solid
//! wall. It is opened here on the chart's own geometry instead: a straight
//! lane from one gate through the next and out into free water, carved only
//! where nothing but the gates themselves stands in it.
//!
//! It takes two gates. A single one is a dry dock, a sluice or a barrage, and
//! stays shut, as does any gate the chart does not call a lock's.

use super::{grid::point_in_triangle, grid::Grid, hazards, ChartSource, SafetyConfig, Severity};
use crate::senc::s57_code_to_acronym;

/// Clear water needed either side of the lane's middle, ground metres.
const HALF_LANE_M: f64 = 3.0;
/// The longest chamber, gate to gate: the largest sea locks are 500 m.
const MAX_CHAMBER_M: f64 = 600.0;
/// How far beyond the gates a lane may run between the approach walls.
const MAX_APPROACH_M: f64 = 300.0;
/// The lane's outer ends are looked for in steps of this.
const STEP_M: f64 = 10.0;

/// A lock gate: its two ends, Mercator.
pub(super) type Gate = [[f64; 2]; 2];

pub(super) fn middle(g: &Gate) -> [f64; 2] {
    [(g[0][0] + g[1][0]) / 2.0, (g[0][1] + g[1][1]) / 2.0]
}

fn dist(a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

/// The point `d` beyond `b` on the way from `a`.
fn beyond(a: [f64; 2], b: [f64; 2], d: f64) -> [f64; 2] {
    let f = d / dist(a, b);
    [b[0] + (b[0] - a[0]) * f, b[1] + (b[1] - a[1]) * f]
}

/// The gate drawn by these points: its two that are furthest apart. A mitre
/// gate is a V whose point stands in the channel.
pub(super) fn gate(points: &[[f64; 2]]) -> Option<Gate> {
    let mut best: Option<Gate> = None;
    for (i, &a) in points.iter().enumerate() {
        for &b in &points[i + 1..] {
            if best.is_none_or(|g| dist(a, b) > dist(g[0], g[1])) {
                best = Some([a, b]);
            }
        }
    }
    best.filter(|g| dist(g[0], g[1]) > 0.0)
}

/// Do two segments touch?
pub(super) fn cross(a: [f64; 2], b: [f64; 2], c: [f64; 2], d: [f64; 2]) -> bool {
    let side = |p: [f64; 2], q: [f64; 2], r: [f64; 2]| {
        (q[0] - p[0]) * (r[1] - p[1]) - (q[1] - p[1]) * (r[0] - p[0])
    };
    side(a, b, c) * side(a, b, d) <= 0.0 && side(c, d, a) * side(c, d, b) <= 0.0
}

/// What stands near the locks, exactly as charted.
struct Walls {
    triangles: Vec<[[f64; 2]; 3]>,
    segments: Vec<[[f64; 2]; 2]>,
    points: Vec<[f64; 2]>,
}

impl Walls {
    /// Everything that stops this boat near `gates`, on charts at least as
    /// detailed as the one that draws them (`scale`). The gates are left
    /// out, and so is a chamber whose depth is not given: the lock keeper
    /// knows it, and the route says to ask.
    fn near(gates: &[Gate], sources: &[&ChartSource<'_>], safety: &SafetyConfig, scale: i64, k: f64) -> Self {
        let reach = (MAX_CHAMBER_M + MAX_APPROACH_M) * k;
        let boxes: Vec<[f64; 4]> = gates
            .iter()
            .map(middle)
            .map(|m| [m[0] - reach, m[1] - reach, m[0] + reach, m[1] + reach])
            .collect();
        let near = |pts: &[[f64; 2]]| {
            let lo = |i: usize| pts.iter().map(|p| p[i]).fold(f64::MAX, f64::min);
            let hi = |i: usize| pts.iter().map(|p| p[i]).fold(f64::MIN, f64::max);
            let b = [lo(0), lo(1), hi(0), hi(1)];
            boxes.iter().any(|x| b[0] <= x[2] && b[2] >= x[0] && b[1] <= x[3] && b[3] >= x[1])
        };
        let mut w = Self { triangles: Vec::new(), segments: Vec::new(), points: Vec::new() };
        for s in sources.iter().filter(|s| s.info.native_scale as i64 <= scale) {
            let (lat, lon) = (s.info.ref_lat, s.info.ref_lon);
            let (rx, ry) = crate::tiles::latlon_to_mercator(lat, lon);
            let global = |p: [f32; 2]| [rx + p[0] as f64, ry + p[1] as f64];
            for f in &s.data.features {
                let acronym = s57_code_to_acronym(f.type_code);
                if acronym == "SOUNDG" {
                    for p in f.multipoint_geometry.iter().flat_map(|m| &m.points) {
                        let at = global([p[0], p[1]]);
                        if (p[2] as f64) < safety.safety_contour_m() && near(&[at]) {
                            w.points.push(at);
                        }
                    }
                    continue;
                }
                let depth_unknown = acronym == "UNSARE"
                    || (matches!(acronym, "DEPARE" | "DRGARE") && f.drval1().is_none());
                if hazards::classify(f, safety) != Some(Severity::Hard)
                    || hazards::is_lock_gate(f)
                    || depth_unknown
                {
                    continue;
                }
                if let Some(g) = &f.area_geometry {
                    g.for_each_triangle_global(lat, lon, |t| {
                        if near(&t) {
                            w.triangles.push(t);
                        }
                    });
                }
                if let Some(g) = &f.line_geometry {
                    for ring in g.resolve(&s.data.edge_table) {
                        for e in ring.windows(2) {
                            let e = [global([e[0][0], e[0][1]]), global([e[1][0], e[1][1]])];
                            if near(&e) {
                                w.segments.push(e);
                            }
                        }
                    }
                }
                if let Some(p) = &f.point_geometry {
                    let (x, y) = crate::tiles::latlon_to_mercator(p.x, p.y);
                    if near(&[[x, y]]) {
                        w.points.push([x, y]);
                    }
                }
            }
        }
        w
    }

    /// Is the lane from `a` to `b` clear, `half` either side of its middle?
    fn clear(&self, a: [f64; 2], b: [f64; 2], half: f64) -> bool {
        let len = dist(a, b).max(1e-9);
        let n = [-(b[1] - a[1]) / len * half, (b[0] - a[0]) / len * half];
        let lane = [
            [a[0] + n[0], a[1] + n[1]],
            [b[0] + n[0], b[1] + n[1]],
            [b[0] - n[0], b[1] - n[1]],
            [a[0] - n[0], a[1] - n[1]],
        ];
        let halves = [[lane[0], lane[1], lane[2]], [lane[0], lane[2], lane[3]]];
        let inside = |p: [f64; 2]| halves.iter().any(|t| point_in_triangle(p, *t));
        let hit = |p: [f64; 2], q: [f64; 2]| {
            inside(p) || (0..4).any(|i| cross(p, q, lane[i], lane[(i + 1) % 4]))
        };
        !self.points.iter().any(|p| inside(*p))
            && !self.segments.iter().any(|s| hit(s[0], s[1]))
            && !self.triangles.iter().any(|t| {
                point_in_triangle(a, *t) || (0..3).any(|i| hit(t[i], t[(i + 1) % 3]))
            })
    }
}

/// Open every lock on the grid: `gates` are the lock gates left after
/// quilting, each with the scale of the chart that draws it. Done last, over
/// every chart.
pub(super) fn open_locks(
    grid: &mut Grid,
    gates: &[(Gate, i64)],
    sources: &[&ChartSource<'_>],
    safety: &SafetyConfig,
) {
    let Some(first) = gates.first() else { return };
    let (lat, _) = crate::tiles::mercator_to_latlon(first.0[0][0], first.0[0][1]);
    let k = 1.0 / lat.to_radians().cos();
    let half = HALF_LANE_M * k;
    let lines: Vec<Gate> = gates.iter().map(|g| g.0).collect();
    let scale = gates.iter().map(|g| g.1).max().unwrap_or(0);
    let walls = Walls::near(&lines, sources, safety, scale, k);
    let mut used = vec![false; lines.len()];
    for i in 0..lines.len() {
        for j in i + 1..lines.len() {
            let (a, b) = (middle(&lines[i]), middle(&lines[j]));
            let d = dist(a, b);
            if !(STEP_M * k..=MAX_CHAMBER_M * k).contains(&d) || !walls.clear(a, b, half) {
                continue;
            }
            // Out past the approach walls, to three cells of free water.
            let mut ends = [a, b];
            for (end, from) in ends.iter_mut().zip([b, a]) {
                let gate = *end;
                let mut free = 0;
                for s in 1..=(MAX_APPROACH_M / STEP_M) as usize {
                    let p = beyond(from, gate, s as f64 * STEP_M * k);
                    if !walls.clear(gate, p, half) || free as f64 * STEP_M * k >= 3.0 * grid.res {
                        break;
                    }
                    *end = p;
                    free = match grid.cell_of(p) {
                        Some((x, y)) if !grid.is_blocked(x, y) => free + 1,
                        _ => 0,
                    };
                }
            }
            // Its whole width, which is clear: a chain of single cells would
            // have the route zigzag from one to the next.
            let len = dist(ends[0], ends[1]);
            let n = [-(ends[1][1] - ends[0][1]) / len * half, (ends[1][0] - ends[0][0]) / len * half];
            for side in [-1.0, 0.0, 1.0] {
                let [p, q] = ends.map(|e| [e[0] + n[0] * side, e[1] + n[1] * side]);
                grid.open_lane(p, q);
            }
            grid.gates.extend([ends[0], a, b, ends[1]]);
            used[i] = true;
            used[j] = true;
        }
    }
    // Remembered a little longer than drawn, so a route a cell off the
    // middle still counts as through the gate.
    grid.locks.extend(lines.iter().zip(used).filter(|(_, u)| *u).map(|(g, _)| {
        [beyond(g[1], g[0], STEP_M * k), beyond(g[0], g[1], STEP_M * k)]
    }));
}
