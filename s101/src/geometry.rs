//! Which depth areas an object lies on. Follows tile57 (see NOTICE).

type Point = [f64; 2];
pub(crate) type Parts = Vec<Vec<Point>>;

/// A position this near to a boundary, in metres, is on it. Objects that
/// share an edge have the same vertices, so this only takes up rounding.
const ON_BOUNDARY: f64 = 0.1;

#[derive(Clone, Copy)]
struct Bounds {
    min: Point,
    max: Point,
}

impl Bounds {
    fn of<'a>(points: impl IntoIterator<Item = &'a Point>) -> Self {
        let mut b = Self { min: [f64::INFINITY; 2], max: [f64::NEG_INFINITY; 2] };
        for p in points {
            for i in 0..2 {
                b.min[i] = b.min[i].min(p[i]);
                b.max[i] = b.max[i].max(p[i]);
            }
        }
        b
    }

    fn meets(&self, other: &Bounds) -> bool {
        (0..2).all(|i| self.min[i] <= other.max[i] + ON_BOUNDARY && other.min[i] <= self.max[i] + ON_BOUNDARY)
    }
}

/// An area of the chart: a depth area, land.
pub(crate) struct Area {
    /// The least depth, DRVAL1. `None` when the chart does not say.
    pub least_depth: Option<f64>,
    pub unsurveyed: bool,
    outline: Outline,
}

pub(crate) enum Shape {
    Point(Point),
    Line(Outline),
    Area(Outline),
}

/// Sides that follow each other and are looked up together. A sea can have
/// tens of thousands, and only the few near an object need a look.
const STRETCH: usize = 32;

/// Lines or rings.
pub(crate) struct Outline {
    parts: Parts,
    bounds: Bounds,
    /// Of each stretch: its bounds, the part it is in, and its first side.
    stretches: Vec<(Bounds, usize, usize)>,
}

impl Outline {
    pub fn new(parts: Parts) -> Self {
        let mut stretches = Vec::new();
        for (i, part) in parts.iter().enumerate() {
            for first in (0..part.len()).step_by(STRETCH) {
                // The last point of a stretch is the first of the next.
                let points = (first..=first + STRETCH).map(|n| &part[n % part.len()]).take(part.len() - first + 1);
                stretches.push((Bounds::of(points), i, first));
            }
        }
        Self { bounds: Bounds::of(parts.iter().flatten()), parts, stretches }
    }

    /// The sides of the stretches that `wanted` picks by their bounds.
    fn sides_where<'a>(&'a self, wanted: impl Fn(&Bounds) -> bool + 'a) -> impl Iterator<Item = (Point, Point)> + 'a {
        let picked = self.stretches.iter().filter(move |(b, ..)| wanted(b));
        picked.flat_map(|&(_, part, first)| {
            let ring = &self.parts[part];
            (first..ring.len().min(first + STRETCH)).map(|i| side(ring, i))
        })
    }

    fn sides_near(&self, bounds: Bounds) -> impl Iterator<Item = (Point, Point)> + '_ {
        self.sides_where(move |b| b.meets(&bounds))
    }
}

impl Area {
    pub fn new(rings: Parts, least_depth: Option<f64>, unsurveyed: bool) -> Self {
        Self { least_depth, unsurveyed, outline: Outline::new(rings) }
    }

    pub fn contains(&self, p: Point) -> bool {
        inside(p, &self.outline)
    }

    /// Whether an object lies on this area (S-52 PresLib 13.2.19). A point or
    /// a line on the boundary does. An area must share more than the boundary.
    pub fn carries(&self, shape: &Shape) -> bool {
        match shape {
            Shape::Point(p) => self.contains(*p) || on_boundary(*p, &self.outline),
            Shape::Line(line) => runs_inside(line, &self.outline, true),
            Shape::Area(rings) => {
                runs_inside(rings, &self.outline, false)
                    // The object covers the whole area,
                    || runs_inside(&self.outline, rings, false)
                    // or has the same outline.
                    || rings.bounds.meets(&self.outline.bounds)
                        && representative_point(shape).is_some_and(|p| self.contains(p) && !on_boundary(p, &self.outline))
            }
        }
    }
}

