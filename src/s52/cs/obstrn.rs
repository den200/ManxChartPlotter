//! OBSTRN04 - Obstruction Conditional Symbology Procedure
//!
//! Handles OBSTRN (obstruction) and UWTROC (underwater rock) features.
//! Selects appropriate danger symbols based on depth (VALSOU), water level (WATLEV),
//! and safety contour settings.
//!
//! OpenCPN reference: s52cnsy.cpp:1655-1970

use crate::s52::instruction::{LinePattern, RenderInstruction};
use crate::s52::cs::{quapos::quapnt01, CsContext};
use crate::s52::MarinerSettings;
use crate::senc::{Feature, FeatureType, ObjectClass};

/// Symbol result from OBSTRN04 procedure
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ObstrnSymbol {
    /// Standard obstruction symbol
    Obstrn01,
    /// Above water obstruction
    Obstrn03,
    /// Alternative obstruction (above water)
    Obstrn11,
    /// Rock awash or submerged
    Uwtroc03,
    /// Underwater rock, default
    Uwtroc04,
    /// Danger symbol (depth value shown, covers/uncovers)
    Danger51,
    /// Danger symbol (depth value shown, always submerged)
    Danger52,
    /// Danger symbol (awash or submerged, no depth)
    Danger53,
    /// Isolated danger symbol (within safety contour)
    Isodgr51,
    /// Land area symbol (always dry)
    Lndare01,
    /// Foul ground symbol
    Foulgnd1,
}

impl ObstrnSymbol {
    pub fn symbol_name(&self) -> &'static str {
        match self {
            Self::Obstrn01 => "OBSTRN01",
            Self::Obstrn03 => "OBSTRN03",
            Self::Obstrn11 => "OBSTRN11",
            Self::Uwtroc03 => "UWTROC03",
            Self::Uwtroc04 => "UWTROC04",
            Self::Danger51 => "DANGER51",
            Self::Danger52 => "DANGER52",
            Self::Danger53 => "DANGER53",
            Self::Isodgr51 => "ISODGR51",
            Self::Lndare01 => "LNDARE01",
            Self::Foulgnd1 => "FOULGND1",
        }
    }
}

/// Result from OBSTRN04 procedure
pub struct Obstrn04Result {
    /// Primary symbol to display
    pub symbol: ObstrnSymbol,
    /// Whether to show sounding value alongside symbol
    pub show_sounding: bool,
    /// Whether this is an isolated danger (should be DISPLAYBASE priority)
    pub is_isolated_danger: bool,
    /// Depth value for sounding display (if show_sounding is true)
    pub depth_value: Option<f64>,
}

/// UDWHAZ03 — is this object a danger in otherwise safe water?
///
/// Two conditions, both required (s52cnsy.cpp `_UDWHAZ03`):
///  1. the object is no deeper than the safety contour, and
///  2. the water it sits in is otherwise safe — i.e. an intersecting depth
///     area's DRVAL1 reaches the safety contour, or an intersecting depth line
///     is shallower than it.
///
/// An object of unknown depth (`None`) is a danger wherever it lies, unless
/// EXPSOU says it is no shallower than its surroundings. EXPSOU has no say
/// over a depth that is known.
///
/// Condition 2 is what needs the surrounding chart. Testing depth alone — as
/// Manx did before it had [`CsContext`] — marks every shallow rock inside
/// shallow water as an isolated danger, scattering ISODGR51 over ground that
/// OpenCPN symbolises as an ordinary rock with its sounding.
pub(super) fn udwhaz03(
    depth_value: Option<f64>,
    feature: &Feature,
    settings: &MarinerSettings,
    ctx: &CsContext,
) -> bool {
    let safety = crate::s52::settings::metres(settings.safety_contour);
    match depth_value {
        None => {
            let expsou = feature.attribute_int("EXPSOU").unwrap_or(0);
            expsou != 1 || ctx.indicates_danger(safety, expsou)
        }
        Some(depth) => depth <= safety && ctx.indicates_danger(safety, 0),
    }
}

