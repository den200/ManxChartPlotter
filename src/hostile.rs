//! Every reader of something from outside, given damaged input.
//!
//! A chart file cut off by a full stick, a forecast garbled by a poor
//! connection, a logbook from before the power went: the answer may be an
//! error or part of the contents, never a crash, a hang or all the memory
//! in the machine. The damage is random but seeded, so a failure repeats.

use std::path::Path;
use std::time::{Duration, Instant};

/// A small seeded generator (xorshift64*).
struct Dice(u64);

impl Dice {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

/// `good` with one to four things wrong with it.
fn damaged(good: &[u8], dice: &mut Dice) -> Vec<u8> {
    let mut b = good.to_vec();
    for _ in 0..1 + dice.below(4) {
        if b.is_empty() {
            break;
        }
        let at = dice.below(b.len());
        match dice.below(8) {
            0 => b.truncate(at),
            1 => b[at] ^= 1 << dice.below(8),
            2 => b[at] = dice.next() as u8,
            // A length or a count that is far too large, or nothing.
            3 | 4 => {
                let v = [0xff, 0x7f, 0x00, 0x80][dice.below(4)];
                let n = [1, 2, 4, 8][dice.below(4)];
                b.iter_mut().skip(at).take(n).for_each(|x| *x = v);
            }
            5 => {
                let end = (at + 1 + dice.below(64)).min(b.len());
                b.drain(at..end);
            }
            6 => {
                let end = (at + 1 + dice.below(64)).min(b.len());
                let piece = b[at..end].to_vec();
                let to = dice.below(b.len());
                b.splice(to..to, piece);
            }
            // Text formats: another number where one stood.
            _ => {
                let odd: &[&[u8]] =
                    &[b"-1", b"1e308", b"-1e308", b"null", b"NaN", b"99999999999999999999", b"\"\"", b"[]", b"{}"];
                let start = (0..=at).rev().find(|&i| !b[i].is_ascii_digit()).map_or(0, |i| i + 1);
                let end = (at..b.len()).find(|&i| !b[i].is_ascii_digit()).unwrap_or(b.len());
                if start < end {
                    b.splice(start..end, odd[dice.below(odd.len())].iter().copied());
                }
            }
        }
    }
    b
}

/// Give `read` a number of damaged copies of `good`, naming the one that
/// makes it panic or take unreasonably long.
fn batter(what: &str, good: &[u8], cases: u64, read: impl Fn(Vec<u8>)) {
    read(good.to_vec());
    let mut bad = Vec::new();
    for seed in 0..cases {
        let input = damaged(good, &mut Dice::new(seed + 1));
        let start = Instant::now();
        if let Err(e) = crate::guard::caught(what, || read(input)) {
            bad.push(format!("seed {seed}: {e}"));
        }
        if start.elapsed() > Duration::from_secs(20) {
            bad.push(format!("seed {seed}: took {:?}", start.elapsed()));
        }
    }
    bad.sort_by_key(|b| b.split(": ").skip(1).collect::<String>());
    bad.dedup_by_key(|b| b.split(": ").skip(1).collect::<String>());
    assert!(bad.is_empty(), "{what}:\n{}", bad.join("\n"));
}

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)).unwrap()
}

/// How many damaged copies; `scale` for the hand-run search.
fn cases(quick: u64) -> u64 {
    quick * SCALE.load(std::sync::atomic::Ordering::Relaxed)
}
static SCALE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// All that Manx does with a chart once it has been read.
fn use_chart(chart: crate::senc::ChartData, info: &crate::senc::ChartInfo) {
    use crate::nav::autoroute;
    use crate::tiles::builder::{CachedChart, TileBuilder};
    use std::sync::{Arc, Mutex, OnceLock};
    static ENGINE: OnceLock<crate::s52::S52Engine> = OnceLock::new();
    let engine = ENGINE.get_or_init(|| crate::s52::S52Engine::load("assets/s52/chartsymbols.xml").unwrap());

    let (x, y) = crate::tiles::latlon_to_mercator(info.ref_lat, info.ref_lon);
    crate::pick::pick_at(&chart, info, [x, y], 200.0);
    crate::nav::places::names_on(&chart, info);
    let from = crate::geo::LatLon::new(info.ref_lat, info.ref_lon);
    let to = crate::geo::LatLon::new(info.ref_lat + 0.02, info.ref_lon + 0.02);
    let source = autoroute::ChartSource { data: &chart, info };
    // Planning takes far longer than the rest: one chart in sixteen.
    static TURN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    if TURN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % 16 == 0 {
        let _ = autoroute::plan(&[source], from, to, &autoroute::hazards::SafetyConfig::default());
    }

    // By the S-101 rules too, where the IHO's files are at hand.
    if crate::iho::available() {
        let _ = crate::iho::draw(&chart, engine, None);
    }

    let mut catalog = crate::senc::ChartCatalog::new();
    catalog.charts.push(info.clone());
    let held = Arc::new(Mutex::new(Some(CachedChart { chart: Arc::new(chart), senc_bytes: 1 })));
    let cache = Mutex::new([(info.id, held)].into_iter().collect());
    let coverage = Mutex::new(Default::default());
    let keys = crate::decrypt::KeyStore::new();
    let folder = tempfile::tempdir().unwrap();
    let decryptor = Mutex::new(crate::cache::CachedDecryptor::s57_only_in(folder.path().into()));
    let builder = TileBuilder::with_cache(&catalog, &keys, &decryptor, &cache, &coverage).with_s52_engine(engine);
    let _ = builder.build_cpu(crate::tiles::TileId::from_mercator(x, y, 13));
}

