//! What the finer charts in a tile vouch for, and the cutting away of a
//! coarser chart's own marks there.
//!
//! The depth and land fills of the coarser chart stay under the finer one
//! (its coverage says where it has data, not that every metre of it is
//! painted). Everything drawn over those fills has no business there: a
//! coarse depth contour, coastline or dredged channel across a harbour chart
//! that knows better.

use super::TileBounds;

type P = [f64; 2];

/// A corner of an area, with what varies across it (the relief's shade).
pub type Corner = [f64; 3];

/// The coverage of the finer charts, as far as it reaches into one tile.
pub struct Finer {
    /// Anticlockwise.
    tris: Vec<[P; 3]>,
}

/// Which side of the line `a`–`b` is `p` on: positive to its left.
fn side(a: P, b: P, p: P) -> f64 {
    (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])
}

fn meets(points: &[P], min: P, max: P) -> bool {
    (0..2).all(|i| {
        let lo = points.iter().fold(f64::MAX, |m, p| m.min(p[i]));
        let hi = points.iter().fold(f64::MIN, |m, p| m.max(p[i]));
        lo < max[i] && hi > min[i]
    })
}

impl Finer {
    pub fn new(coverage: &[[P; 3]], tile: &TileBounds) -> Self {
        let tris = coverage
            .iter()
            .filter(|t| meets(&t[..], [tile.min_x, tile.min_y], [tile.max_x, tile.max_y]))
            .filter_map(|&[a, b, c]| match side(a, b, c) {
                s if s > 0.0 => Some([a, b, c]),
                s if s < 0.0 => Some([a, c, b]),
                _ => None,
            })
            .collect();
        Self { tris }
    }

    pub fn none() -> Self {
        Self { tris: Vec::new() }
    }

    pub fn is_empty(&self) -> bool {
        self.tris.is_empty()
    }

    /// The parts of a line outside the coverage, each with how far along the
    /// line it starts.
    pub fn cut_line(&self, line: Vec<P>) -> Vec<(Vec<P>, f64)> {
        if self.tris.is_empty() {
            return vec![(line, 0.0)];
        }
        let mut parts: Vec<(Vec<P>, f64)> = Vec::new();
        let mut open = false;
        let mut along = 0.0;
        for w in line.windows(2) {
            let (a, b) = (w[0], w[1]);
            let length = (b[0] - a[0]).hypot(b[1] - a[1]);
            if length <= 0.0 {
                continue;
            }
            let at = |t: f64| [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t];
            // Less than this between two triangles is their shared edge.
            let seam = 0.01 / length;
            let mut covered: Vec<(f64, f64)> = self.tris.iter().filter_map(|t| inside(a, b, t)).collect();
            covered.sort_by(|x, y| x.0.total_cmp(&y.0));
            let mut free = Vec::new();
            let mut from = 0.0;
            for (lo, hi) in covered {
                if lo > from + seam {
                    free.push((from, lo));
                }
                from = hi.max(from);
            }
            if from + seam < 1.0 || (from == 0.0 && free.is_empty()) {
                free.push((from, 1.0));
            }
            let mut reaches_end = false;
            for (lo, hi) in free {
                if lo == 0.0 && open {
                    parts.last_mut().unwrap().0.push(at(hi));
                } else {
                    parts.push((vec![at(lo), at(hi)], along + lo * length));
                }
                reaches_end = hi >= 1.0;
            }
            open = reaches_end;
            along += length;
        }
        parts
    }

    /// What is left of a triangle outside the coverage, as triangles.
    pub fn cut_triangle(&self, tri: [Corner; 3]) -> Vec<[Corner; 3]> {
        let mut left: Vec<Vec<Corner>> = vec![tri.to_vec()];
        for t in &self.tris {
            let mut next = Vec::with_capacity(left.len());
            for piece in left {
                let flat: Vec<P> = piece.iter().map(|c| [c[0], c[1]]).collect();
                let min = [0, 1].map(|i| t.iter().fold(f64::MAX, |m, p| m.min(p[i])));
                let max = [0, 1].map(|i| t.iter().fold(f64::MIN, |m, p| m.max(p[i])));
                if !meets(&flat, min, max) {
                    next.push(piece);
                    continue;
                }
                // Slice off what lies outside each side in turn; what is
                // then left is inside all three.
                let mut rest = piece.clone();
                let mut slices = Vec::new();
                for i in 0..3 {
                    let (inner, outer) = split(&rest, t[i], t[(i + 1) % 3]);
                    slices.push(outer);
                    rest = inner;
                }
                if area(&rest) <= 0.0 {
                    next.push(piece); // they do not overlap: leave it whole
                } else {
                    next.extend(slices.into_iter().filter(|s| area(s) > 0.0));
                }
            }
            left = next;
            if left.is_empty() {
                break;
            }
        }
        left.iter().flat_map(|p| (1..p.len().saturating_sub(1)).map(|i| [p[0], p[i], p[i + 1]])).collect()
    }
}

