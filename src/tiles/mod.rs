//! WebMercator tile system for multi-chart rendering.
//!
//! Implements z/x/y slippy-map tiles (256px) with proper y-inversion
//! and x-wrap handling for dateline crossing.

pub mod clip;
mod cover;
pub mod builder;
pub mod scene;
pub mod cache;
pub mod worker;

use crate::s52::LineStyleKey;

/// Line style identifiers for multi-class rendering (DEPRECATED - use LineBatchKey).
/// Each ID maps to a specific S-52 LineStyle in s52_styles.rs.
#[derive(Debug, Clone, Copy, Hash, Eq, PartialEq)]
pub enum LineStyleId {
    /// Coastline (COALNE) - dashed, gray
    Coastline,
    /// Shoreline construction default (SLCONS) - solid, width 2
    ShorelineConstruction,
    /// Shoreline construction wharf/pier (SLCONS_WHARF) - solid, width 4
    ShorelineConstructionWharf,
    /// Depth contour (DEPCNT) - solid, gray-blue
    DepthContour,
    /// Depth contour safety (DEPCNT_SAFETY) - solid, thicker
    DepthContourSafety,
    /// Cable overhead (CBLOHD) - dashed, gray
    CableOverhead,
    /// Cable submarine (CBLSUB) - dashed, magenta
    CableSubmarine,
    /// Traffic separation line (TSELNE) - solid, magenta
    TrafficSeparationLine,
    /// Road (ROADWY) - solid, brown
    Road,
    /// River bank (RIVBNK) - dotted
    RiverBank,
    /// Pipeline (PIPSOL) - solid, gray
    Pipeline,
}

/// Batch key for line grouping - combines render pass with S-52 style and priority.
///
/// The `pass` field supports multi-LS instructions for casings:
/// - `LS(SOLD,4,CHBLK);LS(SOLD,2,CHGRD)` → pass 0 = outline, pass 1 = fill
/// - Lower pass numbers draw first (underneath)
///
/// Batches are sorted by (disp_prio, pass, style, lookup_id) for correct draw order.
#[derive(Debug, Clone, Hash, Eq, PartialEq)]
pub struct LineBatchKey {
    /// S-52 display priority (controls draw order across feature classes)
    pub disp_prio: u8,
    /// Render pass order (0 = first LS in instruction, 1 = second, etc.)
    pub pass: u8,
    /// S-52 line style (pattern, width, color token)
    pub style: LineStyleKey,
    /// Lookup ID for debugging (0 if unknown)
    pub lookup_id: u32,
    /// Whether this batch comes from a background chart (covered by a more-detailed chart).
    /// Background batches are drawn with stencil test (pass when stencil==0).
    pub is_background: bool,
}

impl LineBatchKey {
    /// Create a new batch key with full metadata
    pub fn new_with_priority(disp_prio: u8, pass: u8, style: LineStyleKey, lookup_id: u32, is_background: bool) -> Self {
        Self { disp_prio, pass, style, lookup_id, is_background }
    }

    /// Create a new batch key with default priority (for backward compatibility)
    pub fn new(pass: u8, style: LineStyleKey) -> Self {
        Self {
            disp_prio: 4, // Default: Line priority
            pass,
            style,
            lookup_id: 0,
            is_background: false,
        }
    }

    /// Create a sortable key tuple for ordering batches.
    /// Returns (disp_prio, pass, style, lookup_id) for consistent ordering.
    pub fn sort_key(&self) -> (u8, u8, &LineStyleKey, u32) {
        (self.disp_prio, self.pass, &self.style, self.lookup_id)
    }
}

impl Ord for LineBatchKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.disp_prio
            .cmp(&other.disp_prio)
            // Background before foreground at same priority (bg drawn first, then fg on top)
            .then(self.is_background.cmp(&other.is_background).reverse())
            .then(self.pass.cmp(&other.pass))
            .then(self.style.cmp(&other.style))
            .then(self.lookup_id.cmp(&other.lookup_id))
    }
}