fn use_senc(senc: Vec<u8>) {
    let info = crate::senc::SencReader::parse_header_only(&senc)
        .ok()
        .and_then(|h| crate::senc::ChartInfo::from_header(h, "x.oesu".into()));
    if let (Ok(chart), Some(info)) = (crate::senc::ChartData::parse(senc), info) {
        use_chart(chart, &info);
    }
}

fn s57_cell() {
    let good = fixture("s57/US4MA1BD.000");
    batter("an S-57 cell", &good, cases(100), |b| {
        if let Ok(cell) = crate::s57::cell::Cell::parse_base(&b) {
            use_senc(crate::s57::senc_encode::encode(&cell));
        }
    });
}

fn s57_update() {
    let base = fixture("s57/US4MA1BD.000");
    let good = fixture("s57/US4MA1BD.001");
    batter("an S-57 update", &good, cases(40), |b| {
        let mut cell = crate::s57::cell::Cell::parse_base(&base).unwrap();
        // An update that fails must leave a cell that can still be used.
        let _ = cell.apply_update(&b);
        use_senc(crate::s57::senc_encode::encode(&cell));
    });
}

fn senc() {
    let cell = crate::s57::cell::Cell::parse_base(&fixture("s57/US4MA1BD.000")).unwrap();
    batter("a SENC", &crate::s57::senc_encode::encode(&cell), cases(80), use_senc);
}

fn forecasts() {
    use crate::nav::{currents::CurrentForecast, ensemble::Ensemble, grib, pointfx};
    let text = |b: Vec<u8>| String::from_utf8_lossy(&b).into_owned();
    let (_, wind) = grib::tests::step_file();
    batter("a wind GRIB", &wind, cases(400), |b| {
        let (mut f, _) = grib::tests::step_file();
        if f.absorb(&b).is_ok() {
            for t in f.steps().to_vec() {
                f.sample(56.1, 10.1, t);
                f.gust_kt(56.1, 10.1, t + 1);
            }
        }
    });
    let (_, waves) = grib::tests::wave_file();
    batter("a wave GRIB", &waves, cases(400), |b| {
        let (mut f, _) = grib::tests::wave_file();
        let _ = f.absorb(&b);
    });
    for good in [pointfx::tests::air_json(), pointfx::tests::models_json()] {
        batter("a point forecast", good.as_bytes(), cases(300), |b| {
            if let Ok(f) = pointfx::PointForecast::from_air_json(&text(b), 55.0, 12.0, 0) {
                for t in [0, 1_000_000_000, 1_003_600_000] {
                    f.at(t);
                }
                f.tide_extremes();
                f.tide_range();
                f.span();
            }
        });
    }
    let sea = br#"{"hourly":{"time":[1000000,1003600,1007200],"wave_height":[1.0,1.5,null],"wave_direction":[10,20,350],"wave_period":[4.0,5.0,6.0],"ocean_current_velocity":[1.0,2.0,3.0],"ocean_current_direction":[90,100,110],"sea_level_height_msl":[0.1,0.5,0.2]}}"#;
    batter("a sea forecast", sea, cases(300), |b| {
        let mut f = pointfx::PointForecast::from_air_json(&pointfx::tests::air_json(), 55.0, 12.0, 0).unwrap();
        let _ = f.absorb_sea_json(&text(b));
        f.at(1_003_000_000);
        f.tide_extremes();
        f.tide_range();
    });
    let point = r#"{"hourly":{"time":[0,3600,7200],"ocean_current_velocity":[1.0,2.0,null],"ocean_current_direction":[90,45,null]}}"#;
    batter("a current forecast", format!("[{point},{point},{point},{point}]").as_bytes(), cases(300), |b| {
        if let Ok(f) = CurrentForecast::from_json(&text(b), vec![55.0, 56.0], vec![11.0, 12.0]) {
            f.sample(55.5, 11.5, 1_800_000);
            f.sample(80.0, -170.0, i64::MAX);
        }
    });
    let gusts = |kt: f32| vec![(kt, 180.0, Some(kt + 5.0)), (kt + 1.0, 190.0, None)];
    let good = crate::nav::ensemble::answer(4, 2, &[("ecmwf_ifs025", gusts(10.0)), ("gfs_seamless", gusts(12.0))]);
    batter("a wind field", good.as_bytes(), cases(300), |b| {
        let _ = Ensemble::from_json(&text(b), &[56.0, 57.0], &[11.0, 12.0], 0);
    });
}

