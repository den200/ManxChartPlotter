//! What the well-known Signal K paths mean, for display.
//!
//! Signal K names a great many paths and a boat sends a handful of them. This
//! table gives the ones a plotter shows a short label and, more importantly, a
//! [`Quantity`] — without which a number cannot be turned into a reading a
//! mariner can act on.
//!
//! An unlisted path is not an error. It gets its last segment as a label and
//! is shown as a bare number, which is still useful; the table only makes the
//! common case read properly.

use super::units::Quantity;

/// A path Manx knows how to present.
pub struct Known {
    pub path: &'static str,
    /// Short enough for a tile on a phone-sized bar.
    pub label: &'static str,
    pub quantity: Quantity,
    /// What it is, in words, for the list it is chosen from.
    pub about: &'static str,
}

macro_rules! known {
    ($($path:literal => $label:literal, $q:ident $about:literal;)*) => {
        pub const KNOWN: &[Known] = &[
            $(Known { path: $path, label: $label, quantity: Quantity::$q, about: $about },)*
        ];
    };
}

known! {
    // The four a helm looks at, and the order they are usually read in.
    "navigation.speedOverGround"        => "SOG",        Speed "speed over the ground";
    "navigation.courseOverGroundTrue"   => "COG",        Angle "course over the ground, true";
    "navigation.headingTrue"            => "HDG",        Angle "heading, true";
    "navigation.headingMagnetic"        => "HDG M",      Angle "heading, magnetic";
    "environment.depth.belowTransducer" => "Depth",      Depth "depth under the sounder";
    "environment.depth.belowKeel"       => "Below keel", Depth "depth under the keel";
    "environment.depth.belowSurface"    => "Depth surf", Depth "depth from the surface";

    // Sailing.
    "environment.wind.speedApparent"    => "AWS",        Speed "wind speed on board";
    "environment.wind.angleApparent"    => "AWA",        RelativeAngle "wind angle on board";
    "environment.wind.speedTrue"        => "TWS",        Speed "true wind speed";
    "environment.wind.angleTrueWater"   => "TWA",        RelativeAngle "true wind angle to the bow";
    "environment.wind.directionTrue"    => "TWD",        Angle "where the true wind comes from";
    "navigation.speedThroughWater"      => "STW",        Speed "speed through the water";
    "navigation.rateOfTurn"             => "ROT",        RateOfTurn "how fast she turns";
    "steering.rudderAngle"              => "Rudder",     RelativeAngle "rudder angle";
    "navigation.attitude.roll"          => "Heel",       RelativeAngle "how far she heels";
    "navigation.attitude.pitch"         => "Pitch",      RelativeAngle "bow up or down";
    "navigation.magneticVariation"      => "Variation",  RelativeAngle "compass variation here";

    // Water and weather.
    "environment.water.temperature"     => "Sea temp",   Temperature "water temperature";
    "environment.outside.temperature"   => "Air temp",   Temperature "air temperature";
    "environment.outside.pressure"      => "Baro",       Pressure "air pressure";
    "environment.outside.humidity"      => "Humidity",   Ratio "air humidity";
    "environment.inside.temperature"    => "Cabin",      Temperature "cabin temperature";

    // Log.
    "navigation.log"                    => "Log",        Distance "miles since the log was new";
    "navigation.trip.log"               => "Trip",       Distance "miles this trip";

    // The boat's own systems, which matter most when they are wrong.
    "electrical.batteries.house.voltage"        => "House V",  Voltage "house battery, volts";
    "electrical.batteries.house.current"        => "House A",  Current "house battery, amps";
    "electrical.batteries.house.capacity.stateOfCharge" => "House %", Ratio "house battery, charge";
    "electrical.batteries.start.voltage"        => "Start V",  Voltage "engine battery, volts";
    "tanks.fuel.0.currentLevel"                 => "Fuel",     Ratio "fuel tank";
    "tanks.freshWater.0.currentLevel"           => "Water",    Ratio "fresh water tank";
    "tanks.blackWater.0.currentLevel"           => "Waste",    Ratio "waste tank";
    "propulsion.port.revolutions"               => "RPM",      Revolutions "engine speed";
    "propulsion.port.coolantTemperature"        => "Coolant",  Temperature "engine coolant temperature";

    // Fix quality — worth a tile when the position looks wrong.
    "navigation.gnss.satellites"                => "Sats",     Count "satellites in use";
    "navigation.gnss.horizontalDilution"        => "HDOP",     Count "how sure the position is: lower is better";
}