/// Does UDWHAZ03 stand by this obstruction or underwater rock?
pub(super) fn obstrn04_danger(feature: &Feature, settings: &MarinerSettings, ctx: &CsContext) -> bool {
    udwhaz03(danger_depth(feature), feature, settings, ctx)
}

/// Depth used for the danger assessment. VALSOU when present, otherwise
/// inferred from CATOBS/WATLEV — but only for objects that are not exposed
/// soundings: with EXPSOU 1 and no VALSOU, s52cnsy.cpp leaves depth_value at
/// its UNKNOWN sentinel, which `None` stands for here.
fn danger_depth(feature: &Feature) -> Option<f64> {
    if let Some(v) = feature.attribute_float("VALSOU") {
        return Some(v);
    }
    if feature.attribute_int("EXPSOU") == Some(1) {
        return None;
    }
    Some(if feature.attribute_int("CATOBS") == Some(6) {
        0.01
    } else {
        match feature.attribute_int("WATLEV") {
            Some(5) => 0.0,  // subject to inundation
            Some(3) => 0.01, // covers and uncovers
            _ => -15.0,
        }
    })
}

/// OBSTRN04 - Obstruction symbol selection for point features
///
/// Matches OpenCPN logic for selecting obstruction symbols based on:
/// - VALSOU: Sounding depth value
/// - WATLEV: Water level (1=always dry, 2=always submerged, 3=covers/uncovers, 4=awash, 5=subject to inundation)
/// - EXPSOU: Exposition of sounding
/// - Object class (OBSTRN vs UWTROC)
pub fn obstrn04(
    feature: &Feature,
    settings: &MarinerSettings,
    ctx: &CsContext,
) -> Obstrn04Result {
    let valsou = feature.attribute_float("VALSOU");
    let watlev = feature.attribute_int("WATLEV").unwrap_or(0);

    let is_uwtroc = feature.object_class == ObjectClass::UnderwaterRock;

    let depth_value = danger_depth(feature);

    // UDWHAZ03 gives nothing for an object that is dry (WATLEV 1 or 2):
    // it is land to steer round, not a hidden danger. Decided once, here, so
    // the point and the area paths cannot disagree about it.
    let is_isolated = udwhaz03(depth_value, feature, settings, ctx)
        && !matches!(watlev, 1 | 2);

    if is_isolated {
        return Obstrn04Result {
            symbol: ObstrnSymbol::Isodgr51,
            show_sounding: false,
            is_isolated_danger: true,
            depth_value,
        };
    }

    // Handle point features
    if feature.feature_type == FeatureType::Point {
        return obstrn04_point(feature, valsou, watlev, is_uwtroc, depth_value);
    }

    // Handle line features
    if feature.feature_type == FeatureType::Line {
        return obstrn04_line(valsou, depth_value);
    }

    // Handle area features
    obstrn04_area(valsou, watlev, depth_value)
}

fn obstrn04_point(
    _feature: &Feature,
    valsou: Option<f64>,
    watlev: i32,
    is_uwtroc: bool,
    depth_value: Option<f64>,
) -> Obstrn04Result {
    let mut show_sounding = false;

    let symbol = if let Some(v) = valsou {
        if v <= 20.0 {
            if is_uwtroc {
                // Underwater rock with sounding
                match watlev {
                    3 => {
                        show_sounding = true;
                        ObstrnSymbol::Danger51
                    }
                    4 | 5 => ObstrnSymbol::Uwtroc04,
                    _ => {
                        show_sounding = true;
                        ObstrnSymbol::Danger51
                    }
                }
            } else {
                // OBSTRN with sounding
                match watlev {
                    1 | 2 => ObstrnSymbol::Lndare01,
                    3 => {
                        show_sounding = true;
                        ObstrnSymbol::Danger52
                    }
                    4 | 5 => {
                        show_sounding = true;
                        ObstrnSymbol::Danger53
                    }
                    _ => {
                        show_sounding = true;
                        ObstrnSymbol::Danger51
                    }
                }
            }
        } else {
            // Deep (> 20m)
            show_sounding = true;
            ObstrnSymbol::Danger52
        }
    } else {
        // No VALSOU
        if is_uwtroc {
            match watlev {
                2 => ObstrnSymbol::Lndare01,
                3 => ObstrnSymbol::Uwtroc03,
                _ => ObstrnSymbol::Uwtroc04,
            }
        } else {
            match watlev {
                1 | 2 => ObstrnSymbol::Obstrn11,
                3 => ObstrnSymbol::Obstrn01,
                4 | 5 => ObstrnSymbol::Obstrn03,
                _ => ObstrnSymbol::Obstrn01,
            }
        }
    };

    Obstrn04Result {
        symbol,
        show_sounding,
        is_isolated_danger: false,
        depth_value,
    }
}

