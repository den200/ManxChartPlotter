//! Mercator projection for chart coordinates.
//!
//! Converts WGS84 lat/lon to Mercator meters for rendering.
//! The SENC files already contain pre-projected Mercator coordinates,
//! so this is mainly for computing extents and viewport transforms.

use std::f64::consts::PI;

/// WGS84 semi-major axis in meters
const WGS84_SEMIMAJOR: f64 = 6_378_137.0;

/// Scale factor for SM (Simple Mercator) - same as OpenCPN
/// This matches the constant used in geometry.rs for SM→Global conversion
const MERCATOR_K0: f64 = 0.9996;

/// Earth radius for Mercator calculations
/// Uses K0 factor to match OpenCPN's SM coordinate system
pub const EARTH_RADIUS: f64 = WGS84_SEMIMAJOR * MERCATOR_K0; // ~6378123.44

/// Maximum latitude for Mercator (avoids infinity at poles)
pub const MAX_LAT: f64 = 85.051129;

/// Mercator projection utilities
#[derive(Debug, Clone, Copy)]
pub struct Projection {
    /// Reference latitude for scale calculations
    pub ref_lat: f64,
    /// Reference longitude for centering
    pub ref_lon: f64,
}

impl Default for Projection {
    fn default() -> Self {
        Self {
            ref_lat: 0.0,
            ref_lon: 0.0,
        }
    }
}

impl Projection {
    /// Create projection centered on given coordinates
    pub fn centered_on(lat: f64, lon: f64) -> Self {
        Self {
            ref_lat: lat.clamp(-MAX_LAT, MAX_LAT),
            ref_lon: lon,
        }
    }

    /// Convert latitude to Mercator Y (meters from equator)
    pub fn lat_to_y(lat: f64) -> f64 {
        let lat_rad = lat.clamp(-MAX_LAT, MAX_LAT).to_radians();
        EARTH_RADIUS * (PI / 4.0 + lat_rad / 2.0).tan().ln()
    }

    /// Convert longitude to Mercator X (meters from prime meridian)
    pub fn lon_to_x(lon: f64) -> f64 {
        lon.to_radians() * EARTH_RADIUS
    }

    /// Convert Mercator Y back to latitude
    pub fn y_to_lat(y: f64) -> f64 {
        (2.0 * (y / EARTH_RADIUS).exp().atan() - PI / 2.0).to_degrees()
    }

    /// Convert Mercator X back to longitude
    pub fn x_to_lon(x: f64) -> f64 {
        (x / EARTH_RADIUS).to_degrees()
    }

    /// Convert WGS84 to Mercator coordinates
    pub fn to_mercator(lat: f64, lon: f64) -> (f64, f64) {
        (Self::lon_to_x(lon), Self::lat_to_y(lat))
    }

    /// Convert Mercator to WGS84 coordinates
    pub fn to_wgs84(x: f64, y: f64) -> (f64, f64) {
        let lon = Self::x_to_lon(x);
        // Past the date line the chart goes on; the longitude starts over.
        let lon = if lon.abs() <= 180.0 { lon } else { (lon + 180.0).rem_euclid(360.0) - 180.0 };
        (Self::y_to_lat(y), lon)
    }

    /// `x` the nearest way round the world to `to`: from a chart just west of
    /// the date line, a mark just east of it is beside it, not a world away.
    pub fn nearest_x(x: f64, to: f64) -> f64 {
        let round = Self::lon_to_x(360.0);
        x - ((x - to) / round).round() * round
    }

    /// Calculate scale factor at given latitude
    ///
    /// Mercator distorts distances away from the equator.
    /// This returns how many meters on ground = 1 Mercator meter.
    pub fn scale_at_lat(lat: f64) -> f64 {
        lat.to_radians().cos()
    }

    /// Convert screen pixels to Mercator meters given zoom level
    ///
    /// Zoom level follows OpenStreetMap convention:
    /// - zoom 0: entire world in 256px
    /// - zoom 1: world in 512px
    /// - etc.
    pub fn pixels_to_meters(zoom: f64) -> f64 {
        // At zoom 0, world is 256 pixels = 2π × R meters
        let world_px = 256.0 * 2.0_f64.powf(zoom);
        2.0 * PI * EARTH_RADIUS / world_px
    }

    /// Convert Mercator meters to screen pixels given zoom level
    pub fn meters_to_pixels(zoom: f64) -> f64 {
        1.0 / Self::pixels_to_meters(zoom)
    }
}

/// Axis-aligned bounding box in Mercator coordinates
#[derive(Debug, Clone, Copy)]
pub struct MercatorBounds {
    pub min_x: f64,
    pub max_x: f64,
    pub min_y: f64,
    pub max_y: f64,
}