/// Even-odd, by the sides to the right of the point: a hole is outside.
fn inside(p: Point, rings: &Outline) -> bool {
    let mut inside = false;
    for (a, b) in rings.sides_where(|b| b.min[1] <= p[1] && p[1] <= b.max[1] && p[0] <= b.max[0]) {
        if (a[1] > p[1]) != (b[1] > p[1]) && p[0] < (b[0] - a[0]) * (p[1] - a[1]) / (b[1] - a[1]) + a[0] {
            inside = !inside;
        }
    }
    inside
}

/// One side of a ring, closed whether or not its last point is its first.
fn side(ring: &[Point], i: usize) -> (Point, Point) {
    (ring[i], ring[(i + 1) % ring.len()])
}

fn on_segment(p: Point, (a, b): (Point, Point)) -> bool {
    let d = [b[0] - a[0], b[1] - a[1]];
    let length2 = d[0] * d[0] + d[1] * d[1];
    let t = if length2 == 0.0 { 0.0 } else { (((p[0] - a[0]) * d[0] + (p[1] - a[1]) * d[1]) / length2).clamp(0.0, 1.0) };
    (p[0] - a[0] - t * d[0]).hypot(p[1] - a[1] - t * d[1]) <= ON_BOUNDARY
}

fn on_boundary(p: Point, rings: &Outline) -> bool {
    rings.sides_near(Bounds { min: p, max: p }).any(|side| on_segment(p, side))
}

/// Whether some length of the lines `parts` is inside `rings`. A length on
/// the boundary counts only with `boundary_counts`.
///
/// Each segment is cut where it meets the boundary. Between two cuts it is
/// all on one side, so one point answers for that length.
fn runs_inside(lines: &Outline, rings: &Outline, boundary_counts: bool) -> bool {
    if !lines.bounds.meets(&rings.bounds) {
        return false;
    }
    for w in lines.parts.iter().flat_map(|part| part.windows(2)) {
        let (p, q) = (w[0], w[1]);
        let d = [q[0] - p[0], q[1] - p[1]];
        let length = d[0].hypot(d[1]);
        if length == 0.0 {
            continue;
        }
        let segment = Bounds::of([&p, &q]);
        let near: Vec<_> = rings.sides_near(segment).filter(|(a, b)| segment.meets(&Bounds::of([a, b]))).collect();
        let mut cuts = vec![0.0, 1.0];
        for &(a, b) in &near {
            for v in [a, b] {
                if on_segment(v, (p, q)) {
                    cuts.push(((v[0] - p[0]) * d[0] + (v[1] - p[1]) * d[1]) / (length * length));
                }
            }
            let e = [b[0] - a[0], b[1] - a[1]];
            let det = d[0] * e[1] - d[1] * e[0];
            if det != 0.0 {
                let o = [a[0] - p[0], a[1] - p[1]];
                let t = (o[0] * e[1] - o[1] * e[0]) / det;
                let u = (o[0] * d[1] - o[1] * d[0]) / det;
                if (0.0..=1.0).contains(&t) && (0.0..=1.0).contains(&u) {
                    cuts.push(t);
                }
            }
        }
        cuts.sort_by(f64::total_cmp);
        for c in cuts.windows(2) {
            let (from, to) = (c[0].clamp(0.0, 1.0), c[1].clamp(0.0, 1.0));
            if (to - from) * length <= ON_BOUNDARY {
                continue;
            }
            let middle = [0, 1].map(|i| p[i] + d[i] * (from + to) / 2.0);
            let on = near.iter().any(|&side| on_segment(middle, side));
            if if on { boundary_counts } else { inside(middle, rings) } {
                return true;
            }
        }
    }
    false
}