fn obstrn04_line(valsou: Option<f64>, depth_value: Option<f64>) -> Obstrn04Result {
    // Line features get line style, not symbol
    // This returns a placeholder - actual line style handled separately
    Obstrn04Result {
        symbol: ObstrnSymbol::Obstrn01,
        show_sounding: valsou.is_some() && valsou.unwrap() <= 20.0,
        is_isolated_danger: false,
        depth_value,
    }
}

fn obstrn04_area(valsou: Option<f64>, watlev: i32, depth_value: Option<f64>) -> Obstrn04Result {
    // Area obstructions get fill pattern + line style; an isolated danger
    // has already been returned by the caller.
    let show_sounding = valsou.is_some() && valsou.unwrap() <= 20.0;

    // Default area obstruction symbol
    let symbol = match watlev {
        1 | 2 => ObstrnSymbol::Obstrn11,
        3 => ObstrnSymbol::Obstrn01,
        _ => ObstrnSymbol::Obstrn01,
    };

    Obstrn04Result {
        symbol,
        show_sounding,
        is_isolated_danger: false,
        depth_value,
    }
}

/// Generate render instructions for OBSTRN04.
///
/// Follows the three continuations of s52cnsy.cpp OBSTRN04 directly — point,
/// line and area are genuinely different symbolisations, not one symbol with
/// decorations. In particular an *area* obstruction is filled with a depth
/// shade (`AC`), never marked with a point symbol.
///
/// Deviation: where OpenCPN appends SNDFRM02's digit *symbols*
/// (`SY(SOUNDG21);SY(SOUNDG12)`), Manx emits the sounding as a text
/// instruction, as it does for soundings everywhere else.
pub fn obstrn04_instructions(
    feature: &Feature,
    settings: &MarinerSettings,
    ctx: &CsContext,
) -> Vec<RenderInstruction> {
    let result = obstrn04(feature, settings, ctx);
    let valsou = feature.attribute_float("VALSOU");
    // OpenCPN's "attribute absent" sentinel for WATLEV is -9, which is distinct
    // from every real enum value and selects the default branch.
    let watlev = feature.attribute_int("WATLEV");
    let catobs = feature.attribute_int("CATOBS");
    let mut out = Vec::new();

    // UDWHAZ03 only produces its symbol when the object is not permanently dry.
    let udwhaz = result.is_isolated_danger;

    match feature.feature_type {
        FeatureType::Point | FeatureType::Multipoint => {
            out.push(RenderInstruction::Symbol {
                name: result.symbol.symbol_name().to_string(),
                rotation: None,
            });
            if result.show_sounding {
                out.push(sounding_text(result.depth_value.unwrap_or(0.0)));
            }
            out.extend(quapnt01(feature));
        }

        FeatureType::Line => {
            // Continuation B
            let pattern = if udwhaz {
                LinePattern::Dotted
            } else {
                match valsou {
                    Some(v) if v > 20.0 => LinePattern::Dashed,
                    _ => LinePattern::Dotted,
                }
            };
            out.push(RenderInstruction::LineStyle {
                pattern,
                width: 2,
                color: "CHBLK".to_string(),
            });
            if !udwhaz {
                if let Some(v) = valsou {
                    if v <= 20.0 {
                        out.push(sounding_text(v));
                    }
                }
            }
        }

        FeatureType::Area => {
            // Continuation C
            if udwhaz {
                out.push(RenderInstruction::AreaColor {
                    color: "DEPVS".to_string(),
                    transparency: None,
                });
                out.push(RenderInstruction::AreaPattern {
                    pattern: "FOULAR01".to_string(),
                });
                out.push(RenderInstruction::LineStyle {
                    pattern: LinePattern::Dotted,
                    width: 2,
                    color: "CHBLK".to_string(),
                });
                out.push(RenderInstruction::Symbol {
                    name: ObstrnSymbol::Isodgr51.symbol_name().to_string(),
                    rotation: None,
                });
            } else if let Some(v) = valsou {
                out.push(RenderInstruction::LineStyle {
                    pattern: if v > 20.0 {
                        LinePattern::Dashed
                    } else {
                        LinePattern::Dotted
                    },
                    width: 2,
                    color: "CHBLK".to_string(),
                });
                out.push(sounding_text(v));
            } else {
                let (fill, line_pattern, line_color, foul) = match watlev {
                    Some(1) | Some(2) => ("CHBRN", LinePattern::Solid, "CSTLN", false),
                    Some(4) => ("DEPIT", LinePattern::Dashed, "CSTLN", false),
                    Some(3) | Some(5) => {
                        ("DEPVS", LinePattern::Dotted, "CHBLK", catobs == Some(6))
                    }
                    _ => ("DEPVS", LinePattern::Dotted, "CHBLK", false),
                };
                out.push(RenderInstruction::AreaColor {
                    color: fill.to_string(),
                    transparency: None,
                });
                if foul {
                    out.push(RenderInstruction::AreaPattern {
                        pattern: "FOULAR01".to_string(),
                    });
                }
                out.push(RenderInstruction::LineStyle {
                    pattern: line_pattern,
                    width: 2,
                    color: line_color.to_string(),
                });
            }
            out.extend(quapnt01(feature));
        }
    }

    // OpenCPN prints OBJNAM for a named obstruction ("Horn Rock" in the NZ
    // ENCs) regardless of primitive — s52cnsy.cpp appends this at `end:`.
    if feature.attribute_str("OBJNAM").is_some() {
        out.push(RenderInstruction::Text {
            attribute: "OBJNAM".to_string(),
            format: None,
            hjust: 1,
            vjust: 2,
            xoffs: -1,
            yoffs: -1,
            color: "CHBLK".to_string(),
            style: 1,
            weight: 5,
            width: 1,
            bsize: 18,
            // s52cnsy.cpp appends this verbatim as
            // "TX(OBJNAM,1,2,3,'15118',-1,-1,CHBLK,26)" — proportional.
            space: 3,
            dis: 26,
        });
    }

    out
}