fn text(b: Vec<u8>) -> String {
    String::from_utf8_lossy(&b).into_owned()
}

fn gpx() {
    let gpx = br#"<?xml version="1.0"?><gpx version="1.1" creator="x"><wpt lat="55.1" lon="12.2"><name>A &amp; B</name></wpt><rte><name>R</name><rtept lat="55.1" lon="12.2"><name>1</name></rtept><rtept lat="55.2" lon="12.4"><time>2026-10-19T06:00:00Z</time></rtept></rte><trk><trkseg><trkpt lat="1" lon="2"/></trkseg></trk></gpx>"#;
    batter("a GPX file", gpx, cases(500), |b| {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("in.gpx");
        std::fs::write(&file, &b).unwrap();
        let _ = crate::nav::gpx::parse(&text(b));
        let (mut store, _) = crate::nav::store::RouteStore::open(folder.path().join("routes")).unwrap();
        let _ = store.import(&file);
        // What was taken in has to come back after a restart.
        let kept = store.routes().count();
        let (again, problems) = crate::nav::store::RouteStore::open(folder.path().join("routes")).unwrap();
        assert_eq!(again.routes().count(), kept, "routes after a restart ({problems:?})");
    });
}

fn polar() {
    batter("a polar", crate::nav::wxroute::DEFAULT_POLAR.as_bytes(), cases(300), |b| {
        if let Ok(p) = crate::nav::polar::Polar::parse(&text(b)) {
            for (twa, tws) in [(0.0, 0.0), (45.0, 12.0), (180.0, 99.0), (90.0, 5.5)] {
                if let Some(v) = p.speed_kt(twa, tws) {
                    assert!(v.is_finite() && (0.0..200.0).contains(&v), "{v} kn at {twa}°, {tws} kn");
                }
                p.vmg_at(tws);
            }
        }
    });
}

fn orc() {
    batter("an ORC list", &fixture("orc-shogun50.json"), cases(300), |b| {
        for hit in crate::nav::orc::parse_and_filter(&text(b), "") {
            let _ = crate::nav::polar::Polar::parse(&hit.pol);
        }
    });
}

fn key_list() {
    let keys = br#"<keyList><Chart><FileName>OC-45-A</FileName><RInstallKey>AB</RInstallKey></Chart></keyList>"#;
    batter("a key list", keys, cases(300), |b| {
        let _ = crate::decrypt::keys::parse_keylist(&text(b), Path::new("k.xml"));
    });
}

fn logbook() {
    let samples: Vec<crate::nav::logbook::Sample> = (0..50)
        .map(|i| {
            let mut s = crate::nav::logbook::Sample::new(1_760_000_000 + i * 10);
            s.set(crate::nav::logbook::FIELDS[i as usize % 13], Some(i as f64));
            s
        })
        .collect();
    let block = crate::nav::logbook::encode_block(&samples);
    batter("a logbook", &[block.clone(), block].concat(), cases(500), |b| {
        let read = crate::nav::logbook::decode(&b);
        crate::nav::logbook::summarize(&read);
        crate::nav::logbook::to_csv(&read);
    });
    for (what, start) in [("positions", &b"55\xc2\xb012.5'N 012\xc2\xb030.1'E"[..]), ("a course", b"55.1,12.2,90,6")] {
        batter(what, start, cases(500), |b| {
            let _ = crate::geo::parse_latlon(&text(b.clone()));
            let _ = crate::signalk::sim::parse_course(&text(b));
        });
    }
}