/// A point that stands for the whole object: the middle of the longest line,
/// or a point well inside the area.
pub(crate) fn representative_point(shape: &Shape) -> Option<Point> {
    match shape {
        Shape::Point(p) => Some(*p),
        Shape::Line(parts) => {
            let length = |line: &[Point]| line.windows(2).map(|w| (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1])).sum::<f64>();
            let line = parts.parts.iter().max_by(|a, b| length(a).total_cmp(&length(b)))?;
            let mut left = length(line) / 2.0;
            for w in line.windows(2) {
                let l = (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]);
                if l > 0.0 && l >= left {
                    return Some([0, 1].map(|i| w[0][i] + (w[1][i] - w[0][i]) * left / l));
                }
                left -= l;
            }
            line.last().copied()
        }
        // The middle of the widest stretch of the area, on the level that
        // halves it.
        Shape::Area(rings) => {
            let b = rings.bounds;
            // Off the vertices, where a level would touch and not cross.
            let y = b.min[1] + (b.max[1] - b.min[1]) * 0.500_123;
            let mut x: Vec<f64> = rings
                .sides_where(|b| b.min[1] <= y && y <= b.max[1])
                .filter(|(a, b)| (a[1] > y) != (b[1] > y))
                .map(|(a, b)| a[0] + (y - a[1]) / (b[1] - a[1]) * (b[0] - a[0]))
                .collect();
            x.sort_by(f64::total_cmp);
            x.chunks_exact(2).max_by(|a, b| (a[1] - a[0]).total_cmp(&(b[1] - b[0]))).map(|c| [(c[0] + c[1]) / 2.0, y])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square(x: f64, y: f64, size: f64) -> Vec<Point> {
        vec![[x, y], [x + size, y], [x + size, y + size], [x, y + size], [x, y]]
    }

    /// S-52 PresLib 13.2.19: the area intersects or includes the danger.
    #[test]
    fn an_object_lies_on_the_areas_it_touches() {
        let area = Area::new(vec![square(0.0, 0.0, 100.0), square(40.0, 40.0, 20.0)], Some(5.0), false);
        assert!(area.carries(&Shape::Point([10.0, 10.0])));
        assert!(area.carries(&Shape::Point([100.0, 50.0])), "on the boundary");
        assert!(!area.carries(&Shape::Point([50.0, 50.0])), "in the hole");
        assert!(!area.carries(&Shape::Point([101.0, 50.0])));
        // Through the area with no vertex inside it.
        assert!(area.carries(&Shape::Line(Outline::new(vec![vec![[-50.0, 20.0], [150.0, 20.0]]]))));
        assert!(area.carries(&Shape::Line(Outline::new(vec![vec![[100.0, 0.0], [100.0, 100.0]]]))), "along the boundary");
        assert!(!area.carries(&Shape::Line(Outline::new(vec![vec![[-50.0, -20.0], [150.0, -20.0]]]))));
        // A neighbour shares the boundary alone, and is not on the area.
        assert!(!area.carries(&Shape::Area(Outline::new(vec![square(100.0, 0.0, 100.0)]))));
        assert!(area.carries(&Shape::Area(Outline::new(vec![square(90.0, 0.0, 100.0)]))));
        assert!(area.carries(&Shape::Area(Outline::new(vec![square(-10.0, -10.0, 200.0)]))), "covers it");
        let plain = Area::new(vec![square(0.0, 0.0, 100.0)], None, false);
        assert!(plain.carries(&Shape::Area(Outline::new(vec![square(0.0, 0.0, 100.0)]))), "the same outline");
    }

    /// A coast of many sides is looked up in stretches: none may be missed.
    #[test]
    fn a_round_island_has_no_gaps() {
        for sides in [STRETCH - 1, STRETCH, STRETCH + 1, 200] {
            let at = |i: f64, r: f64| {
                let (sin, cos) = (i / sides as f64 * std::f64::consts::TAU).sin_cos();
                [r * cos, r * sin]
            };
            let island = Outline::new(vec![(0..sides).map(|i| at(i as f64, 1000.0)).collect()]);
            for i in 0..sides {
                let i = i as f64 + 0.3;
                assert!(inside(at(i, 900.0), &island) && !inside(at(i, 1100.0), &island), "{sides} sides, at {i}");
                let across = Outline::new(vec![vec![at(i, 1100.0), at(i, 900.0)]]);
                assert!(runs_inside(&across, &island, false), "{sides} sides, at {i}");
                assert!(on_boundary(at(i.floor(), 1000.0), &island));
            }
        }
    }

    #[test]
    fn a_point_stands_for_a_bent_object() {
        // A U: its centre is outside.
        let u = vec![[0.0, 0.0], [90.0, 0.0], [90.0, 90.0], [60.0, 90.0], [60.0, 30.0], [30.0, 30.0], [30.0, 90.0], [0.0, 90.0]];
        let p = representative_point(&Shape::Area(Outline::new(vec![u.clone()]))).unwrap();
        assert!(inside(p, &Outline::new(vec![u])));
        assert_eq!(representative_point(&Shape::Line(Outline::new(vec![vec![[0.0, 0.0], [10.0, 0.0], [10.0, 30.0]]]))), Some([10.0, 10.0]));
    }
}
