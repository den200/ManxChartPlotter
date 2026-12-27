//! WRECKS02 - Wreck Conditional Symbology Procedure
//!
//! Selects appropriate wreck symbols based on depth (VALSOU), water level (WATLEV),
//! category (CATWRK), and safety contour settings.
//!
//! OpenCPN reference: s52cnsy.cpp:3239-3500

use crate::s52::instruction::{LinePattern, RenderInstruction};
use super::obstrn::udwhaz03;
use crate::s52::cs::{quapos::quapnt01, CsContext};
use crate::s52::MarinerSettings;
use crate::senc::{Feature, FeatureType};

/// Parse QUASOU attribute (comma-separated list)
fn parse_quasou(quasou_attr: Option<&str>) -> Vec<u8> {
    match quasou_attr {
        Some(s) => s
            .split(',')
            .filter_map(|c| c.trim().parse::<u8>().ok())
            .collect(),
        None => vec![],
    }
}

/// QUASOU 7: least depth unknown, safe clearance at the value shown.
fn least_depth_unknown(feature: &Feature) -> bool {
    parse_quasou(feature.attribute_str("QUASOU")).contains(&7)
}

/// Does UDWHAZ03 stand by this wreck? Not asked for QUASOU 7, where the
/// sounding is a clearance and not a least depth.
pub(super) fn wrecks02_danger(feature: &Feature, settings: &MarinerSettings, ctx: &CsContext) -> bool {
    !least_depth_unknown(feature) && udwhaz03(danger_depth(feature), feature, settings, ctx)
}

/// Depth used for the danger assessment. s52cnsy.cpp WRECKS02 prefers
/// VALSOU, then infers from CATWRK — a wreck recorded as "non-dangerous"
/// stands in for 20 m of clearance — and only falls back to WATLEV when the
/// category is absent. Deriving from WATLEV alone made every covering wreck
/// look 1 cm deep, and therefore an isolated danger. `None`: unknown.
fn danger_depth(feature: &Feature) -> Option<f64> {
    if let Some(v) = feature.attribute_float("VALSOU") {
        return Some(v);
    }
    match (feature.attribute_int("CATWRK"), feature.attribute_int("WATLEV")) {
        (Some(1), _) => Some(20.0),        // non-dangerous
        (Some(2), _) => Some(0.0),         // dangerous
        (Some(4) | Some(5), _) => Some(-15.0), // hull / mast showing
        (Some(_), _) => None,              // distributed remains
        (None, Some(3)) => Some(0.01),     // covers and uncovers
        (None, Some(5)) => Some(0.0),      // subject to inundation
        (None, None | Some(1 | 2 | 4 | 6)) => Some(-15.0),
        (None, Some(_)) => None,
    }
}