/// The sounding value drawn beside an obstruction.
fn sounding_text(depth: f64) -> RenderInstruction {
    RenderInstruction::Text {
        attribute: "VALSOU".to_string(),
        format: Some("%4.1lf".to_string()),
        hjust: 3,
        vjust: 1,
        xoffs: 1,
        yoffs: 1,
        color: if depth <= 20.0 { "CHBLK" } else { "CHGRD" }.to_string(),
        style: 1,
        weight: 5,
        width: 1,
        bsize: 10,
        // Renderer-generated sounding text: standard pitch, as SNDFRM02's
        // digit symbols are evenly spaced.
        space: 2,
        dis: 11,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The contours these depth cases were written against. Pinned here so they
    /// test the procedure rather than `MarinerSettings::default()`, which
    /// tracks s52plib's own defaults and has changed under them once already.
    fn test_contours() -> MarinerSettings {
        MarinerSettings {
            safety_depth: 10.0,
            safety_contour: 10.0,
            shallow_contour: 2.0,
            deep_contour: 30.0,
            ..Default::default()
        }
    }

    use crate::senc::AttributeValue;

    fn make_obstrn(valsou: Option<f64>, watlev: Option<i32>) -> Feature {
        let mut attributes = crate::senc::Attributes::new();
        if let Some(v) = valsou {
            attributes.insert("VALSOU", AttributeValue::Float(v));
        }
        if let Some(w) = watlev {
            attributes.insert("WATLEV", AttributeValue::Integer(w));
        }
        Feature {
            type_code: 0,
            object_class: ObjectClass::Obstruction,
            feature_type: FeatureType::Point,
            attributes,
            area_geometry: None,
            point_geometry: None,
            line_geometry: None,
            multipoint_geometry: None,
        }
    }

    fn make_uwtroc(valsou: Option<f64>, watlev: Option<i32>) -> Feature {
        let mut attributes = crate::senc::Attributes::new();
        if let Some(v) = valsou {
            attributes.insert("VALSOU", AttributeValue::Float(v));
        }
        if let Some(w) = watlev {
            attributes.insert("WATLEV", AttributeValue::Integer(w));
        }
        Feature {
            type_code: 0,
            object_class: ObjectClass::UnderwaterRock,
            feature_type: FeatureType::Point,
            attributes,
            area_geometry: None,
            point_geometry: None,
            line_geometry: None,
            multipoint_geometry: None,
        }
    }

    #[test]
    fn test_obstrn_no_valsou_default() {
        let feature = make_obstrn(None, None);
        let settings = test_contours();
        let result = obstrn04(&feature, &settings, CsContext::EMPTY);
        assert_eq!(result.symbol, ObstrnSymbol::Obstrn01);
        assert!(!result.show_sounding);
    }

    #[test]
    fn test_obstrn_above_water_no_valsou() {
        // WATLEV=1 (partly submerged at high water) -> OBSTRN11
        let feature = make_obstrn(None, Some(1));
        let settings = test_contours();
        let result = obstrn04(&feature, &settings, CsContext::EMPTY);
        assert_eq!(result.symbol, ObstrnSymbol::Obstrn11);
    }

    #[test]
    fn test_obstrn_submerged_with_depth() {
        // WATLEV=3 (always under water) with a VALSOU of 20 m or less ->
        // DANGER52 plus the sounding.
        let feature = make_obstrn(Some(15.0), Some(3));
        let settings = test_contours();
        let result = obstrn04(&feature, &settings, CsContext::EMPTY);
        assert_eq!(result.symbol, ObstrnSymbol::Danger52);
        assert!(result.show_sounding);
    }

    #[test]
    fn test_obstrn_instructions_with_text() {
        let feature = make_obstrn(Some(15.0), Some(3));
        let settings = test_contours();
        let instrs = obstrn04_instructions(&feature, &settings, CsContext::EMPTY);

        // The danger symbol, then the sounding (black: it is within 20 m).
        assert_eq!(s52(&instrs), ["SY(DANGER52)", "TE('%4.1lf','VALSOU',3,1,2,'15110',1,1,CHBLK,11)"]);
    }

    fn s52(instrs: &[RenderInstruction]) -> Vec<String> {
        instrs.iter().map(|i| i.to_s52()).collect()
    }

    fn with_type(mut f: Feature, t: FeatureType) -> Feature {
        f.feature_type = t;
        f
    }

    fn deep_water() -> CsContext {
        CsContext {
            area_drval1: vec![20.0],
            line_drval2: vec![],
            ..Default::default()
        }
    }

    /// UDWHAZ03 compares `depth_value <= safety_contour`: an obstruction lying
    /// exactly at the safety contour in otherwise safe water is still an
    /// isolated danger. One a centimetre deeper is not.
    #[test]
    fn obstruction_at_the_safety_contour_is_an_isolated_danger() {
        let settings = test_contours(); // safety contour 10 m
        let at = obstrn04(&make_obstrn(Some(10.0), Some(3)), &settings, &deep_water());
        assert!(at.is_isolated_danger);
        assert_eq!(at.symbol, ObstrnSymbol::Isodgr51);

        let below = obstrn04(&make_obstrn(Some(10.01), Some(3)), &settings, &deep_water());
        assert!(!below.is_isolated_danger);
        assert_eq!(below.symbol, ObstrnSymbol::Danger52);
    }

    /// A point isolated danger is drawn as ISODGR51 alone — no sounding.
    #[test]
    fn isolated_danger_point_draws_only_isodgr51() {
        let settings = test_contours();
        let instrs = obstrn04_instructions(&make_uwtroc(Some(3.0), Some(3)), &settings, &deep_water());
        assert_eq!(s52(&instrs), ["SY(ISODGR51)"]);
    }

    /// An object that stands above the water (S-57 WATLEV 1, partly
    /// submerged at high water, or 2, always dry) is not given the
    /// isolated-danger symbol even when the water around it is deep: UDWHAZ03
    /// leaves its command string empty for those, and the ordinary symbol is
    /// drawn.
    #[test]
    fn dry_rock_in_deep_water_keeps_its_own_symbol() {
        let settings = test_contours();
        let r = obstrn04(&make_uwtroc(None, Some(2)), &settings, &deep_water());
        assert_eq!(r.symbol, ObstrnSymbol::Lndare01);
        assert!(!r.is_isolated_danger);

        let r = obstrn04(&make_obstrn(None, Some(1)), &settings, &deep_water());
        assert_eq!(r.symbol, ObstrnSymbol::Obstrn11);
        assert!(!r.is_isolated_danger);
    }

    /// Without VALSOU the depth is inferred: a rock always under water
    /// (WATLEV 3) is taken as 0.01 m — shallower than any safety contour — so
    /// in deep water it is an isolated danger.
    #[test]
    fn submerged_rock_without_sounding_in_deep_water_is_isolated() {
        let r = obstrn04(&make_uwtroc(None, Some(3)), &test_contours(), &deep_water());
        assert!(r.is_isolated_danger);
        assert_eq!(r.symbol, ObstrnSymbol::Isodgr51);
    }

    /// `_UDWHAZ03` reads EXPSOU only for an object of unknown depth: a rock
    /// charted at 5 m in 20 m of water is a danger, "exposed" or not.
    #[test]
    fn expsou_counts_only_when_the_depth_is_unknown() {
        let danger = |valsou, expsou, ctx: &CsContext| {
            let mut f = make_obstrn(valsou, Some(3));
            f.attributes.insert("EXPSOU", AttributeValue::Integer(expsou));
            obstrn04(&f, &test_contours(), ctx).is_isolated_danger
        };
        assert!(danger(Some(5.0), 1, &deep_water()));
        assert!(danger(Some(5.0), 2, &deep_water()));
        assert!(!danger(Some(15.0), 1, &deep_water()), "deeper than the safety contour");
        // No depth, and no shallower than the water around it.
        assert!(!danger(None, 1, &deep_water()));
        assert!(danger(None, 2, &deep_water()));
    }

    /// The rest of continuation A, point by point against s52cnsy.cpp.
    #[test]
    fn point_symbol_table_matches_obstrn04() {
        let settings = test_contours();
        let sym = |f: Feature| obstrn04(&f, &settings, CsContext::EMPTY);

        // UWTROC with a sounding.
        let r = sym(make_uwtroc(Some(5.0), Some(4)));
        assert_eq!((r.symbol, r.show_sounding), (ObstrnSymbol::Uwtroc04, false));
        let r = sym(make_uwtroc(Some(5.0), None));
        assert_eq!((r.symbol, r.show_sounding), (ObstrnSymbol::Danger51, true));
        // UWTROC without a sounding.
        assert_eq!(sym(make_uwtroc(None, None)).symbol, ObstrnSymbol::Uwtroc04);
        assert_eq!(sym(make_uwtroc(None, Some(4))).symbol, ObstrnSymbol::Uwtroc04);
        // OBSTRN with a sounding.
        let r = sym(make_obstrn(Some(5.0), Some(1)));
        assert_eq!((r.symbol, r.show_sounding), (ObstrnSymbol::Lndare01, false));
        let r = sym(make_obstrn(Some(5.0), Some(5)));
        assert_eq!((r.symbol, r.show_sounding), (ObstrnSymbol::Danger53, true));
        // A sounding exactly 20 m deep is still "shallow" for this table.
        let r = sym(make_obstrn(Some(20.0), Some(4)));
        assert_eq!(r.symbol, ObstrnSymbol::Danger53);
        // OBSTRN without a sounding.
        assert_eq!(sym(make_obstrn(None, Some(2))).symbol, ObstrnSymbol::Obstrn11);
        assert_eq!(sym(make_obstrn(None, Some(3))).symbol, ObstrnSymbol::Obstrn01);
        assert_eq!(sym(make_obstrn(None, Some(5))).symbol, ObstrnSymbol::Obstrn03);
    }

    #[test]
    fn deep_obstruction_sounding_is_grey() {
        let instrs =
            obstrn04_instructions(&make_obstrn(Some(25.0), Some(3)), &test_contours(), CsContext::EMPTY);
        assert_eq!(
            s52(&instrs),
            ["SY(DANGER52)", "TE('%4.1lf','VALSOU',3,1,2,'15110',1,1,CHGRD,11)"]
        );
    }

    /// Continuation B: a line obstruction is dotted within 20 m (with its
    /// sounding) and dashed deeper (without).
    #[test]
    fn line_obstruction_style_follows_its_depth() {
        let settings = test_contours();
        let line = |v| {
            s52(&obstrn04_instructions(
                &with_type(make_obstrn(v, None), FeatureType::Line),
                &settings,
                CsContext::EMPTY,
            ))
        };
        assert_eq!(
            line(Some(5.0)),
            ["LS(DOTT,2,CHBLK)", "TE('%4.1lf','VALSOU',3,1,2,'15110',1,1,CHBLK,11)"]
        );
        assert_eq!(line(Some(25.0)), ["LS(DASH,2,CHBLK)"]);
        assert_eq!(line(None), ["LS(DOTT,2,CHBLK)"]);
    }

    /// Continuation C: area obstructions are filled, never marked with a
    /// point symbol, and the fill depends on WATLEV.
    #[test]
    fn area_obstruction_fill_follows_watlev() {
        let settings = test_contours();
        let area = |f: Feature| {
            s52(&obstrn04_instructions(&with_type(f, FeatureType::Area), &settings, CsContext::EMPTY))
        };
        assert_eq!(area(make_obstrn(None, None)), ["AC(DEPVS)", "LS(DOTT,2,CHBLK)"]);
        assert_eq!(area(make_obstrn(None, Some(1))), ["AC(CHBRN)", "LS(SOLD,2,CSTLN)"]);
        assert_eq!(area(make_obstrn(None, Some(4))), ["AC(DEPIT)", "LS(DASH,2,CSTLN)"]);
        assert_eq!(area(make_obstrn(None, Some(3))), ["AC(DEPVS)", "LS(DOTT,2,CHBLK)"]);
        // Foul ground (CATOBS 6) always under water gets the pattern.
        let mut foul = make_obstrn(None, Some(3));
        foul.attributes.insert("CATOBS", AttributeValue::Integer(6));
        assert_eq!(area(foul), ["AC(DEPVS)", "AP(FOULAR01)", "LS(DOTT,2,CHBLK)"]);
        // With a sounding: an outline and the depth, no fill.
        assert_eq!(
            area(make_obstrn(Some(25.0), None)),
            ["LS(DASH,2,CHBLK)", "TE('%4.1lf','VALSOU',3,1,2,'15110',1,1,CHGRD,11)"]
        );
    }

    #[test]
    fn isolated_danger_area_is_filled_and_marked() {
        let f = with_type(make_obstrn(Some(5.0), None), FeatureType::Area);
        let instrs = obstrn04_instructions(&f, &test_contours(), &deep_water());
        assert_eq!(
            s52(&instrs),
            ["AC(DEPVS)", "AP(FOULAR01)", "LS(DOTT,2,CHBLK)", "SY(ISODGR51)"]
        );
    }

    /// s52cnsy.cpp OBSTRN04 continuation C draws an area obstruction that
    /// UDWHAZ03 flags as dangerous but is WATLEV 1/2 (dry) with the ordinary
    /// dry-area fill: UDWHAZ03 returns no symbol for dry objects, so the
    /// `0 != udwhaz03str->Len()` branch is not taken.
    #[test]
    fn dry_area_obstruction_in_deep_water_keeps_the_dry_fill() {
        let f = with_type(make_obstrn(None, Some(1)), FeatureType::Area);
        let instrs = obstrn04_instructions(&f, &test_contours(), &deep_water());
        assert_eq!(s52(&instrs), ["AC(CHBRN)", "LS(SOLD,2,CSTLN)"]);
    }

    #[test]
    fn named_obstruction_carries_its_name() {
        let mut f = make_obstrn(None, Some(3));
        f.attributes.insert("OBJNAM", AttributeValue::String("Horn Rock".to_string()));
        let instrs = obstrn04_instructions(&f, &test_contours(), CsContext::EMPTY);
        assert_eq!(
            s52(&instrs),
            ["SY(OBSTRN01)", "TX(OBJNAM,1,2,3,'15118',-1,-1,CHBLK,26)"]
        );
    }

    #[test]
    fn test_obstrn_covers_and_uncovers_with_depth() {
        // WATLEV=4 (covers and uncovers) with a sounding -> DANGER53
        let feature = make_obstrn(Some(12.0), Some(4));
        let settings = test_contours();
        let result = obstrn04(&feature, &settings, CsContext::EMPTY);
        assert_eq!(result.symbol, ObstrnSymbol::Danger53);
        assert!(result.show_sounding);
    }

    #[test]
    fn test_uwtroc_submerged_no_valsou() {
        // UWTROC with WATLEV=3 (always under water), no VALSOU -> UWTROC03
        let feature = make_uwtroc(None, Some(3));
        let settings = test_contours();
        let result = obstrn04(&feature, &settings, CsContext::EMPTY);
        assert_eq!(result.symbol, ObstrnSymbol::Uwtroc03);
    }

    #[test]
    fn test_uwtroc_with_depth() {
        // UWTROC with a sounding within 20 m, WATLEV=3 -> DANGER51
        let feature = make_uwtroc(Some(15.0), Some(3));
        let settings = test_contours();
        let result = obstrn04(&feature, &settings, CsContext::EMPTY);
        assert_eq!(result.symbol, ObstrnSymbol::Danger51);
        assert!(result.show_sounding);
    }

    #[test]
    fn test_isolated_danger() {
        // A 5 m obstruction inside water whose shallow limit is 10 m: shallower
        // than the safety contour, in otherwise safe water -> ISODGR51.
        let feature = make_obstrn(Some(5.0), Some(3));
        let settings = test_contours(); // safety_contour = 10.0
        let ctx = CsContext {
            area_drval1: vec![10.0],
            line_drval2: vec![],
            ..Default::default()
        };
        let result = obstrn04(&feature, &settings, &ctx);
        assert_eq!(result.symbol, ObstrnSymbol::Isodgr51);
        assert!(result.is_isolated_danger);
    }

    #[test]
    fn test_shallow_obstruction_in_shallow_water_is_not_isolated() {
        // The same obstruction inside a 0-2 m area is part of that shallow
        // water, not an isolated danger — this is the case Manx used to get
        // wrong, before UDWHAZ03 could see its surroundings.
        let feature = make_obstrn(Some(5.0), Some(3));
        let settings = test_contours();
        let ctx = CsContext {
            area_drval1: vec![0.0],
            line_drval2: vec![],
            ..Default::default()
        };
        let result = obstrn04(&feature, &settings, &ctx);
        assert_eq!(result.symbol, ObstrnSymbol::Danger52);
        assert!(result.show_sounding);
        assert!(!result.is_isolated_danger);
    }

    #[test]
    fn test_deep_obstruction() {
        // Deep obstruction (VALSOU > 20m) -> DANGER52
        let feature = make_obstrn(Some(25.0), Some(3));
        let settings = test_contours();
        let result = obstrn04(&feature, &settings, CsContext::EMPTY);
        assert_eq!(result.symbol, ObstrnSymbol::Danger52);
        assert!(result.show_sounding);
    }
}
