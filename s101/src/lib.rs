//! Draws S-57 chart objects by the S-101 rules of the International
//! Hydrographic Organization (IHO).
//!
//! ```text
//! S-57 objects → adapter → S-101 objects → rules (Lua) → drawing → symbols, lines, fills, texts
//! ```
//!
//! Two IHO files do most of the work. The Feature Catalogue names the S-57
//! class and attribute behind each S-101 one, and the Portrayal Catalogue
//! holds the rules. `tools/fetch_s101.sh` downloads both.

#[path = "../../src/xml.rs"]
mod xml;
mod adapter;
mod catalogue;
mod drawing;
mod geometry;
mod rules;
pub mod symbols;

pub use drawing::{Draw, Item, LineKind, Stroke, Text};
pub use rules::{Drawn, Rules};

/// The settings the rules ask for. Depths and heights in metres.
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub safety_depth: f64,
    pub safety_contour: f64,
    pub shallow_contour: f64,
    pub deep_contour: f64,
    pub safety_height: f64,
    pub four_shades: bool,
    pub plain_boundaries: bool,
    pub simplified_symbols: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Primitive {
    Point,
    Line,
    Area,
}

/// One S-57 object.
#[derive(Debug, Clone)]
pub struct Object {
    /// The S-57 class, `DEPARE`.
    pub class: String,
    pub primitive: Primitive,
    /// S-57 attributes, `DRVAL1` = `5.4`. A list has commas: `1,3`.
    pub attributes: Vec<(String, String)>,
    /// The chart edges a line or an area runs along. Objects that share an
    /// edge name it by the same number.
    pub edges: Vec<u32>,
}

/// The objects of one chart. Positions are in metres on a flat plane.
pub trait Chart {
    fn objects(&self) -> &[Object];
    /// The point, the lines, or the rings of an object.
    fn parts(&self, object: usize) -> Vec<Vec<[f64; 2]>>;
}
