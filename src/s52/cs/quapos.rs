//! QUAPOS01 - Quality of Position Conditional Symbology Procedure
//!
//! Matches OpenCPN logic:
//! - QUAPOS 2..9 -> LC(LOWACC21)
//! - For COALNE (coastline), if CONRAD=1 -> LS(SOLD,3,CHMGF) + LS(SOLD,1,CSTLN)
//! - Otherwise -> LS(SOLD,1,CSTLN)

use crate::s52::instruction::{LinePattern, RenderInstruction};
use crate::s52::MarinerSettings;
use crate::senc::{Feature, FeatureType, ObjectClass};

/// QUAPNT01: "PA", "PD" or "Rep" beside something whose place is uncertain.
pub(super) fn quapnt01(feature: &Feature) -> Option<RenderInstruction> {
    let name = match feature.attribute_int("QUAPOS")? {
        4 => "QUAPOS01",
        5 => "QUAPOS02",
        7 | 8 => "QUAPOS03",
        // S-52 has a "?" for these, LOWACC03, which OpenCPN's symbols lack.
        2 | 3 | 6 | 9 => "QUAPOS01",
        _ => return None,
    };
    Some(RenderInstruction::Symbol { name: name.to_string(), rotation: None })
}

/// QUAPOS01 - Position accuracy styling per OpenCPN.
pub fn quapos01_instructions(
    feature: &Feature,
    _settings: &MarinerSettings,
) -> Vec<RenderInstruction> {
    if feature.feature_type != FeatureType::Line {
        return quapnt01(feature).into_iter().collect();
    }
    let quapos = feature.attribute_int("QUAPOS").unwrap_or(0);

    if (2..10).contains(&quapos) {
        return vec![RenderInstruction::LineComplex {
            name: "LOWACC21".to_string(),
        }];
    }

    if feature.object_class == ObjectClass::Coastline {
        let conrad = feature.attribute_int("CONRAD").unwrap_or(0);
        if conrad == 1 {
            return vec![
                RenderInstruction::LineStyle {
                    pattern: LinePattern::Solid,
                    width: 3,
                    color: "CHMGF".to_string(),
                },
                RenderInstruction::LineStyle {
                    pattern: LinePattern::Solid,
                    width: 1,
                    color: "CSTLN".to_string(),
                },
            ];
        }
    }

    vec![RenderInstruction::LineStyle {
        pattern: LinePattern::Solid,
        width: 1,
        color: "CSTLN".to_string(),
    }]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::senc::AttributeValue;

    fn make_feature(object_class: ObjectClass, attrs: Vec<(&str, AttributeValue)>) -> Feature {
        let mut attributes = crate::senc::Attributes::new();
        for (k, v) in attrs {
            attributes.insert(k, v);
        }
        Feature {
            type_code: 0,
            object_class,
            feature_type: FeatureType::Line,
            attributes,
            area_geometry: None,
            point_geometry: None,
            line_geometry: None,
            multipoint_geometry: None,
        }
    }

    /// CSQUAPNT01 in s52cnsy.cpp, which OBSTRN04 and WRECKS02 add to what
    /// they draw for a point or an area.
    #[test]
    fn an_uncertain_position_is_written_beside_a_danger() {
        use crate::s52::cs::{execute_cs, CsContext};
        let settings = MarinerSettings::default();
        for (class, procedure) in [
            (ObjectClass::Wreck, "WRECKS02"),
            (ObjectClass::Obstruction, "OBSTRN04"),
            (ObjectClass::UnderwaterRock, "OBSTRN04"),
            (ObjectClass::Other, "QUAPOS01"),
        ] {
            for kind in [FeatureType::Point, FeatureType::Area] {
                for (quality, mark) in [(4, Some("SY(QUAPOS01)")), (5, Some("SY(QUAPOS02)")), (8, Some("SY(QUAPOS03)")), (10, None), (1, None)] {
                    let mut f = make_feature(class, vec![("QUAPOS", AttributeValue::Integer(quality))]);
                    f.feature_type = kind;
                    let drawn = s52(&execute_cs(procedure, &f, &settings, CsContext::EMPTY).unwrap());
                    let marks: Vec<_> = drawn.iter().filter(|i| i.starts_with("SY(QUAPOS")).map(String::as_str).collect();
                    assert_eq!(marks, Vec::from_iter(mark), "{procedure} {kind:?} {quality}: {drawn:?}");
                }
            }
        }
    }

    #[test]
    fn test_low_accuracy_quapos() {
        let feature = make_feature(
            ObjectClass::Coastline,
            vec![("QUAPOS", AttributeValue::Integer(4))],
        );
        let settings = MarinerSettings::default();
        let instructions = quapos01_instructions(&feature, &settings);
        assert_eq!(s52(&instructions), ["LC(LOWACC21)"]);
    }

    fn s52(instrs: &[RenderInstruction]) -> Vec<String> {
        instrs.iter().map(|i| i.to_s52()).collect()
    }

    #[test]
    fn accurate_or_absent_quapos_is_a_plain_coastline() {
        // Only 2..9 is low accuracy; 1 (surveyed), 10 and 11 are not.
        for q in [None, Some(1), Some(10), Some(11)] {
            let attrs = q
                .map(|q| vec![("QUAPOS", AttributeValue::Integer(q))])
                .unwrap_or_default();
            let feature = make_feature(ObjectClass::Coastline, attrs);
            let out = quapos01_instructions(&feature, &MarinerSettings::default());
            assert_eq!(s52(&out), ["LS(SOLD,1,CSTLN)"], "QUAPOS {q:?}");
        }
        for q in [2, 9] {
            let feature =
                make_feature(ObjectClass::Coastline, vec![("QUAPOS", AttributeValue::Integer(q))]);
            let out = quapos01_instructions(&feature, &MarinerSettings::default());
            assert_eq!(s52(&out), ["LC(LOWACC21)"], "QUAPOS {q}");
        }
    }

    #[test]
    fn test_coastline_conrad_emphasis() {
        let feature = make_feature(
            ObjectClass::Coastline,
            vec![("CONRAD", AttributeValue::Integer(1))],
        );
        let settings = MarinerSettings::default();
        let instructions = quapos01_instructions(&feature, &settings);
        // A radar-conspicuous coastline gets a magenta halo under the line.
        assert_eq!(s52(&instructions), ["LS(SOLD,3,CHMGF)", "LS(SOLD,1,CSTLN)"]);
    }

    #[test]
    fn conrad_emphasis_is_for_coastlines_only() {
        let feature = make_feature(
            ObjectClass::ShorelineConstruction,
            vec![("CONRAD", AttributeValue::Integer(1))],
        );
        let out = quapos01_instructions(&feature, &MarinerSettings::default());
        assert_eq!(s52(&out), ["LS(SOLD,1,CSTLN)"]);
    }
}