/// Not a Signal K path: the tile that draws apparent and true wind on a
/// dial. It lives in the bar's list of paths so that it is saved, ordered
/// and removed like any other tile; the `manx.` prefix is one no server
/// sends.
pub const WIND_ROSE: &str = "manx.windRose";

/// Tiles fed by the route being followed rather than by the boat. Like the
/// wind rose they are `manx.` ids no server sends: id, tile label, and what
/// the settings window says about each.
pub const ROUTE_TILES: &[(&str, &str, &str)] = &[
    ("manx.route.wpDistance", "WP DTW", "distance to the next waypoint"),
    ("manx.route.wpTime", "WP TTG", "time to the next waypoint, at VMG"),
    ("manx.route.wpEta", "WP ETA", "arrival at the next waypoint, at VMG"),
    ("manx.route.destDistance", "Dest DTG", "distance to the end of the route"),
    ("manx.route.destTime", "Dest TTG", "time to the end of the route, at SOG or by the plan"),
    ("manx.route.destEta", "Dest ETA", "arrival at the end of the route, at SOG or by the plan"),
    ("manx.route.planDelta", "vs Plan", "ahead of or behind a weather route's plan"),
];

/// Whether a tile id is one of [`ROUTE_TILES`].
pub fn is_route_tile(id: &str) -> bool {
    ROUTE_TILES.iter().any(|t| t.0 == id)
}

/// A tile id as saved by an older build, brought up to date: the wind rose
/// was saved as `navcore.windRose` before the rename.
pub fn current_tile(path: String) -> String {
    if path == "navcore.windRose" {
        WIND_ROSE.to_string()
    } else {
        path
    }
}

/// The entry for a path, if Manx knows it.
pub fn lookup(path: &str) -> Option<&'static Known> {
    KNOWN.iter().find(|k| k.path == path)
}

/// How to label a path, known or not.
///
/// An unknown path falls back to its last segment, which is nearly always the
/// quantity's own name — `propulsion.starboard.oilPressure` becomes
/// `oilPressure`. Ugly, but honest and immediately recognisable.
pub fn label_for(path: &str) -> &str {
    if path == WIND_ROSE {
        return "Wind rose";
    }
    if let Some(t) = ROUTE_TILES.iter().find(|t| t.0 == path) {
        return t.1;
    }
    match lookup(path) {
        Some(k) => k.label,
        None => path.rsplit('.').next().unwrap_or(path),
    }
}

/// What a tile shows, in words. A path Manx does not know is its own name.
pub fn about(path: &str) -> &str {
    if path == WIND_ROSE {
        return "apparent and true wind, angle and speed";
    }
    if let Some(t) = ROUTE_TILES.iter().find(|t| t.0 == path) {
        return t.2;
    }
    lookup(path).map_or(path, |k| k.about)
}

/// How to present a path's number. Unknown paths are shown as a bare count,
/// because guessing a unit is worse than showing none.
pub fn quantity_for(path: &str) -> Quantity {
    if let Some(k) = lookup(path) {
        return k.quantity;
    }
    // Any engine's speed, whatever the boat calls it (`main`, `starboard`,
    // `0`): Signal K gives them all in Hz.
    if path.starts_with("propulsion.") && path.ends_with(".revolutions") {
        return Quantity::Revolutions;
    }
    Quantity::Count
}

