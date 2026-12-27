//! What the chart forbids: the hard-obstacle predicate and the safety knobs.
//!
//! This is the spec's §6 rendered as one function per question. Everything is
//! deliberately conservative where the chart is silent: an obstruction with no
//! sounded depth is treated as dangerous, exactly as S-52's own UDWHAZ logic
//! treats it, because "the surveyor didn't say" is not the same as "deep
//! enough".

use crate::senc::{s57_code_to_acronym, Feature};

/// The boat, as the router needs to know it.
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct SafetyConfig {
    pub draft_m: f64,
    /// Under-keel clearance on top of the draft.
    pub ukc_m: f64,
    pub squat_m: f64,
    /// For bridges. `f64::INFINITY` would mean "never fits under anything";
    /// zero means a dinghy.
    pub air_draft_m: f64,
    /// Never closer than this to unsafe water, away from the ends of the
    /// passage. Small on purpose: a dredged channel can be a few tens of
    /// metres wide, and a floor any larger closes it. 0.005 nm (9 m): on
    /// the 10 m fine grid a cell beside a blocked one qualifies, its centre
    /// at least half a cell from the hazard. 0.01 nm shut the channel over
    /// Nibe Bredning, west of Aalborg, once the grid was that fine.
    pub offing_hard_nm: f64,
    /// The offing the route keeps wherever the water allows: closer costs
    /// steeply, so it is given up only where the water is narrower.
    pub offing_min_nm: f64,
    /// Below this distance the route pays a gently rising cost — prefer sea
    /// room when it is free.
    pub offing_soft_nm: f64,
    /// The coarse grid's cell size, over the whole passage (the fine grid,
    /// `fine_res_m`, is held only along the way this one picks). The spec
    /// says match the finest channel to transit.
    /// 20 m: at 60 m Svendborgsund was one or two cells wide and closed, and
    /// at 30 m the dredged channel east of Aalborg — about 100 m, running
    /// diagonally across the grid — came out a one-cell staircase joined
    /// only at its corners, open or shut depending on where the box put the
    /// cell boundaries. Long passages coarsen the grid themselves to fit its
    /// cell budget.
    pub grid_res_m: f64,
    /// The fine grid's cell size, in the corridor a route is finally found
    /// in (see `autoroute::corridor`). 10 m: a 50 m dredged channel keeps
    /// three cells after both its shores are stamped over the cells they
    /// touch.
    pub fine_res_m: f64,
    /// Unsurveyed areas: unsafe by default (decision §10.4).
    pub unsare_navigable: bool,
    /// The LEAST height of the sea above chart datum expected during the
    /// passage, metres. §6.1's `− tide_height(t)`, made static and
    /// conservative: the hazard grid is built once, so it is built for the
    /// worst water the passage can meet. Negative where the forecast puts
    /// the sea below datum ([`allowing_for`](Self::allowing_for)); a
    /// positive value would credit water the tide guarantees.
    pub tide_height_min_m: f64,
    /// Let the route pass under overhead cables and pipes whose height the
    /// chart does not give. Never on its own: only for the one plan where
    /// the skipper asked to see that way.
    pub allow_unknown_overhead: bool,
    /// Go through canals and locks. Off, both are walls.
    pub use_canals: bool,
}

impl Default for SafetyConfig {
    fn default() -> Self {
        Self {
            draft_m: 2.0,
            ukc_m: 0.5,
            squat_m: 0.0,
            air_draft_m: 20.0,
            offing_hard_nm: 0.005,
            offing_min_nm: 0.2,
            offing_soft_nm: 0.5,
            grid_res_m: 20.0,
            fine_res_m: 10.0,
            unsare_navigable: false,
            tide_height_min_m: 0.0,
            allow_unknown_overhead: false,
            use_canals: true,
        }
    }
}

impl SafetyConfig {
    /// The envelope for a boat as the Boat window knows her, zero meaning
    /// "not entered". What is missing is assumed from her length, never less
    /// than the defaults, and said: the second value names each assumption.
    pub fn for_boat(loa_m: f64, draft_m: f64, air_draft_m: f64) -> (Self, Option<String>) {
        let mut s = Self::default();
        let mut assumed = Vec::new();
        if draft_m > 0.0 {
            s.draft_m = draft_m;
        } else {
            s.draft_m = s.draft_m.max(0.2 * loa_m);
            assumed.push(format!("draft {:.1} m", s.draft_m));
        }
        if air_draft_m > 0.0 {
            s.air_draft_m = air_draft_m;
        } else {
            // A tall rig for the length, and the antennas on top of it.
            s.air_draft_m = s.air_draft_m.max(1.6 * loa_m + 1.5);
            assumed.push(format!("mast height {:.0} m above water", s.air_draft_m));
        }
        let note = (!assumed.is_empty())
            .then(|| format!("assumed {} — enter your own under Boat", assumed.join(" and ")));
        (s, note)
    }