impl PartialOrd for LineBatchKey {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// Earth radius (scaled, matches src/senc/symbol_lookup.rs)
const R: f64 = 6378137.0 * 0.9996;

/// WebMercator uses a SQUARE world: x ∈ [-πR, +πR], y ∈ [-πR, +πR]
/// (y is bounded by the ±85.0511° latitude clamp, not by geometry)
const ORIGIN_SHIFT: f64 = std::f64::consts::PI * R;  // πR ≈ 20M meters (half-width)
const WORLD_WIDTH: f64 = 2.0 * ORIGIN_SHIFT;         // 2πR ≈ 40M meters (full span)
const MAX_Y: f64 = ORIGIN_SHIFT;                     // Same as ORIGIN_SHIFT for square tiles

/// Web Mercator latitude bounds (avoid infinity at poles)
const MAX_LAT: f64 = 85.0511;

/// WebMercator tile identifier (slippy-map convention)
#[derive(Debug, Clone, Copy, Hash, Eq, PartialEq)]
pub struct TileId {
    /// Zoom level 0-18
    pub z: u8,
    /// Tile column (0 = west, wraps at dateline)
    pub x: u32,
    /// Tile row (0 = north in slippy-map convention)
    pub y: u32,
}

impl TileId {
    /// Create a new tile ID
    pub fn new(z: u8, x: u32, y: u32) -> Self {
        Self { z, x, y }
    }

    /// Convert tile ID to Mercator bounds
    ///
    /// KEY: Slippy-map y=0 is NORTH, but Mercator y increases NORTH
    /// So we invert: tile_y=0 → max Mercator y (ORIGIN_SHIFT)
    pub fn bounds(&self) -> TileBounds {
        let n = (1u64 << self.z) as f64;
        let tile_size = WORLD_WIDTH / n;

        // X: tile 0 starts at -ORIGIN_SHIFT (= -πR)
        let min_x = -ORIGIN_SHIFT + self.x as f64 * tile_size;
        let max_x = min_x + tile_size;

        // Y is INVERTED: tile y=0 is top (north = +MAX_Y), y=n-1 is bottom (south = -MAX_Y)
        let max_y = MAX_Y - self.y as f64 * tile_size;
        let min_y = max_y - tile_size;

        TileBounds { min_x, max_x, min_y, max_y }
    }

    /// The point this tile's geometry is measured from: its centre, in
    /// global Mercator metres. Every position in the tile's packet is
    /// relative to it (see `builder::tile_relative`), and the renderer draws
    /// the tile with the camera re-based on it.
    pub fn origin(&self) -> glam::DVec2 {
        let (x, y) = self.bounds().center();
        glam::DVec2::new(x, y)
    }

    /// [`bounds`](Self::bounds), the way round the world that is nearest `x`.
    /// Tiles are numbered from the date line, so with the camera beside it
    /// half of those on the screen have bounds a whole world away.
    pub fn bounds_near(&self, x: f64) -> TileBounds {
        let b = self.bounds();
        let shift = crate::render::projection::Projection::nearest_x(b.center().0, x) - b.center().0;
        TileBounds::new(b.min_x + shift, b.max_x + shift, b.min_y, b.max_y)
    }

    /// Get tile containing a Mercator point
    pub fn from_mercator(mx: f64, my: f64, z: u8) -> Self {
        let n_i = 1i64 << z;
        let n = n_i as f64;
        let tile_size = WORLD_WIDTH / n;

        // X with wrapping for ±180° crossing (dateline)
        let x_raw = ((mx + ORIGIN_SHIFT) / tile_size).floor() as i64;
        let x = x_raw.rem_euclid(n_i) as u32;  // Wrap mod 2^z

        // Y inverted, clamped with explicit integer bounds
        let y_raw = ((MAX_Y - my) / tile_size).floor() as i64;
        let y = y_raw.clamp(0, n_i - 1) as u32;

        Self { z, x, y }
    }
}

/// Tile bounds in global Mercator meters
#[derive(Debug, Clone, Copy, Default)]
pub struct TileBounds {
    pub min_x: f64,
    pub max_x: f64,
    pub min_y: f64,
    pub max_y: f64,
}

impl TileBounds {
    /// Whether a point lies inside, or within `margin` metres outside.
    pub fn reaches(&self, x: f64, y: f64, margin: f64) -> bool {
        x >= self.min_x - margin
            && x <= self.max_x + margin
            && y >= self.min_y - margin
            && y <= self.max_y + margin
    }