/// Generate render instructions for WRECKS02.
///
/// Follows the two continuations of s52cnsy.cpp WRECKS02. A wreck *with* a
/// sounding is drawn as a danger symbol plus the literal text "Wk" plus its
/// depth — not as one of the WRECKS0x pictorial symbols, which are only for
/// wrecks whose depth is unknown.
///
/// Deviation: OpenCPN appends SNDFRM02's digit symbols; Manx emits the
/// sounding as text, as it does for soundings everywhere else.
pub fn wrecks02_instructions(
    feature: &Feature,
    settings: &MarinerSettings,
    ctx: &CsContext,
) -> Vec<RenderInstruction> {
    let valsou = feature.attribute_float("VALSOU");
    let watlev = feature.attribute_int("WATLEV");
    let catwrk = feature.attribute_int("CATWRK");
    // UDWHAZ03 has no symbol for what stands dry (WATLEV 1 or 2).
    let isolated = wrecks02_danger(feature, settings, ctx) && !matches!(watlev, Some(1) | Some(2));
    let safety = crate::s52::settings::metres(settings.safety_contour);
    let mut out = Vec::new();

    if feature.feature_type == FeatureType::Area {
        // Continuation B
        let quapos = feature.attribute_int("QUAPOS").unwrap_or(0);
        if (2..10).contains(&quapos) {
            out.push(RenderInstruction::LineComplex {
                name: "LOWACC41".to_string(),
            });
        } else if isolated {
            out.push(line(LinePattern::Dotted, "CHBLK"));
        } else if let Some(v) = valsou {
            out.push(line(
                if v <= 20.0 {
                    LinePattern::Dotted
                } else {
                    LinePattern::Dashed
                },
                "CHBLK",
            ));
        } else {
            out.push(match watlev {
                Some(1) | Some(2) => line(LinePattern::Solid, "CSTLN"),
                Some(4) => line(LinePattern::Dashed, "CSTLN"),
                _ => line(LinePattern::Dotted, "CSTLN"),
            });
        }

        match valsou {
            Some(v) => {
                if isolated {
                    out.push(symbol("ISODGR51"));
                }
                out.extend(quapnt01(feature));
                if v <= 20.0 {
                    out.push(sounding_text(v));
                }
            }
            None => {
                out.push(RenderInstruction::AreaColor {
                    color: match watlev {
                        Some(1) | Some(2) => "CHBRN",
                        Some(4) => "DEPIT",
                        _ => "DEPVS",
                    }
                    .to_string(),
                    transparency: None,
                });
                if isolated {
                    out.push(symbol("ISODGR51"));
                }
                out.extend(quapnt01(feature));
            }
        }
        return out;
    }

    // Continuation A (point)
    if isolated {
        out.push(symbol("ISODGR51"));
        out.extend(quapnt01(feature));
        return out;
    }

    match valsou {
        Some(v) => {
            out.push(symbol(if v < safety { "DANGER51" } else { "DANGER52" }));
            out.push(RenderInstruction::Text {
                attribute: "'Wk'".to_string(),
                format: None,
                hjust: 3,
                vjust: 1,
                xoffs: 2,
                yoffs: 0,
                color: "CHBLK".to_string(),
                style: 1,
                weight: 5,
                width: 1,
                bsize: 10,
                // s52cnsy.cpp: "TX('Wk',3,1,2,'15110',2,0,CHBLK,21)".
                space: 2,
                dis: 21,
            });
            if least_depth_unknown(feature) {
                out.push(symbol("WRECKS07"));
            }
            out.push(sounding_text(v));
        }
        None => {
            // Pictorial wreck symbols. s52cnsy.cpp draws nothing at all
            // when one of the two is missing; a wreck the chart says little
            // about is still a wreck, and S-52's own flowchart ends in
            // WRECKS05 for whatever it has not named.
            let sym = match (catwrk, watlev) {
                (Some(1), Some(3)) => "WRECKS04",
                (Some(4 | 5), _) | (_, Some(1 | 2 | 4 | 5)) => "WRECKS01",
                _ => "WRECKS05",
            };
            out.push(symbol(sym));
        }
    }
    out.extend(quapnt01(feature));

    out
}

fn symbol(name: &str) -> RenderInstruction {
    RenderInstruction::Symbol {
        name: name.to_string(),
        rotation: None,
    }
}

fn line(pattern: LinePattern, color: &str) -> RenderInstruction {
    RenderInstruction::LineStyle {
        pattern,
        width: 2,
        color: color.to_string(),
    }
}

