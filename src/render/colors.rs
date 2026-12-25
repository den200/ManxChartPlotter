//! The colour type, and the colour the screen is cleared to.

/// RGBA, each 0..1.
pub type Color = [f32; 4];

/// Ocean background - S-52 DEPDW RGB(212, 234, 238) - deep water
pub const OCEAN_BACKGROUND: Color = [0.831, 0.918, 0.933, 1.0];