impl MercatorBounds {
    /// Create from WGS84 extent
    pub fn from_wgs84(min_lat: f64, max_lat: f64, min_lon: f64, max_lon: f64) -> Self {
        let (min_x, min_y) = Projection::to_mercator(min_lat, min_lon);
        let (max_x, max_y) = Projection::to_mercator(max_lat, max_lon);

        Self {
            min_x: min_x.min(max_x),
            max_x: min_x.max(max_x),
            min_y: min_y.min(max_y),
            max_y: min_y.max(max_y),
        }
    }

    /// Center point
    pub fn center(&self) -> (f64, f64) {
        ((self.min_x + self.max_x) / 2.0, (self.min_y + self.max_y) / 2.0)
    }

    /// Width in Mercator meters
    pub fn width(&self) -> f64 {
        self.max_x - self.min_x
    }

    /// Height in Mercator meters
    pub fn height(&self) -> f64 {
        self.max_y - self.min_y
    }

    /// Expand bounds to include a point
    pub fn include_point(&mut self, x: f64, y: f64) {
        self.min_x = self.min_x.min(x);
        self.max_x = self.max_x.max(x);
        self.min_y = self.min_y.min(y);
        self.max_y = self.max_y.max(y);
    }

    /// Expand bounds by a margin (in meters)
    pub fn expand(&self, margin: f64) -> Self {
        Self {
            min_x: self.min_x - margin,
            max_x: self.max_x + margin,
            min_y: self.min_y - margin,
            max_y: self.max_y + margin,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `to_wgs84` returns (lat, lon) — in that order, which is the opposite of
    /// `to_mercator`'s (x, y). Tapping a vessel converts the tap back to
    /// lat/lon to measure a geodesic range against it, and getting the pair
    /// the wrong way round there would put every ship in the Indian Ocean
    /// without failing anything else.
    #[test]
    fn to_wgs84_returns_lat_then_lon() {
        let (lat, lon) = (56.55, 11.60);
        let (x, y) = Projection::to_mercator(lat, lon);
        // Mercator x follows longitude and y follows latitude, so at these
        // values y must be much the larger — a swapped return is obvious.
        assert!(y > x, "y {y} should exceed x {x} at 56 N, 11 E");

        let (back_lat, back_lon) = Projection::to_wgs84(x, y);
        assert!((back_lat - lat).abs() < 1e-9, "lat {back_lat}");
        assert!((back_lon - lon).abs() < 1e-9, "lon {back_lon}");
    }

    /// Half a degree past the date line, either way. A mark saved at 180.5 E
    /// is not a position to GPX, nor to the next start.
    #[test]
    fn past_the_date_line_is_the_other_hemisphere() {
        for (lon, is) in [(180.5, -179.5), (-180.5, 179.5), (180.0, 180.0), (-41.0, -41.0)] {
            let (_, back) = Projection::to_wgs84(Projection::lon_to_x(lon), 0.0);
            assert!((back - is).abs() < 1e-9, "{lon}: {back}");
        }
    }

    /// The same Simple Mercator lives in `tiles` (which places chart
    /// geometry) and here (which the camera and the UI use). They must agree
    /// to the millimetre everywhere, or a tap lands beside what it touched;
    /// and both must be the true Mercator northing, R·atanh(sin φ), on the
    /// R = 0.9996·a sphere OpenCPN's SENC coordinates are built on.
    #[test]
    fn this_projection_is_the_one_the_tiles_use() {
        assert_eq!(EARTH_RADIUS, 6_378_137.0 * 0.9996);
        for (lat, lon) in [(55.67, 12.57), (-33.9, 151.2), (40.6, -73.8), (78.2, -15.6), (0.0, 0.0)] {
            let (x, y) = Projection::to_mercator(lat, lon);
            let (tx, ty) = crate::tiles::latlon_to_mercator(lat, lon);
            assert!((x - tx).abs() < 1e-3 && (y - ty).abs() < 1e-3, "{lat},{lon}");
            let y_ref = EARTH_RADIUS * (lat as f64).to_radians().sin().atanh();
            assert!((y - y_ref).abs() < 1e-6, "{lat}: {y} vs {y_ref}");
            let (lat2, lon2) = Projection::to_wgs84(x, y);
            assert!((lat - lat2).abs() < 1e-9 && (lon - lon2).abs() < 1e-9);
        }
        // The latitude limit is where the world becomes square.
        let top = Projection::lat_to_y(90.0);
        assert!((top - std::f64::consts::PI * EARTH_RADIUS).abs() < 1.0, "{top}");
    }

    #[test]
    fn scale_falls_with_the_cosine_of_latitude() {
        assert!((Projection::scale_at_lat(0.0) - 1.0).abs() < 1e-12);
        assert!((Projection::scale_at_lat(60.0) - 0.5).abs() < 1e-12);
        assert!((Projection::scale_at_lat(-60.0) - 0.5).abs() < 1e-12);
    }
}