/// The sounding value drawn beside a wreck.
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

    use crate::senc::{AttributeValue, FeatureType, ObjectClass};

    fn make_wreck(valsou: Option<f64>, watlev: Option<i32>, catwrk: Option<i32>) -> Feature {
        let mut attributes = crate::senc::Attributes::new();
        if let Some(v) = valsou {
            attributes.insert("VALSOU", AttributeValue::Float(v));
        }
        if let Some(w) = watlev {
            attributes.insert("WATLEV", AttributeValue::Integer(w));
        }
        if let Some(c) = catwrk {
            attributes.insert("CATWRK", AttributeValue::Integer(c));
        }
        Feature {
            type_code: 0,
            object_class: ObjectClass::Wreck,
            feature_type: FeatureType::Point,
            attributes,
            area_geometry: None,
            point_geometry: None,
            line_geometry: None,
            multipoint_geometry: None,
        }
    }

    fn s52(instrs: &[RenderInstruction]) -> Vec<String> {
        instrs.iter().map(|i| i.to_s52()).collect()
    }

    fn deep_water() -> CsContext {
        CsContext {
            area_drval1: vec![20.0],
            line_drval2: vec![],
            ..Default::default()
        }
    }

    /// "Wk" in s52cnsy.cpp: TX('Wk',3,1,2,'15110',2,0,CHBLK,21).
    const WK: &str = "TX('Wk',3,1,2,'15110',2,0,CHBLK,21)";

    fn sounding(colour: &str) -> String {
        format!("TE('%4.1lf','VALSOU',3,1,2,'15110',1,1,{colour},11)")
    }

    #[test]
    fn test_wreck_dangerous() {
        // CATWRK=2 (dangerous) with shallow depth
        let feature = make_wreck(Some(5.0), Some(3), Some(2));
        let settings = test_contours();
        // Shallower than the safety contour AND lying in otherwise safe water.
        let ctx = CsContext {
            area_drval1: vec![10.0],
            line_drval2: vec![],
            ..Default::default()
        };
        // A point isolated danger is ISODGR51 alone.
        assert_eq!(s52(&wrecks02_instructions(&feature, &settings, &ctx)), ["SY(ISODGR51)"]);
    }

    /// A wreck with a sounding is not drawn with a pictorial wreck symbol:
    /// s52cnsy.cpp draws DANGER51 when it is shallower than the safety
    /// contour, DANGER52 otherwise, then "Wk" and the depth — whatever the
    /// wreck's category or water level.
    #[test]
    fn sounded_wreck_is_a_danger_symbol_with_wk_and_its_depth() {
        let settings = test_contours(); // safety contour 10 m
        let draw = |f: Feature| s52(&wrecks02_instructions(&f, &settings, CsContext::EMPTY));

        assert_eq!(
            draw(make_wreck(Some(5.0), Some(3), Some(2))),
            ["SY(DANGER51)".to_string(), WK.to_string(), sounding("CHBLK")]
        );
        // CATWRK 5 (mast showing) and WATLEV 4 change nothing once VALSOU is known.
        assert_eq!(
            draw(make_wreck(Some(15.0), Some(4), Some(5))),
            ["SY(DANGER52)".to_string(), WK.to_string(), sounding("CHBLK")]
        );
        // Deeper than 20 m the depth is printed grey.
        assert_eq!(
            draw(make_wreck(Some(30.0), Some(3), None)),
            ["SY(DANGER52)".to_string(), WK.to_string(), sounding("CHGRD")]
        );
    }

    /// `valsou < safety_contour` picks DANGER51: a wreck exactly at the
    /// safety contour is DANGER52.
    #[test]
    fn wreck_at_the_safety_contour_is_danger52() {
        let settings = test_contours();
        let first = |v| {
            s52(&wrecks02_instructions(&make_wreck(Some(v), None, None), &settings, CsContext::EMPTY))[0].clone()
        };
        assert_eq!(first(9.9), "SY(DANGER51)");
        assert_eq!(first(10.0), "SY(DANGER52)");
    }

    /// QUASOU 7, "least depth unknown, safe clearance at value shown": the
    /// sounding is a clearance, not a least depth, so UDWHAZ03 is skipped and
    /// WRECKS07 is added beside the danger symbol.
    #[test]
    fn quasou_7_skips_the_isolated_danger_test_and_adds_wrecks07() {
        let mut feature = make_wreck(Some(5.0), Some(3), None);
        feature.attributes.insert("QUASOU",
            AttributeValue::String("7".to_string()),
        );
        let settings = test_contours();
        assert_eq!(
            s52(&wrecks02_instructions(&feature, &settings, &deep_water())),
            [
                "SY(DANGER51)".to_string(),
                WK.to_string(),
                "SY(WRECKS07)".to_string(),
                sounding("CHBLK"),
            ]
        );
    }

    /// Without VALSOU the depth for UDWHAZ03 comes from CATWRK first: a
    /// non-dangerous wreck stands for 20 m of clearance, so it is not an
    /// isolated danger under a 10 m safety contour — but it is under a 25 m
    /// one, in water deeper than that.
    #[test]
    fn non_dangerous_wreck_counts_as_twenty_metres() {
        let wreck = make_wreck(None, Some(3), Some(1));
        let settings = test_contours();
        assert!(!wrecks02_danger(&wreck, &settings, &deep_water()));

        let deep_settings = MarinerSettings {
            safety_contour: 25.0,
            ..test_contours()
        };
        let deeper = CsContext {
            area_drval1: vec![30.0],
            line_drval2: vec![],
            ..Default::default()
        };
        assert!(wrecks02_danger(&wreck, &deep_settings, &deeper));

        // A dangerous wreck (CATWRK 2) counts as 0 m: isolated in deep water.
        let dangerous = make_wreck(None, Some(3), Some(2));
        assert!(wrecks02_danger(&dangerous, &settings, &deep_water()));
    }

    /// "Distributed remains" (CATWRK 3) leaves the depth unknown to
    /// s52cnsy.cpp, and an unknown depth is a danger in any water.
    #[test]
    fn distributed_remains_are_a_danger_anywhere() {
        let mut wreck = make_wreck(None, Some(3), Some(3));
        let draw = |f: &Feature, ctx: &CsContext| s52(&wrecks02_instructions(f, &test_contours(), ctx));
        assert_eq!(draw(&wreck, &deep_water()), ["SY(ISODGR51)"]);
        assert_eq!(draw(&wreck, CsContext::EMPTY), ["SY(ISODGR51)"]);
        wreck.attributes.insert("EXPSOU", AttributeValue::Integer(1));
        assert_eq!(draw(&wreck, &deep_water()), ["SY(WRECKS05)"]);
    }

    /// Continuation A without VALSOU: the pictorial symbol needs both CATWRK
    /// and WATLEV, and follows s52cnsy.cpp's table.
    #[test]
    fn unsounded_wreck_pictorial_symbol_table() {
        let settings = test_contours();
        let draw = |c, w| s52(&wrecks02_instructions(&make_wreck(None, w, c), &settings, CsContext::EMPTY));
        assert_eq!(draw(Some(1), Some(3)), ["SY(WRECKS04)"]);
        assert_eq!(draw(Some(2), Some(3)), ["SY(WRECKS05)"]);
        assert_eq!(draw(Some(4), Some(3)), ["SY(WRECKS01)"]);
        assert_eq!(draw(Some(5), Some(3)), ["SY(WRECKS01)"]);
        assert_eq!(draw(Some(2), Some(1)), ["SY(WRECKS01)"]);
        assert_eq!(draw(Some(2), Some(4)), ["SY(WRECKS01)"]);
        assert_eq!(draw(Some(2), Some(6)), ["SY(WRECKS05)"]);
        // One attribute missing, or both: a wreck all the same. (OpenCPN
        // draws nothing there.)
        assert_eq!(draw(Some(2), None), ["SY(WRECKS05)"]);
        assert_eq!(draw(None, Some(3)), ["SY(WRECKS05)"]);
        assert_eq!(draw(None, None), ["SY(WRECKS05)"]);
        assert_eq!(draw(None, Some(1)), ["SY(WRECKS01)"]);
        assert_eq!(draw(Some(4), None), ["SY(WRECKS01)"]);
    }

    /// Continuation B: an area wreck is outlined by its depth or water
    /// level, filled only when there is no sounding, and marked ISODGR51
    /// when isolated.
    #[test]
    fn area_wreck_outline_and_fill() {
        let settings = test_contours();
        let area = |valsou, watlev, ctx: &CsContext| {
            let mut f = make_wreck(valsou, watlev, None);
            f.feature_type = FeatureType::Area;
            s52(&wrecks02_instructions(&f, &settings, ctx))
        };
        let none = CsContext::EMPTY;
        assert_eq!(area(Some(5.0), None, none), ["LS(DOTT,2,CHBLK)".to_string(), sounding("CHBLK")]);
        assert_eq!(area(Some(25.0), None, none), ["LS(DASH,2,CHBLK)"]);
        assert_eq!(area(None, Some(2), none), ["LS(SOLD,2,CSTLN)", "AC(CHBRN)"]);
        assert_eq!(area(None, Some(4), none), ["LS(DASH,2,CSTLN)", "AC(DEPIT)"]);
        assert_eq!(area(None, None, none), ["LS(DOTT,2,CSTLN)", "AC(DEPVS)"]);
        assert_eq!(
            area(Some(5.0), None, &deep_water()),
            ["LS(DOTT,2,CHBLK)".to_string(), "SY(ISODGR51)".to_string(), sounding("CHBLK")]
        );
    }

    #[test]
    fn low_accuracy_area_wreck_uses_lowacc41() {
        let mut f = make_wreck(Some(5.0), None, None);
        f.feature_type = FeatureType::Area;
        f.attributes.insert("QUAPOS", AttributeValue::Integer(4));
        let instrs = wrecks02_instructions(&f, &test_contours(), CsContext::EMPTY);
        assert_eq!(s52(&instrs)[0], "LC(LOWACC41)");
    }
}