fn settings() {
    use crate::core::settings::section_of;
    use crate::render::{ui, ui_logbook::LogView, ui_safety::SafetyView};
    let good = serde_json::to_string_pretty(&serde_json::json!({
        "instruments": ui::InstrumentView::default(),
        "weather": ui::WeatherView::default(),
        "boat": ui::BoatView::default(),
        "charts": ui::ChartFolderView::default(),
        "display": ui::DisplayView::default(),
        "safety": SafetyView::default(),
        "logbook": LogView::default(),
    }))
    .unwrap();
    batter("the settings", good.as_bytes(), cases(300), |b| {
        let t = String::from_utf8_lossy(&b);
        let _ = section_of::<ui::InstrumentView>(&t, "instruments");
        let _ = section_of::<ui::WeatherView>(&t, "weather");
        let _ = section_of::<ui::ChartFolderView>(&t, "charts");
        let _ = section_of::<ui::DisplayView>(&t, "display");
        let _ = section_of::<SafetyView>(&t, "safety");
        let _ = section_of::<LogView>(&t, "logbook");
        if let Ok(boat) = section_of::<ui::BoatView>(&t, "boat") {
            crate::nav::autoroute::SafetyConfig::for_boat(boat.loa_m, boat.draft_m, boat.air_draft_m);
        }
    });
}

fn answers() {
    let text = |b: Vec<u8>| String::from_utf8_lossy(&b).into_owned();
    batter("a shop reply", crate::shop::protocol::tests::CHART_LIST.as_bytes(), cases(500), |b| {
        let _ = crate::shop::protocol::parse(&text(b));
    });
    let mut set = crate::nav::model::WaypointSet::default();
    let mut route = crate::nav::model::Route::new("Round the island");
    for (lat, lon) in [(55.1, 12.2), (55.2, 12.4), (55.1, 12.6)] {
        let wp = crate::nav::model::Waypoint::new("mark", lat, lon);
        route.waypoints.push(wp.id);
        set.insert(wp);
    }
    let good = crate::signalk::resources::route_to_resource(&route, &set).to_string();
    batter("a Signal K route", good.as_bytes(), cases(500), |b| {
        let Ok(value) = serde_json::from_slice(&b) else { return };
        let Some((route, marks)) = crate::signalk::resources::resource_to_route("x", &value) else { return };
        let folder = tempfile::tempdir().unwrap();
        let (mut store, _) = crate::nav::store::RouteStore::open(folder.path()).unwrap();
        store.merge_fetched(route, marks).unwrap();
        let (again, problems) = crate::nav::store::RouteStore::open(folder.path()).unwrap();
        assert_eq!(again.routes().count(), 1, "after a restart ({problems:?})");
    });
}

fn boat_data() {
    let text = |b: Vec<u8>| String::from_utf8_lossy(&b).into_owned();
    let good = br#"{"context":"vessels.urn:mrn:imo:mmsi:244660000","updates":[{"timestamp":"2026-10-19T06:00:00.000Z","$source":"x","values":[{"path":"navigation.position","value":{"latitude":55.1,"longitude":12.2}},{"path":"navigation.speedOverGround","value":3.2},{"path":"navigation.courseOverGroundTrue","value":1.2},{"path":"environment.depth.belowTransducer","value":7.5},{"path":"","value":{"name":"Hanne","mmsi":"244660000"}},{"path":"design.length","value":{"overall":12}}]}]}"#;
    batter("a Signal K message", good, cases(1000), |b| {
        let t = text(b);
        crate::signalk::delta::parse_hello(&t);
        if let Some(d) = crate::signalk::delta::parse(&t) {
            let mut fleet = crate::signalk::fleet::Fleet::default();
            fleet.apply(&d);
            for target in fleet.targets() {
                target.position();
                target.motion_now();
                target.label();
            }
        }
    });
}

macro_rules! each {
    ($($name:ident)*) => {
        mod quick { $( #[test] fn $name() { super::$name(); } )* }
        /// `cargo test --release --lib hostile::long -- --ignored`: the same,
        /// two hundred times over.
        mod long {
            $( #[test] #[ignore = "minutes: the hand-run search"] fn $name() {
                super::SCALE.store(200, std::sync::atomic::Ordering::Relaxed);
                super::$name();
            } )*
        }
    };
}
each!(s57_cell s57_update senc forecasts gpx polar orc key_list logbook settings answers boat_data);