    /// The same boat on the lowest and the highest water forecast: less
    /// under her keel, and her mast nearer the bridges. Never the other way.
    pub fn allowing_for(&self, water: &crate::nav::water::Shift) -> Self {
        Self {
            tide_height_min_m: self.tide_height_min_m - water.lower_m,
            air_draft_m: self.air_draft_m + water.higher_m,
            ..*self
        }
    }

    /// The depth that divides water into safe and not: §6.1's
    /// `draft + squat + UKC − tide_height`, with tide entered as the least
    /// height the passage window guarantees.
    pub fn safety_contour_m(&self) -> f64 {
        self.draft_m + self.ukc_m + self.squat_m - self.tide_height_min_m
    }
}

/// How much a feature matters to a route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    /// Never enter.
    Hard,
    /// Enter if you must, at a cost — cautions, exercise areas, restricted
    /// areas short of prohibition.
    Soft,
}

/// WATLEV values that put something at or above the surface a hull meets:
/// partly submerged (1), always dry (2), covers and uncovers (4), awash (5).
/// Always-under-water (3) is dangerous only through its sounding, floating (7)
/// and subject-to-flooding (6) likewise.
fn watlev_dangerous(watlev: Option<i32>) -> bool {
    matches!(watlev, Some(1) | Some(2) | Some(4) | Some(5))
}

/// The codes in one of a feature's list attributes, such as RESTRN.
fn codes(feature: &Feature, attribute: &str) -> Vec<i32> {
    let mut v: Vec<i32> = feature
        .attribute_str(attribute)
        .map(|s| s.split(',').filter_map(|x| x.trim().parse().ok()).collect())
        .unwrap_or_default();
    v.extend(feature.attribute_int(attribute));
    v
}

/// Does the RESTRN list prohibit entry? Value 7 is "entry prohibited".
fn entry_prohibited(feature: &Feature) -> bool {
    codes(feature, "RESTRN").contains(&7)
}

/// Does it restrict passage short of prohibiting it — "entry restricted"
/// (8) or "area to be avoided" (14)? Anchoring, fishing, discharge,
/// reporting and the rest regulate what a boat does there, not whether
/// she may sail through, and a route should not pay for them: NOAA wraps
/// whole bays in right-whale and no-discharge areas.
fn passage_restricted(feature: &Feature) -> bool {
    codes(feature, "RESTRN").iter().any(|r| matches!(r, 8 | 14))
}

/// An opening bridge — opening, swing, lifting, bascule or draw (CATBRG
/// 2, 3, 4, 5, 7).
fn opening_bridge(feature: &Feature) -> bool {
    let opens = |v: i32| matches!(v, 2 | 3 | 4 | 5 | 7);
    feature.attribute_int("CATBRG").is_some_and(opens)
        || feature
            .attribute_str("CATBRG")
            .is_some_and(|s| s.split(',').filter_map(|v| v.trim().parse().ok()).any(opens))
}

/// Headroom kept over the masthead under anything overhead, metres.
const AIR_MARGIN_M: f64 = 0.5;

/// An opening bridge the boat cannot get under closed: a way through, but
/// only through its opening span. The grid carves these open after every
/// chart is stamped — see `build_hazard_grid` — because a bascule opening is
/// typically 30 m wide, a single grid cell, and the fixed spans and piers
/// either side of it are stamped over every cell they touch.
pub fn is_gate(feature: &Feature, safety: &SafetyConfig) -> bool {
    s57_code_to_acronym(feature.type_code) == "BRIDGE"
        && classify(feature, safety) == Some(Severity::Soft)
}

/// Part of a bridge, or of what stands at its feet. A grid cell is wider
/// than an opening, so these reach into cells of the way through it, and
/// make room for it; anything else charted there stays.
pub fn stands_at_a_bridge(feature: &Feature) -> bool {
    matches!(
        s57_code_to_acronym(feature.type_code),
        "BRIDGE" | "PYLONS" | "SLCONS" | "PONTON" | "MORFAC" | "PILPNT" | "DAMCON" | "CAUSWY" | "GATCON"
    )
}