/// The part of the segment inside a triangle, as fractions of its length.
fn inside(a: P, b: P, t: &[P; 3]) -> Option<(f64, f64)> {
    let (mut lo, mut hi) = (0.0f64, 1.0f64);
    for i in 0..3 {
        let (sa, sb) = (side(t[i], t[(i + 1) % 3], a), side(t[i], t[(i + 1) % 3], b));
        if sa < 0.0 && sb < 0.0 {
            return None;
        }
        if sa < 0.0 {
            lo = lo.max(sa / (sa - sb));
        } else if sb < 0.0 {
            hi = hi.min(sa / (sa - sb));
        }
    }
    (hi > lo).then_some((lo, hi))
}

/// A convex piece cut along a line: what is to its left, and to its right.
fn split(piece: &[Corner], a: P, b: P) -> (Vec<Corner>, Vec<Corner>) {
    let (mut left, mut right) = (Vec::new(), Vec::new());
    for (i, &c) in piece.iter().enumerate() {
        let d = piece[(i + 1) % piece.len()];
        let (sc, sd) = (side(a, b, [c[0], c[1]]), side(a, b, [d[0], d[1]]));
        if sc >= 0.0 {
            left.push(c);
        }
        if sc <= 0.0 {
            right.push(c);
        }
        if (sc > 0.0 && sd < 0.0) || (sc < 0.0 && sd > 0.0) {
            let t = sc / (sc - sd);
            let m = [0, 1, 2].map(|k| c[k] + (d[k] - c[k]) * t);
            left.push(m);
            right.push(m);
        }
    }
    (left, right)
}

/// Twice nothing if it is a sliver under a square decimetre.
fn area(piece: &[Corner]) -> f64 {
    let twice: f64 = (1..piece.len().saturating_sub(1))
        .map(|i| side([piece[0][0], piece[0][1]], [piece[i][0], piece[i][1]], [piece[i + 1][0], piece[i + 1][1]]).abs())
        .sum();
    if twice > 0.02 { twice } else { 0.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A finer chart over the middle of a 100 m tile: x 40 to 60, all y.
    fn band() -> Finer {
        let (a, b, c, d) = ([40.0, -10.0], [60.0, -10.0], [60.0, 110.0], [40.0, 110.0]);
        // One of the two the wrong way round, as charts have them.
        Finer::new(&[[a, b, c], [a, d, c]], &TileBounds::new(0.0, 100.0, 0.0, 100.0))
    }

    #[test]
    fn a_line_stops_where_the_finer_chart_begins_and_goes_on_behind_it() {
        let parts = band().cut_line(vec![[0.0, 50.0], [10.0, 50.0], [80.0, 50.0], [90.0, 50.0]]);
        assert_eq!(parts.len(), 2, "{parts:?}");
        let near = |got: &[P], want: &[P]| {
            assert_eq!(got.len(), want.len(), "{got:?}");
            assert!(got.iter().zip(want).all(|(g, w)| (g[0] - w[0]).hypot(g[1] - w[1]) < 1e-6), "{got:?}");
        };
        near(&parts[0].0, &[[0.0, 50.0], [10.0, 50.0], [40.0, 50.0]]);
        near(&parts[1].0, &[[60.0, 50.0], [80.0, 50.0], [90.0, 50.0]]);
        assert!(parts[0].1 == 0.0 && (parts[1].1 - 60.0).abs() < 1e-6, "the symbols along it keep their places");

        assert!(band().cut_line(vec![[45.0, 0.0], [55.0, 90.0]]).is_empty(), "all of it covered, across the seam");
        assert_eq!(band().cut_line(vec![[0.0, 0.0], [30.0, 90.0]]).len(), 1);
        let whole = vec![[0.0, 0.0], [90.0, 90.0]];
        assert_eq!(Finer::none().cut_line(whole.clone()), vec![(whole, 0.0)]);
    }

    /// Whatever triangle: each point of it is in exactly what is left, or
    /// under the finer chart.
    #[test]
    fn an_area_keeps_exactly_what_the_finer_chart_does_not_cover() {
        let finer = band();
        let mut seed = 7u64;
        let mut next = || {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) as f64 / (1u64 << 31) as f64 * 100.0
        };
        let holds = |t: &[Corner; 3], p: P| {
            let s = |i: usize| side([t[i][0], t[i][1]], [t[(i + 1) % 3][0], t[(i + 1) % 3][1]], p);
            (s(0) > 0.0) == (s(1) > 0.0) && (s(1) > 0.0) == (s(2) > 0.0)
        };
        let mut both = 0;
        for _ in 0..200 {
            let tri = [0; 3].map(|_| [next(), next(), 1.0]);
            let left = finer.cut_triangle(tri);
            for _ in 0..50 {
                let p = [next(), next()];
                // Not on a border, where rounding decides.
                if (p[0] - 40.0).abs() < 0.05 || (p[0] - 60.0).abs() < 0.05 {
                    continue;
                }
                let want = holds(&tri, p) && !(40.0..60.0).contains(&p[0]);
                let times = left.iter().filter(|t| holds(t, p)).count();
                assert_eq!(times, want as usize, "{tri:?} at {p:?}");
                both += want as usize;
            }
        }
        assert!(both > 200, "{both} points looked at");
    }
}