/// What a bar shows before anyone has configured it.
///
/// Depth, speed, course and heading: the four a plotter is expected to answer
/// without being asked. Any that the boat does not send are simply absent, so
/// this is a preference rather than a promise.
pub const DEFAULT_BAR: &[&str] = &[
    "environment.depth.belowTransducer",
    "navigation.speedOverGround",
    "navigation.courseOverGroundTrue",
    "navigation.headingTrue",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_paths_carry_a_label_and_a_quantity() {
        let sog = lookup("navigation.speedOverGround").expect("SOG");
        assert_eq!(sog.label, "SOG");
        assert_eq!(sog.quantity, Quantity::Speed);
        // Apparent wind angle is signed, so it must not be a compass bearing.
        assert_eq!(
            quantity_for("environment.wind.angleApparent"),
            Quantity::RelativeAngle
        );
        assert_eq!(quantity_for("navigation.headingTrue"), Quantity::Angle);
    }

    #[test]
    fn unknown_paths_degrade_to_their_last_segment() {
        assert_eq!(
            label_for("propulsion.starboard.oilPressure"),
            "oilPressure"
        );
        assert_eq!(quantity_for("propulsion.starboard.oilPressure"), Quantity::Count);
        assert_eq!(label_for("odd"), "odd");
    }

    /// The Signal K schema gives every `propulsion.<id>.revolutions` in Hz,
    /// whatever the engine is called.
    #[test]
    fn every_engines_speed_is_revolutions() {
        for path in ["propulsion.port.revolutions", "propulsion.main.revolutions", "propulsion.0.revolutions"] {
            assert_eq!(quantity_for(path), Quantity::Revolutions, "{path}");
        }
    }

    #[test]
    fn the_table_has_no_duplicate_paths() {
        // A duplicate would make lookup order decide the label, silently.
        let mut seen = std::collections::HashSet::new();
        for k in KNOWN {
            assert!(seen.insert(k.path), "duplicate path {}", k.path);
        }
    }

    #[test]
    fn every_default_bar_entry_is_a_known_path() {
        for path in DEFAULT_BAR {
            assert!(lookup(path).is_some(), "{path} is not in the table");
        }
    }

    /// A path filed under the wrong quantity shows a plausible wrong number —
    /// sea temperature as 287, depth in knots — so the table is checked
    /// against what each path's own name says it measures.
    #[test]
    fn every_path_is_filed_under_what_its_name_says() {
        for k in KNOWN {
            let p = k.path.to_ascii_lowercase();
            let expected = if p.contains("temperature") {
                Some(Quantity::Temperature)
            } else if p.starts_with("environment.depth.") {
                Some(Quantity::Depth)
            } else if p.contains("speed") {
                Some(Quantity::Speed)
            } else if p.contains("heading") || p.contains("courseoverground") || p.contains("directiontrue") {
                Some(Quantity::Angle)
            } else if p.contains("angle") || p.contains("attitude") {
                Some(Quantity::RelativeAngle)
            } else if p.contains("currentlevel") || p.contains("stateofcharge") || p.contains("humidity") {
                Some(Quantity::Ratio)
            } else if p.ends_with(".voltage") {
                Some(Quantity::Voltage)
            } else if p.ends_with(".pressure") {
                Some(Quantity::Pressure)
            } else {
                None
            };
            if let Some(q) = expected {
                assert_eq!(k.quantity, q, "{} is filed as {:?}", k.path, k.quantity);
            }
        }
        // The ones the name alone does not settle.
        assert_eq!(quantity_for("navigation.log"), Quantity::Distance);
        assert_eq!(quantity_for("electrical.batteries.house.current"), Quantity::Current);
        assert_eq!(quantity_for("navigation.magneticVariation"), Quantity::RelativeAngle);
    }

    #[test]
    fn manx_tiles_have_their_own_labels_and_old_ids_are_brought_forward() {
        assert_eq!(label_for(WIND_ROSE), "Wind rose");
        assert_eq!(label_for("manx.route.wpEta"), "WP ETA");
        assert!(is_route_tile("manx.route.planDelta"));
        assert!(!is_route_tile(WIND_ROSE));
        assert!(!is_route_tile("navigation.speedOverGround"));
        // A bar saved before the rename keeps its wind rose.
        assert_eq!(current_tile("navcore.windRose".into()), WIND_ROSE);
        assert_eq!(
            current_tile("navigation.headingTrue".into()),
            "navigation.headingTrue"
        );
    }

    #[test]
    fn labels_stay_short_enough_for_a_tile() {
        for k in KNOWN {
            assert!(k.label.len() <= 10, "{} is too long for a tile", k.label);
        }
    }
}