/// A danger that is no smaller to a keel for being smaller than a grid cell.
pub fn is_danger_spot(feature: &Feature) -> bool {
    matches!(
        s57_code_to_acronym(feature.type_code),
        "OBSTRN" | "WRECKS" | "UWTROC" | "CBLOHD" | "PIPOHD" | "CONVYR"
    )
}

/// An area the chart asks care in, whatever the router makes of it.
pub fn asks_care(feature: &Feature) -> bool {
    matches!(s57_code_to_acronym(feature.type_code), "CTNARE" | "MIPARE" | "TSEZNE") || passage_restricted(feature)
}

/// The way ships go in a traffic lane, degrees true.
pub fn lane_direction(feature: &Feature) -> Option<f64> {
    (s57_code_to_acronym(feature.type_code) == "TSSLPT").then(|| feature.attribute_float("ORIENT")).flatten()
}

/// The height the chart gives an overhead cable, pipe or conveyor. A power
/// line gives a *safe* clearance (VERCSA), which allows for the arc and is
/// the one to respect; without it, the physical clearance.
fn overhead_clearance(feature: &Feature) -> Option<f64> {
    feature
        .attribute_float("VERCSA")
        .or_else(|| feature.attribute_float("VERCLR"))
}

/// An overhead cable, pipe or conveyor the chart gives no height for.
pub fn is_unknown_overhead(feature: &Feature) -> bool {
    matches!(s57_code_to_acronym(feature.type_code), "CBLOHD" | "PIPOHD" | "CONVYR")
        && overhead_clearance(feature).is_none()
}

/// A lock gate (CATGAT 4), or the caisson that shuts a lock or dock (3).
pub fn is_lock_gate(feature: &Feature) -> bool {
    s57_code_to_acronym(feature.type_code) == "GATCON"
        && codes(feature, "CATGAT").iter().any(|c| matches!(c, 3 | 4))
}

/// A canal boats use: CANALS, unless it is for drainage or irrigation
/// (CATCAN 2, 3), or a sea area named as one (SEAARE, CATSEA 51).
pub fn is_canal(feature: &Feature) -> bool {
    match s57_code_to_acronym(feature.type_code) {
        "CANALS" => !codes(feature, "CATCAN").iter().any(|c| matches!(c, 2 | 3)),
        "SEAARE" => codes(feature, "CATSEA").contains(&51),
        _ => false,
    }
}

/// Classify one feature against the boat. `None` means the router does not
/// care about it at all.
///
/// The table is the spec's §6.2/§6.3, with the conservative readings written
/// down: a WRECKS or OBSTRN with neither a sounding nor a depth-clearing
/// WATLEV is dangerous; a sounded value clears it only when it clears the
/// safety contour.
///
/// Whatever the object, a restriction on it (RESTRN) counts: the entry
/// prohibited to a firing range or a wind farm is as closed as any
/// restricted area.
pub fn classify(feature: &Feature, safety: &SafetyConfig) -> Option<Severity> {
    match classify_object(feature, safety) {
        Some(Severity::Hard) => Some(Severity::Hard),
        _ if entry_prohibited(feature) => Some(Severity::Hard),
        None if passage_restricted(feature) => Some(Severity::Soft),
        found => found,
    }
}