    /// Create bounds from min/max values
    pub fn new(min_x: f64, max_x: f64, min_y: f64, max_y: f64) -> Self {
        Self { min_x, max_x, min_y, max_y }
    }

    /// Expand bounds by a factor (e.g., 1.2 = 20% larger)
    pub fn expand(&self, factor: f32) -> Self {
        let factor = factor as f64;
        let half_w = (self.max_x - self.min_x) / 2.0;
        let half_h = (self.max_y - self.min_y) / 2.0;
        let cx = (self.min_x + self.max_x) / 2.0;
        let cy = (self.min_y + self.max_y) / 2.0;

        Self {
            min_x: cx - half_w * factor,
            max_x: cx + half_w * factor,
            min_y: cy - half_h * factor,
            max_y: cy + half_h * factor,
        }
    }

    /// Check if this bounds intersects another
    pub fn intersects(&self, other: &TileBounds) -> bool {
        !(self.max_x < other.min_x || self.min_x > other.max_x ||
          self.max_y < other.min_y || self.min_y > other.max_y)
    }

    /// Union of two bounds
    pub fn union(&self, other: &TileBounds) -> Self {
        Self {
            min_x: self.min_x.min(other.min_x),
            max_x: self.max_x.max(other.max_x),
            min_y: self.min_y.min(other.min_y),
            max_y: self.max_y.max(other.max_y),
        }
    }

    /// Width in meters
    pub fn width(&self) -> f64 {
        self.max_x - self.min_x
    }

    /// Height in meters
    pub fn height(&self) -> f64 {
        self.max_y - self.min_y
    }

    /// Center point
    pub fn center(&self) -> (f64, f64) {
        ((self.min_x + self.max_x) / 2.0, (self.min_y + self.max_y) / 2.0)
    }
}

/// WGS84 to Mercator meters (with latitude + output clamp for safety)
pub fn latlon_to_mercator(lat: f64, lon: f64) -> (f64, f64) {
    let lat_clamped = lat.clamp(-MAX_LAT, MAX_LAT);  // ±85.0511° safe range
    let x = lon.to_radians() * R;
    let y = ((lat_clamped.to_radians() / 2.0 + std::f64::consts::FRAC_PI_4).tan()).ln() * R;
    // Also clamp output y to guarantee tile math never sees out-of-range values
    (x, y.clamp(-MAX_Y, MAX_Y))
}

/// Mercator meters to WGS84 (lat, lon) with latitude clamp.
pub fn mercator_to_latlon(x: f64, y: f64) -> (f64, f64) {
    let lon = (x / R).to_degrees();
    let lat = (2.0 * (y / R).exp().atan() - std::f64::consts::FRAC_PI_2).to_degrees();
    (lat.clamp(-MAX_LAT, MAX_LAT), lon)
}

/// Convert local SM coordinates to global Mercator
///
/// SM coords are relative to (ref_lat, ref_lon) - just add offset
pub fn sm_to_global(sm_x: f32, sm_y: f32, ref_lat: f64, ref_lon: f64) -> (f64, f64) {
    let (ref_mx, ref_my) = latlon_to_mercator(ref_lat, ref_lon);
    (ref_mx + sm_x as f64, ref_my + sm_y as f64)
}

/// The coarsest tile level drawn.
///
/// This was 6: a coarser tile gathered every chart underneath it, and one
/// world tile of detailed cells ran to hundreds of megabytes. Charts far too
/// detailed for a tile are now left out of it (`charts_for_tile_scaled`), and
/// the world basemap is always there to be the chart that remains, so a
/// zoomed-out tile holds little more than the world's coastlines. Level 2 is
/// the whole world in a 1200-pixel window.
pub const MIN_TILE_Z: u8 = 2;

/// Compute tile zoom level from camera's meters-per-pixel
pub fn zoom_from_camera(meters_per_pixel: f32) -> u8 {
    let z = (WORLD_WIDTH / (256.0 * meters_per_pixel as f64)).log2();
    z.round().clamp(MIN_TILE_Z as f64, 18.0) as u8
}

/// Raw (fractional) zoom level from camera's meters-per-pixel.
/// Used for hysteresis logic — callers compare against current_z.
pub fn zoom_from_camera_raw(meters_per_pixel: f32) -> f64 {
    let z = (WORLD_WIDTH / (256.0 * meters_per_pixel as f64)).log2();
    z.clamp(MIN_TILE_Z as f64, 18.0)
}

/// The tile level for a zoom, from the level now shown: it changes only once
/// the zoom is well past the middle between two, and then at once, however
/// far the zoom has jumped. `current` 0 is none yet.
pub fn level_for(current: u8, raw: f64) -> u8 {
    if current != 0 && (raw - current as f64).abs() <= 0.6 {
        return current;
    }
    raw.round().clamp(MIN_TILE_Z as f64, 18.0) as u8
}

/// Meters per pixel at a given zoom level
pub fn meters_per_pixel(z: u8) -> f64 {
    WORLD_WIDTH / (256.0 * (1u64 << z) as f64)
}

/// A tile's display scale, the N in 1:N, for `ppmm` pixels per millimetre.
///
/// A ground scale, measured at the tile's own latitude. [`meters_per_pixel`]
/// is Mercator metres, stretched by 1/cos(latitude) — 1.77 at Danish
/// latitudes — and choosing charts on that made every tile think it was
/// 1.8x further out than it is: at a real 1:690 000 the 1:180 000 cells were
/// dropped for the 1:1 500 000 overview, and the chart turned coarse a whole
/// zoom step before it needed to. SCAMIN already works on ground scale; the
/// quilt has to agree with it.
pub fn tile_scale_denominator(tile: TileId, ppmm: f64) -> f64 {
    let b = tile.bounds();
    let (lat, _) = mercator_to_latlon((b.min_x + b.max_x) * 0.5, (b.min_y + b.max_y) * 0.5);
    meters_per_pixel(tile.z) * lat.to_radians().cos().max(0.01) * ppmm * 1000.0
}

/// Get all tiles visible in viewport (with margin for hysteresis)
///
/// Handles x-wrap when bounds cross ±ORIGIN_SHIFT (dateline)
pub fn visible_tiles(bounds: &TileBounds, z: u8, margin_factor: f32) -> Vec<TileId> {
    let n_i = 1i64 << z;
    let tile_size = WORLD_WIDTH / n_i as f64;

    // Expand bounds by margin factor
    let expanded = bounds.expand(margin_factor);

    // Tiles are half-open, [start, end): bounds that end exactly on a tile
    // edge do not reach into the next tile. "Exactly" is judged in tile
    // units — a millionth of a tile — because Mercator metres run to 2e7,
    // where an epsilon in metres is smaller than one step of an f64 and
    // does nothing at all.
    const EDGE: f64 = 1e-6;
    let first = |u: f64| (u + EDGE).floor() as i64;
    let last = |u: f64, first: i64| ((u - EDGE).ceil() as i64 - 1).max(first);

    // X tile range (may wrap around dateline)
    let x_min_raw = first((expanded.min_x + ORIGIN_SHIFT) / tile_size);
    let x_max_raw = last((expanded.max_x + ORIGIN_SHIFT) / tile_size, x_min_raw);

    // GUARD: If bounds span full world width, just iterate all x tiles
    let x_span = x_max_raw - x_min_raw + 1;
    let (x_start, x_count) = if x_span >= n_i {
        (0i64, n_i)  // All tiles in row
    } else {
        (x_min_raw, x_span)
    };

    // Y tile range (clamped, no wrap). Rows count down from the top.
    let y_min = first((MAX_Y - expanded.max_y) / tile_size);
    let y_max = last((MAX_Y - expanded.min_y) / tile_size, y_min);
    let y_min = y_min.clamp(0, n_i - 1);
    let y_max = y_max.clamp(0, n_i - 1);

    let mut tiles = Vec::new();
    for y in y_min..=y_max {
        // Handle x wrap: iterate from x_start for x_count tiles
        for i in 0..x_count {
            let x = (x_start + i).rem_euclid(n_i) as u32;
            tiles.push(TileId { z, x, y: y as u32 });
        }
    }
    tiles
}

/// Visible tiles for a tilted view, refined by distance.
///
/// A plan view wants one zoom level: every pixel is the same number of metres,
/// so every tile should be built at the same chart scale. Tilted, that stops
/// being true — the top of the screen can be three or four screen-heights away,
/// where a tile covers a fraction of the pixels it covers in the foreground.
/// Building those at the foreground's scale is what would make the tilted view
/// cost several times the plan view for detail no one can see.
///
/// So instead of one level this walks the quadtree from `z_min` and stops
/// subdividing a tile once its own zoom matches the zoom the perspective wants
/// where it sits — `mpp_at` gives the metres per pixel on the ground at a
/// point, and `zoom_from_camera` turns that back into a level.
///
/// `contains` decides whether a tile is in view at all; it is given the tile's
/// bounds and must account for the trapezium (and for anything behind the eye,
/// which projects back onto the screen mirrored if it is not excluded here).
pub fn visible_tiles_lod(
    bounds: &TileBounds,
    z_min: u8,
    z_max: u8,
    mpp_at: &dyn Fn(f64, f64) -> f32,
    contains: &dyn Fn(&TileBounds) -> bool,
) -> Vec<TileId> {
    let mut out = Vec::new();
    let mut stack: Vec<TileId> = visible_tiles(bounds, z_min, 1.0);
    let middle = bounds.center().0;
    // A runaway refinement would be a hang, not a glitch: 4^(z_max - z_min)
    // tiles is millions if the stop rule is ever wrong about a tile.
    const MAX_TILES: usize = 4096;
    while let Some(t) = stack.pop() {
        if out.len() + stack.len() >= MAX_TILES {
            out.push(t);
            continue;
        }
        let b = t.bounds_near(middle);
        if !contains(&b) {
            continue;
        }
        if t.z >= z_max {
            out.push(t);
            continue;
        }
        // The near corner decides: a tile is too coarse as soon as any part of
        // it is close enough to deserve more detail.
        let want = [
            (b.min_x, b.min_y),
            (b.max_x, b.min_y),
            (b.min_x, b.max_y),
            (b.max_x, b.max_y),
            ((b.min_x + b.max_x) * 0.5, (b.min_y + b.max_y) * 0.5),
        ]
        .iter()
        .map(|&(x, y)| zoom_from_camera(mpp_at(x, y)))
        .max()
        .unwrap_or(t.z);
        if want <= t.z {
            out.push(t);
            continue;
        }
        for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
            stack.push(TileId {
                z: t.z + 1,
                x: t.x * 2 + dx,
                y: t.y * 2 + dy,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A jump from the harbour to the whole sea is one step, not one a
    /// frame: nobody asks for the frames between.
    #[test]
    fn the_tile_level_follows_the_zoom_at_once_and_does_not_flutter() {
        assert_eq!(level_for(0, 12.4), 12);
        assert_eq!(level_for(12, 12.59), 12);
        assert_eq!(level_for(12, 12.61), 13);
        assert_eq!(level_for(13, 12.41), 13);
        assert_eq!(level_for(16, 7.2), 7);
        assert_eq!(level_for(5, 18.0), 18);
        assert_eq!(level_for(5, 0.0), MIN_TILE_Z);
    }

    #[test]
    fn tile_bounds_roundtrip() {
        // Test that from_mercator and bounds are consistent
        let z = 10u8;
        let tile = TileId::new(z, 512, 512);
        let bounds = tile.bounds();
        let center = bounds.center();
        let recovered = TileId::from_mercator(center.0, center.1, z);
        assert_eq!(tile, recovered);
    }

    #[test]
    fn tile_bounds_at_origin() {
        // Tile at zoom 0 should cover entire world
        let tile = TileId::new(0, 0, 0);
        let bounds = tile.bounds();
        assert!((bounds.min_x + ORIGIN_SHIFT).abs() < 1.0);
        assert!((bounds.max_x - ORIGIN_SHIFT).abs() < 1.0);
        assert!((bounds.min_y + MAX_Y).abs() < 1.0);
        assert!((bounds.max_y - MAX_Y).abs() < 1.0);
    }

    #[test]
    fn latlon_to_mercator_equator() {
        let (x, y) = latlon_to_mercator(0.0, 0.0);
        assert!(x.abs() < 1.0);
        assert!(y.abs() < 1.0);
    }

    /// Checked against the other closed form of the Mercator northing,
    /// R·atanh(sin φ), rather than the ln tan one the code uses, and against
    /// the world's half-width at the antimeridian. Both directions, both
    /// hemispheres — a lost sign or a swapped pair shows here, where a round
    /// trip alone would happily invert its own mistake.
    #[test]
    fn mercator_matches_the_closed_form_and_inverts() {
        for (lat, lon) in [(55.7, 12.6), (-33.9, 151.2), (40.6, -73.8), (78.2, 15.6), (0.0, 180.0)] {
            let (x, y) = latlon_to_mercator(lat, lon);
            let y_ref = R * (lat as f64).to_radians().sin().atanh();
            assert!((y - y_ref).abs() < 1e-6, "{lat}: {y} vs {y_ref}");
            assert!((x - R * (lon as f64).to_radians()).abs() < 1e-6, "{lon}: {x}");
            let (lat2, lon2) = mercator_to_latlon(x, y);
            assert!((lat2 - lat).abs() < 1e-9 && (lon2 - lon).abs() < 1e-9, "{lat2},{lon2}");
        }
        // The antimeridian is the edge of the square world.
        assert!((latlon_to_mercator(0.0, 180.0).0 - ORIGIN_SHIFT).abs() < 1e-6);
    }

    #[test]
    fn latlon_to_mercator_poles_clamped() {
        // The poles are at infinity in Mercator; they clamp to the 85.0511°
        // limit, which is (to within a few tens of metres) the top of the
        // square world — finite, and symmetric about the equator.
        let (_, y_north) = latlon_to_mercator(90.0, 0.0);
        let (_, y_south) = latlon_to_mercator(-90.0, 0.0);
        assert!(y_north.is_finite() && y_north <= MAX_Y && MAX_Y - y_north < 50.0, "{y_north}");
        assert!((y_south + y_north).abs() < 1e-6, "{y_south} vs {y_north}");
        assert_eq!(latlon_to_mercator(90.0, 0.0), latlon_to_mercator(MAX_LAT, 0.0));
    }

    /// Slippy-map rows count down from the north: the Kattegat is in the
    /// top half of the world, Sydney in the bottom, and Greenwich splits the
    /// columns in two.
    #[test]
    fn tile_rows_run_north_to_south() {
        let z = 4u8;
        let n = 1u32 << z;
        let (x, y) = latlon_to_mercator(56.5, 11.5);
        let t = TileId::from_mercator(x, y, z);
        assert!(t.y < n / 2 && t.x >= n / 2, "{t:?}");
        let (x, y) = latlon_to_mercator(-33.9, 151.2);
        let t = TileId::from_mercator(x, y, z);
        assert!(t.y >= n / 2 && t.x >= n / 2, "{t:?}");
        let (x, y) = latlon_to_mercator(40.6, -73.8);
        let t = TileId::from_mercator(x, y, z);
        assert!(t.y < n / 2 && t.x < n / 2, "{t:?}");
        // The tile's own bounds contain the point it was found from.
        let b = t.bounds();
        assert!(b.min_x <= x && x < b.max_x && b.min_y < y && y <= b.max_y, "{b:?}");
    }

    /// A point exactly on the antimeridian, or past it, wraps to the first
    /// column rather than indexing a column that does not exist.
    #[test]
    fn tiles_wrap_at_the_antimeridian() {
        let z = 3u8;
        assert_eq!(TileId::from_mercator(ORIGIN_SHIFT, 0.0, z).x, 0);
        assert_eq!(TileId::from_mercator(-ORIGIN_SHIFT, 0.0, z).x, 0);
        assert_eq!(TileId::from_mercator(ORIGIN_SHIFT + 1.0, 0.0, z).x, 0);
        assert_eq!(TileId::from_mercator(-ORIGIN_SHIFT - 1.0, 0.0, z).x, 7);
        // Rows clamp instead of wrapping.
        assert_eq!(TileId::from_mercator(0.0, MAX_Y * 2.0, z).y, 0);
        assert_eq!(TileId::from_mercator(0.0, -MAX_Y * 2.0, z).y, 7);
    }

    #[test]
    fn zoom_from_camera_at_world() {
        // At zoom 0, meters_per_pixel is WORLD_WIDTH / 256
        // But we clamp to the coarsest level drawn
        let mpp = WORLD_WIDTH as f32 / 256.0;
        let z = zoom_from_camera(mpp);
        assert_eq!(z, MIN_TILE_Z);
    }

    #[test]
    fn visible_tiles_at_zoom_0() {
        // Bounds slightly inside world edges to avoid exact boundary issues
        let bounds = TileBounds::new(-ORIGIN_SHIFT + 1.0, ORIGIN_SHIFT - 1.0, -MAX_Y + 1.0, MAX_Y - 1.0);
        let tiles = visible_tiles(&bounds, 0, 1.0);
        assert_eq!(tiles.len(), 1);
        assert_eq!(tiles[0], TileId::new(0, 0, 0));
    }

    #[test]
    fn visible_tiles_at_zoom_1() {
        // At zoom 1, 4 tiles cover the world
        // Test a bounds that should intersect 2 tiles
        let bounds = TileBounds::new(-1000.0, 1000.0, -1000.0, 1000.0);  // Small area at origin
        let tiles = visible_tiles(&bounds, 1, 1.0);
        // Should get 4 tiles (2x2 grid around origin), each once.
        let mut got: Vec<(u32, u32)> = tiles.iter().map(|t| (t.x, t.y)).collect();
        got.sort();
        assert_eq!(got, vec![(0, 0), (0, 1), (1, 0), (1, 1)]);
    }

    /// A view straddling the antimeridian takes the last column and the
    /// first, not every column between them.
    #[test]
    fn visible_tiles_wrap_across_the_antimeridian() {
        let z = 3u8;
        let w = WORLD_WIDTH / 8.0;
        let bounds = TileBounds::new(ORIGIN_SHIFT - 0.5 * w, ORIGIN_SHIFT + 0.5 * w, 10.0, 20.0);
        let mut xs: Vec<u32> = visible_tiles(&bounds, z, 1.0).iter().map(|t| t.x).collect();
        xs.sort();
        assert_eq!(xs, vec![0, 7]);
    }

    /// The first column seen from just west of the date line lies straight
    /// on past it, and so do the tiles of a tilted view.
    #[test]
    fn tiles_past_the_antimeridian_lie_beside_the_camera() {
        let first = TileId { z: 8, x: 0, y: 128 };
        let w = WORLD_WIDTH / 256.0;
        let b = first.bounds_near(ORIGIN_SHIFT - 1000.0);
        assert!((b.min_x - ORIGIN_SHIFT).abs() < 1e-6 && (b.max_x - ORIGIN_SHIFT - w).abs() < 1e-6, "{b:?}");
        let last = TileId { z: 8, x: 255, y: 128 };
        let b = last.bounds_near(1000.0 - ORIGIN_SHIFT);
        assert!((b.max_x + ORIGIN_SHIFT).abs() < 1e-6, "{b:?}");
        assert_eq!(first.bounds_near(1000.0 - ORIGIN_SHIFT).min_x, first.bounds().min_x, "at home");

        let view = TileBounds::new(ORIGIN_SHIFT - 0.4 * w, ORIGIN_SHIFT + 0.4 * w, 10.0, 20.0);
        let mpp = (w / 256.0) as f32;
        let mut xs: Vec<u32> =
            visible_tiles_lod(&view, 4, 8, &|_, _| mpp, &|b| b.intersects(&view)).iter().map(|t| t.x).collect();
        xs.sort();
        assert_eq!(xs, vec![0, 255]);
    }

    /// A view whose edge lies exactly on a tile boundary should not pull in
    /// the tile beyond it — `visible_tiles` says it subtracts an epsilon for
    /// exactly this. It does not work: 1e-9 is below an f64 step at 2e7 m,
    /// and in y the epsilon is on the top bound while the bottom one has none,
    /// so a tile's own bounds come back as that tile and three neighbours.
    #[test]
    fn visible_tiles_at_an_exact_tile_edge() {
        let t = TileId::new(5, 17, 9).bounds();
        assert_eq!(visible_tiles(&t, 5, 1.0), vec![TileId::new(5, 17, 9)]);
        // The tolerance must not swallow a real overlap: a view reaching a
        // thousandth of a tile past the east and south edges needs the
        // neighbours.
        let reach = (t.max_x - t.min_x) * 1e-3;
        let over = TileBounds::new(t.min_x, t.max_x + reach, t.min_y - reach, t.max_y);
        let mut got = visible_tiles(&over, 5, 1.0);
        got.sort_by_key(|t| (t.x, t.y));
        assert_eq!(
            got,
            vec![
                TileId::new(5, 17, 9),
                TileId::new(5, 17, 10),
                TileId::new(5, 18, 9),
                TileId::new(5, 18, 10),
            ]
        );
        // And at a fine zoom, where a tile is a few hundred metres.
        let t = TileId::new(16, 35_000, 20_000).bounds();
        assert_eq!(visible_tiles(&t, 16, 1.0), vec![TileId::new(16, 35_000, 20_000)]);
    }

    /// Untilted, the ground scale is the same everywhere, so the walk stops
    /// at the one level the camera asks for and covers the view exactly as
    /// the flat tile list does.
    #[test]
    fn lod_walk_untilted_is_the_plain_tile_list() {
        let z = 9u8;
        let mpp = meters_per_pixel(z) as f32;
        let (cx, cy) = latlon_to_mercator(55.7, 12.6);
        let half = meters_per_pixel(z) * 600.0;
        let view = TileBounds::new(cx - half, cx + half, cy - half, cy + half);
        let mut lod = visible_tiles_lod(&view, MIN_TILE_Z, 18, &|_, _| mpp, &|b| b.intersects(&view));
        let mut flat = visible_tiles(&view, z, 1.0);
        let key = |t: &TileId| (t.z, t.x, t.y);
        lod.sort_by_key(key);
        flat.sort_by_key(key);
        assert_eq!(lod, flat);
        // A tile out of view is never returned, however fine it would be.
        assert!(visible_tiles_lod(&view, MIN_TILE_Z, 18, &|_, _| mpp, &|_| false).is_empty());
    }

    /// The ground scale of a tile is its Mercator scale shrunk by cos φ:
    /// half at 60°, and unchanged at the equator.
    #[test]
    fn tile_scale_is_a_ground_scale() {
        let z = 12u8;
        let at = |lat: f64| {
            let (x, y) = latlon_to_mercator(lat, 0.3);
            let t = TileId::from_mercator(x, y, z);
            (tile_scale_denominator(t, 4.0), mercator_to_latlon(x, y).0)
        };
        let mercator = meters_per_pixel(z) * 4.0 * 1000.0;
        let (eq, _) = at(0.01);
        assert!((eq / mercator - 1.0).abs() < 1e-4, "{eq} vs {mercator}");
        let (sixty, _) = at(60.0);
        // Within a tile's height of 60°, where cos is within 0.1 % of a half.
        assert!((sixty / mercator - 0.5).abs() < 2e-3, "{}", sixty / mercator);
    }

    #[test]
    fn sm_to_global_identity_at_origin() {
        // At equator/prime meridian, SM coords should equal global coords
        let (gx, gy) = sm_to_global(0.0, 0.0, 0.0, 0.0);
        assert!(gx.abs() < 1.0);
        assert!(gy.abs() < 1.0);
    }
}

#[cfg(test)]
mod reach_tests {
    use super::TileBounds;

    /// A box from 0 to 100 m each way reaches a point 30 m beyond any edge
    /// with a 40 m margin and not with a 20 m one; with no margin it is the
    /// box itself, edges included.
    #[test]
    fn bounds_reach_a_point_within_the_margin_outside_them() {
        let b = TileBounds { min_x: 0.0, max_x: 100.0, min_y: 0.0, max_y: 100.0 };
        for (x, y) in [(130.0, 50.0), (-30.0, 50.0), (50.0, 130.0), (50.0, -30.0)] {
            assert!(b.reaches(x, y, 40.0), "{x},{y}");
            assert!(!b.reaches(x, y, 20.0), "{x},{y}");
            assert!(!b.reaches(x, y, 0.0), "{x},{y}");
        }
        assert!(b.reaches(100.0, 0.0, 0.0));
        assert!(b.reaches(50.0, 50.0, 0.0));
    }
}