/// [`classify`] by what the object is, leaving out its RESTRN.
fn classify_object(feature: &Feature, safety: &SafetyConfig) -> Option<Severity> {
    let contour = safety.safety_contour_m();
    let acronym = s57_code_to_acronym(feature.type_code);
    let valsou = feature.attribute_float("VALSOU");
    let shallow_or_unknown =
        |v: Option<f64>| v.map(|d| d < contour).unwrap_or(true);

    match acronym {
        "LNDARE" | "LNDRGN" => Some(Severity::Hard),
        "DEPARE" | "DRGARE" => {
            let drval1 = feature.drval1().unwrap_or(-1.0);
            (drval1 < contour).then_some(Severity::Hard)
        }
        "WRECKS" => {
            let catwrk = feature.attribute_int("CATWRK");
            let dangerous_class = matches!(catwrk, Some(2) | Some(4) | Some(5));
            let cleared = valsou.map(|d| d >= contour).unwrap_or(false)
                && !dangerous_class;
            (!cleared).then_some(Severity::Hard)
        }
        "OBSTRN" | "UWTROC" => {
            let dangerous =
                watlev_dangerous(feature.attribute_int("WATLEV")) || shallow_or_unknown(valsou);
            dangerous.then_some(Severity::Hard)
        }
        // Fixed structures a hull meets.
        "PONTON" | "DAMCON" | "SLCONS" | "FLODOC" | "HULKES" | "DYKCON" | "CAUSWY" | "GATCON" => {
            Some(Severity::Hard)
        }
        // And those that stand or float in open water: bridge and power-line
        // pylons, piles, dolphins, platforms, booms and log ponds.
        "PYLONS" | "PILPNT" | "OFSPLF" | "OILBAR" | "LOGPON" => Some(Severity::Hard),
        // A mooring buoy (CATMOR 7) is a thing to steer round, not a wall.
        "MORFAC" => Some(match codes(feature, "CATMOR").contains(&7) {
            true => Severity::Soft,
            false => Severity::Hard,
        }),
        // Beacons stand on the sea bed at the edge of the channel they mark.
        // A wall there would shut the narrow ones, so: gone round.
        "BCNCAR" | "BCNISD" | "BCNLAT" | "BCNSAW" | "BCNSPP" => Some(Severity::Soft),
        // Stakes, traps, weirs and tunny nets: gone round where there is room.
        "FSHFAC" => Some(Severity::Soft),
        // Windmills and wind turbines (CATLMK 18, 19), which stand in the sea
        // as well as on land.
        "LNDMRK" => codes(feature, "CATLMK")
            .iter()
            .any(|c| matches!(c, 18 | 19))
            .then_some(Severity::Hard),
        "UNSARE" => (!safety.unsare_navigable).then_some(Severity::Hard),
        "MARCUL" => Some(Severity::Hard),
        "CANALS" | "SEAARE" => (!safety.use_canals && is_canal(feature)).then_some(Severity::Hard),
        // Military practice: firing, exercises — worth going round.
        "MIPARE" => Some(Severity::Soft),
        // A caution area is a note on the chart ("mandatory reporting",
        // "see the Coast Pilot"), shown to the skipper, not a cost.
        "CTNARE" => None,
        // A separation zone may be crossed, though not sailed along (COLREG
        // rule 10(e): "a vessel other than a crossing vessel … shall not
        // normally enter a separation zone"). A wall here shut the Channel:
        // the Dover Strait's zone runs from end to end of the scheme.
        "TSEZNE" => Some(Severity::Soft),
        "BRIDGE" => {
            // Fixed clearance, or the clearance of an opening bridge when
            // closed — either lets the mast under without anyone's help.
            let clearance = feature
                .attribute_float("VERCLR")
                .or_else(|| feature.attribute_float("VERCCL"));
            let fits = clearance.is_some_and(|c| safety.air_draft_m + AIR_MARGIN_M <= c);
            // A lifting bridge only rises so far: its clearance when open
            // (VERCOP) is a limit like any other.
            let fits_open = feature
                .attribute_float("VERCOP")
                .is_none_or(|c| safety.air_draft_m + AIR_MARGIN_M <= c);
            if fits {
                None
            } else if opening_bridge(feature) && fits_open {
                // It opens: passable, at a cost, because it opens on its own
                // schedule. The Limfjord and a dozen Danish sounds are only
                // reachable through one.
                Some(Severity::Soft)
            } else {
                Some(Severity::Hard)
            }
        }
        // Overhead cables, pipes and conveyors: what goes for a fixed bridge
        // goes for these. No height stated: do not sail under it, unless the
        // skipper asked for that way.
        "CBLOHD" | "PIPOHD" | "CONVYR" => match overhead_clearance(feature) {
            Some(c) => (safety.air_draft_m + AIR_MARGIN_M > c).then_some(Severity::Hard),
            None if safety.allow_unknown_overhead => Some(Severity::Soft),
            None => Some(Severity::Hard),
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::senc::{AttributeValue, Attributes, FeatureType, ObjectClass};

    fn feature(acronym: &str, attrs: &[(&str, AttributeValue)]) -> Feature {
        let type_code = crate::senc::s57_acronym_to_code(acronym)
            .unwrap_or_else(|| panic!("unknown acronym {acronym}"));
        let mut attributes = Attributes::new();
        for (k, v) in attrs {
            attributes.insert(k, v.clone());
        }
        Feature {
            type_code,
            object_class: ObjectClass::Other,
            feature_type: FeatureType::Area,
            attributes,
            area_geometry: None,
            point_geometry: None,
            line_geometry: None,
            multipoint_geometry: None,
        }
    }

    fn cfg() -> SafetyConfig {
        SafetyConfig::default() // contour 2.5 m
    }

    /// Numbers entered are used as they are and nothing is said; missing ones
    /// are never assumed smaller than the defaults, grow with the boat, and
    /// are named.
    #[test]
    fn a_boats_missing_numbers_are_assumed_large_and_said() {
        let (s, note) = SafetyConfig::for_boat(10.0, 1.4, 14.5);
        assert_eq!((s.draft_m, s.air_draft_m, note), (1.4, 14.5, None));

        let (s, note) = SafetyConfig::for_boat(0.0, 0.0, 0.0);
        let d = SafetyConfig::default();
        assert_eq!((s.draft_m, s.air_draft_m), (d.draft_m, d.air_draft_m));
        let note = note.unwrap();
        assert!(note.contains("draft 2.0 m") && note.contains("mast height 20 m"), "{note}");

        let (s, note) = SafetyConfig::for_boat(15.0, 2.2, 0.0);
        assert_eq!(s.draft_m, 2.2);
        assert!((s.air_draft_m - 25.5).abs() < 1e-9);
        assert!(!note.unwrap().contains("draft 2.2"));
        assert!((SafetyConfig::for_boat(15.0, 0.0, 20.0).0.draft_m - 3.0).abs() < 1e-9);
    }

    #[test]
    fn guaranteed_tide_buys_back_charted_shallows() {
        // 2.5 m boat, 2.0 m charted depth: blocked at datum…
        let shallow = feature("DEPARE", &[("DRVAL1", AttributeValue::Float(2.0))]);
        assert_eq!(classify(&shallow, &cfg()), Some(Severity::Hard));
        // …but with a guaranteed metre of tide the same area carries her.
        let mut with_tide = cfg();
        with_tide.tide_height_min_m = 1.0;
        assert_eq!(classify(&shallow, &with_tide), None);
        assert!((with_tide.safety_contour_m() - 1.5).abs() < 1e-9);
    }

    /// 0.6 m less water than charted closes 3 m to a boat that needs 2.5,
    /// and 0.8 m more closes a bridge that leaves her 0.7 to spare.
    #[test]
    fn low_water_closes_shallows_and_high_water_closes_bridges() {
        let here = (crate::geo::LatLon::new(56.0, 11.0), 0);
        let water = crate::nav::water::Shift { lower_m: 0.6, lowest_at: here, higher_m: 0.8, highest_at: here };
        let area = feature("DEPARE", &[("DRVAL1", AttributeValue::Float(3.0))]);
        let bridge = feature("BRIDGE", &[("VERCLR", AttributeValue::Float(21.2))]);
        let now = cfg().allowing_for(&water);
        for f in [&area, &bridge] {
            assert_eq!(classify(f, &cfg()), None);
            assert_eq!(classify(f, &now), Some(Severity::Hard));
        }
    }

    /// RESTRN is an attribute of many classes in the S-57 catalogue, not of
    /// restricted areas alone: 7 is "entry prohibited", 8 "entry restricted",
    /// 14 "area to be avoided", 1 "anchoring prohibited".
    #[test]
    fn a_restriction_counts_on_whatever_it_is_charted() {
        let area = |what: &str, restrn: &str| {
            classify(&feature(what, &[("RESTRN", AttributeValue::String(restrn.into()))]), &cfg())
        };
        for what in ["RESARE", "MIPARE", "CTNARE", "DMPGRD", "OSPARE", "PRCARE"] {
            assert_eq!(area(what, "1,7"), Some(Severity::Hard), "{what}");
            assert_eq!(area(what, "14"), Some(Severity::Soft), "{what}");
        }
        assert_eq!(area("CTNARE", "1"), None);
    }

    #[test]
    fn beacons_are_steered_round() {
        for what in ["BCNCAR", "BCNISD", "BCNLAT", "BCNSAW", "BCNSPP"] {
            assert_eq!(classify(&feature(what, &[]), &cfg()), Some(Severity::Soft), "{what}");
        }
    }

    /// Every term of the contour counts: squat and under-keel clearance
    /// deepen it just as draft does.
    #[test]
    fn squat_and_clearance_deepen_the_safety_contour() {
        let area = feature("DEPARE", &[("DRVAL1", AttributeValue::Float(2.7))]);
        assert_eq!(classify(&area, &cfg()), None, "2.7 m clears a 2.5 m contour");
        let mut squatting = cfg();
        squatting.squat_m = 0.3;
        assert!((squatting.safety_contour_m() - 2.8).abs() < 1e-9);
        assert_eq!(classify(&area, &squatting), Some(Severity::Hard));
        let mut careful = cfg();
        careful.ukc_m = 1.0;
        assert_eq!(classify(&area, &careful), Some(Severity::Hard));
    }

    #[test]
    fn land_is_always_hard_and_deep_water_is_free() {
        assert_eq!(classify(&feature("LNDARE", &[]), &cfg()), Some(Severity::Hard));
        let deep = feature("DEPARE", &[("DRVAL1", AttributeValue::Float(10.0))]);
        assert_eq!(classify(&deep, &cfg()), None);
        let shallow = feature("DEPARE", &[("DRVAL1", AttributeValue::Float(2.0))]);
        assert_eq!(classify(&shallow, &cfg()), Some(Severity::Hard));
        // Exactly at the contour is safe: DRVAL1 is the shallow bound of the
        // area, so equal means "at least this deep".
        let at = feature("DEPARE", &[("DRVAL1", AttributeValue::Float(2.5))]);
        assert_eq!(classify(&at, &cfg()), None);
    }

    #[test]
    fn silence_is_dangerous_for_wrecks_and_obstructions() {
        // No sounding, no category: dangerous.
        assert_eq!(classify(&feature("WRECKS", &[]), &cfg()), Some(Severity::Hard));
        assert_eq!(classify(&feature("OBSTRN", &[]), &cfg()), Some(Severity::Hard));
        assert_eq!(classify(&feature("UWTROC", &[]), &cfg()), Some(Severity::Hard));

        // A sounded wreck deeper than the contour, not flagged dangerous:
        // clear.
        let cleared = feature(
            "WRECKS",
            &[("VALSOU", AttributeValue::Float(12.0)), ("CATWRK", AttributeValue::Integer(1))],
        );
        assert_eq!(classify(&cleared, &cfg()), None);

        // Sounded deep but a mast shows: still hard.
        let mast = feature(
            "WRECKS",
            &[("VALSOU", AttributeValue::Float(12.0)), ("CATWRK", AttributeValue::Integer(4))],
        );
        assert_eq!(classify(&mast, &cfg()), Some(Severity::Hard));

        // A sounded wreck shallower than the contour: hard, whatever its
        // category says.
        let shoal_wreck = feature(
            "WRECKS",
            &[("VALSOU", AttributeValue::Float(1.5)), ("CATWRK", AttributeValue::Integer(1))],
        );
        assert_eq!(classify(&shoal_wreck, &cfg()), Some(Severity::Hard));
        // An obstruction always under water but sounded shallow: hard.
        let shoal_obs = feature(
            "OBSTRN",
            &[("VALSOU", AttributeValue::Float(1.5)), ("WATLEV", AttributeValue::Integer(3))],
        );
        assert_eq!(classify(&shoal_obs, &cfg()), Some(Severity::Hard));

        // An obstruction always under water and sounded deep: clear.
        let deep_obs = feature(
            "OBSTRN",
            &[("VALSOU", AttributeValue::Float(8.0)), ("WATLEV", AttributeValue::Integer(3))],
        );
        assert_eq!(classify(&deep_obs, &cfg()), None);
        // Awash is hard whatever the sounding says.
        let awash = feature(
            "OBSTRN",
            &[("VALSOU", AttributeValue::Float(8.0)), ("WATLEV", AttributeValue::Integer(5))],
        );
        assert_eq!(classify(&awash, &cfg()), Some(Severity::Hard));
    }

    #[test]
    fn restricted_areas_split_on_entry_prohibited() {
        let prohibited = feature("RESARE", &[("RESTRN", AttributeValue::String("7".into()))]);
        assert_eq!(classify(&prohibited, &cfg()), Some(Severity::Hard));
        let listed = feature("RESARE", &[("RESTRN", AttributeValue::String("1,7,8".into()))]);
        assert_eq!(classify(&listed, &cfg()), Some(Severity::Hard));
        // Anchoring banned, discharge banned: rules for being there, not
        // for passing through.
        let anchoring_banned = feature("RESARE", &[("RESTRN", AttributeValue::String("1".into()))]);
        assert_eq!(classify(&anchoring_banned, &cfg()), None);
        let no_discharge = feature("RESARE", &[("RESTRN", AttributeValue::String("16".into()))]);
        assert_eq!(classify(&no_discharge, &cfg()), None);
        let avoid = feature("RESARE", &[("RESTRN", AttributeValue::String("14".into()))]);
        assert_eq!(classify(&avoid, &cfg()), Some(Severity::Soft));
        assert_eq!(classify(&feature("CTNARE", &[]), &cfg()), None);
        assert_eq!(classify(&feature("MIPARE", &[]), &cfg()), Some(Severity::Soft));
        assert_eq!(classify(&feature("MARCUL", &[]), &cfg()), Some(Severity::Hard));
    }

    /// Spec §6.2 lists GATCON with the hard structures: a lock or sluice
    /// gate drawn over deep dredged water is still a gate.
    #[test]
    fn a_gate_is_a_hard_structure() {
        assert_eq!(classify(&feature("GATCON", &[]), &cfg()), Some(Severity::Hard));
    }

    /// S-57 attribute codes: CATGAT 3 caisson, 4 lock gate; CATCAN 2
    /// drainage, 3 irrigation; CATSEA 51 canal, 53 river.
    #[test]
    fn canals_are_walls_only_when_the_skipper_turns_them_off() {
        let off = SafetyConfig { use_canals: false, ..cfg() };
        let int = |a: &'static str, v| [(a, AttributeValue::Integer(v))];
        for (f, canal) in [
            (feature("CANALS", &[]), true),
            (feature("CANALS", &int("CATCAN", 1)), true),
            (feature("CANALS", &int("CATCAN", 2)), false),
            (feature("CANALS", &int("CATCAN", 3)), false),
            (feature("SEAARE", &int("CATSEA", 51)), true),
            (feature("SEAARE", &int("CATSEA", 53)), false),
            (feature("SEAARE", &[]), false),
        ] {
            assert_eq!(is_canal(&f), canal, "{:?}", f.attributes);
            assert_eq!(classify(&f, &cfg()), None);
            assert_eq!(classify(&f, &off), canal.then_some(Severity::Hard));
        }
        for (cat, lock) in [(1, false), (2, false), (3, true), (4, true), (5, false), (6, false)] {
            assert_eq!(is_lock_gate(&feature("GATCON", &int("CATGAT", cat))), lock, "CATGAT {cat}");
        }
        assert!(!is_lock_gate(&feature("GATCON", &[])));
    }

    /// Spec §6.4's air-draft rule, for what else hangs over the water. A
    /// 20 m mast with half a metre kept over it needs 20.5 m.
    #[test]
    fn overhead_cables_pipes_and_conveyors_gate_on_air_draft() {
        for class in ["CBLOHD", "PIPOHD", "CONVYR"] {
            let low = feature(class, &[("VERCLR", AttributeValue::Float(15.0))]);
            assert_eq!(classify(&low, &cfg()), Some(Severity::Hard), "{class} at 15 m");
            let high = feature(class, &[("VERCLR", AttributeValue::Float(20.5))]);
            assert_eq!(classify(&high, &cfg()), None, "{class} at 20.5 m");
            assert_eq!(classify(&feature(class, &[]), &cfg()), Some(Severity::Hard), "{class}, no clearance");
        }
        // A power line's safe clearance is lower than its physical one, and
        // is the one that counts.
        let live = feature(
            "CBLOHD",
            &[("VERCLR", AttributeValue::Float(24.0)), ("VERCSA", AttributeValue::Float(19.0))],
        );
        assert_eq!(classify(&live, &cfg()), Some(Severity::Hard));
    }

    /// A lifting bridge that rises to 18 m does not pass a 20 m mast open
    /// or closed; one that rises to 30 m is a gate.
    #[test]
    fn a_lifting_bridge_is_limited_by_its_open_clearance() {
        let lift = |open: f64| {
            feature(
                "BRIDGE",
                &[
                    ("CATBRG", AttributeValue::Integer(4)),
                    ("VERCCL", AttributeValue::Float(5.0)),
                    ("VERCOP", AttributeValue::Float(open)),
                ],
            )
        };
        assert_eq!(classify(&lift(18.0), &cfg()), Some(Severity::Hard));
        assert!(!is_gate(&lift(18.0), &cfg()));
        assert_eq!(classify(&lift(30.0), &cfg()), Some(Severity::Soft));
        assert!(is_gate(&lift(30.0), &cfg()));
    }

    #[test]
    fn bridges_gate_on_air_draft_and_unsare_on_the_decision() {
        let low = feature("BRIDGE", &[("VERCLR", AttributeValue::Float(18.0))]);
        assert_eq!(classify(&low, &cfg()), Some(Severity::Hard), "20 m mast, 18 m bridge");
        let high = feature("BRIDGE", &[("VERCLR", AttributeValue::Float(35.0))]);
        assert_eq!(classify(&high, &cfg()), None);
        // Half a metre of headroom is kept over the masthead: 20.3 m does not
        // pass a 20 m mast, 20.5 m does.
        let tight = feature("BRIDGE", &[("VERCLR", AttributeValue::Float(20.3))]);
        assert_eq!(classify(&tight, &cfg()), Some(Severity::Hard));
        let enough = feature("BRIDGE", &[("VERCLR", AttributeValue::Float(20.5))]);
        assert_eq!(classify(&enough, &cfg()), None);
        // An opening bridge whose closed clearance clears the mast needs no
        // opening, so it is no gate.
        let high_bascule = feature(
            "BRIDGE",
            &[("CATBRG", AttributeValue::Integer(5)), ("VERCCL", AttributeValue::Float(25.0))],
        );
        assert_eq!(classify(&high_bascule, &cfg()), None);
        assert!(!is_gate(&high_bascule, &cfg()));
        // No clearance stated: do not sail under it.
        assert_eq!(classify(&feature("BRIDGE", &[]), &cfg()), Some(Severity::Hard));
        // Unless it opens: then it is a wait, not a wall.
        let bascule = feature("BRIDGE", &[("CATBRG", AttributeValue::Integer(5))]);
        assert_eq!(classify(&bascule, &cfg()), Some(Severity::Soft));
        let listed = feature("BRIDGE", &[("CATBRG", AttributeValue::String("1,3".into()))]);
        assert_eq!(classify(&listed, &cfg()), Some(Severity::Soft));
        // Only the opening span is a gate; fixed spans and high bridges are not.
        assert!(is_gate(&bascule, &cfg()));
        assert!(!is_gate(&low, &cfg()));
        assert!(!is_gate(&high, &cfg()));

        assert_eq!(classify(&feature("UNSARE", &[]), &cfg()), Some(Severity::Hard));
        let mut relaxed = cfg();
        relaxed.unsare_navigable = true;
        assert_eq!(classify(&feature("UNSARE", &[]), &relaxed), None);
    }

    /// S-57 Appendix A: PYLONS, PILPNT, MORFAC, OFSPLF, OILBAR and LOGPON are
    /// solid; CATMOR 7 is a mooring buoy; CATLMK 18 is a windmill, 19 a
    /// windmotor and 17 a tower.
    #[test]
    fn what_stands_in_the_water_is_gone_round() {
        let int = AttributeValue::Integer;
        let of = |acronym: &str, attrs: &[(&str, AttributeValue)]| classify(&feature(acronym, attrs), &cfg());
        for solid in ["PYLONS", "PILPNT", "MORFAC", "OFSPLF", "OILBAR", "LOGPON"] {
            assert_eq!(of(solid, &[]), Some(Severity::Hard), "{solid}");
        }
        assert_eq!(of("MORFAC", &[("CATMOR", int(1))]), Some(Severity::Hard));
        assert_eq!(of("MORFAC", &[("CATMOR", int(7))]), Some(Severity::Soft));
        assert_eq!(of("FSHFAC", &[]), Some(Severity::Soft));
        assert_eq!(of("LNDMRK", &[("CATLMK", int(19))]), Some(Severity::Hard));
        assert_eq!(of("LNDMRK", &[("CATLMK", AttributeValue::String("17,19".into()))]), Some(Severity::Hard));
        assert_eq!(of("LNDMRK", &[("CATLMK", int(17))]), None);
    }

    /// A cable of unknown height opens only when asked for, and then never one
    /// whose height is known and too low.
    #[test]
    fn a_cable_of_unknown_height_opens_only_when_asked() {
        let asked = SafetyConfig { allow_unknown_overhead: true, ..cfg() };
        for class in ["CBLOHD", "PIPOHD", "CONVYR"] {
            let unknown = feature(class, &[]);
            assert!(is_unknown_overhead(&unknown));
            assert_eq!(classify(&unknown, &cfg()), Some(Severity::Hard));
            assert_eq!(classify(&unknown, &asked), Some(Severity::Soft));
            let low = feature(class, &[("VERCLR", AttributeValue::Float(15.0))]);
            assert!(!is_unknown_overhead(&low));
            assert_eq!(classify(&low, &asked), Some(Severity::Hard));
        }
        assert_eq!(classify(&feature("BRIDGE", &[]), &asked), Some(Severity::Hard));
    }

    /// COLREG rule 10(e) lets a crossing vessel through a separation zone.
    #[test]
    fn a_separation_zone_can_be_crossed() {
        assert_eq!(classify(&feature("TSEZNE", &[]), &cfg()), Some(Severity::Soft));
    }

    #[test]
    fn the_ordinary_sea_is_not_an_obstacle() {
        for a in ["SEAARE", "COALNE", "LIGHTS", "BOYLAT", "FAIRWY", "M_COVR", "M_NSYS"] {
            assert_eq!(classify(&feature(a, &[]), &cfg()), None, "{a}");
        }
    }
}
