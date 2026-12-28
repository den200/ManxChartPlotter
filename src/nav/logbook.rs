//! The logbook: what the boat actually did, kept small.
//!
//! Every 10 s under way (every 60 s when stopped) the recorder takes one
//! *sample* — position, speeds, courses, depth, wind, pressure, sea
//! temperature, whichever the boat sends fresh — and keeps it in one file per
//! UTC day, `YYYY-MM-DD.nclog`, beside a `YYYY-MM-DD.notes` file of the
//! sailor's own notes.
//!
//! ## The format
//!
//! Each value is rounded to what matters on a boat (position to 1e-6°, about
//! 0.1 m; speeds to 0.1 kn; angles to 1°; depth to 0.1 m) and stored as the
//! *change* from the same value in the sample before, zigzag-encoded as a
//! LEB128 varint: a boat sailing steadily costs one byte per value. A
//! presence mask leads each sample, so a sensor the boat lacks costs
//! nothing. About 10–20 bytes a sample: 17 with all thirteen values present
//! and changing, about 7 KB an hour under way with the block framing.
//!
//! Samples are written in *blocks* — a magic number, the length, a CRC-32,
//! then the samples, the first of them absolute — appended every couple of
//! minutes and synced. A block cut short by a power failure fails its CRC
//! and is skipped; the reader finds the next magic and carries on, so a
//! crash costs the unfinished block, never the rest of the day. No database
//! and no compression library: nothing is ever asked of the data but "add a
//! sample" and "read a day", and at ~7 KB an hour a season fits in a few
//! megabytes.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chrono::{DateTime, NaiveDate, Utc};

use crate::geo::LatLon;

/// What a sample holds, in order of the presence mask's bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Lat,
    Lon,
    /// Speed over ground, knots.
    Sog,
    /// Course over ground, degrees true.
    Cog,
    /// Heading, degrees true.
    Heading,
    /// Speed through water, knots.
    Stw,
    /// Depth under the boat, metres.
    Depth,
    /// Apparent wind speed, knots.
    Aws,
    /// Apparent wind angle, degrees, − port / + starboard.
    Awa,
    /// True wind speed, knots.
    Tws,
    /// True wind direction (from), degrees true.
    Twd,
    /// Pressure, hPa.
    Baro,
    /// Sea temperature, °C.
    WaterTemp,
}

pub const FIELDS: [Field; 13] = [
    Field::Lat,
    Field::Lon,
    Field::Sog,
    Field::Cog,
    Field::Heading,
    Field::Stw,
    Field::Depth,
    Field::Aws,
    Field::Awa,
    Field::Tws,
    Field::Twd,
    Field::Baro,
    Field::WaterTemp,
];

#[derive(Clone, Copy)]
enum Wrap {
    No,
    /// 0..360
    Full,
    /// −180..180
    Half,
}

impl Field {
    /// Units per stored integer step, and how the value wraps.
    fn scale(self) -> (f64, Wrap) {
        match self {
            Field::Lat | Field::Lon => (1e6, Wrap::No),
            Field::Cog | Field::Heading | Field::Twd => (1.0, Wrap::Full),
            Field::Awa => (1.0, Wrap::Half),
            _ => (10.0, Wrap::No),
        }
    }

    /// A column name, for CSV.
    pub fn name(self) -> &'static str {
        match self {
            Field::Lat => "lat",
            Field::Lon => "lon",
            Field::Sog => "sog_kn",
            Field::Cog => "cog_deg",
            Field::Heading => "heading_deg",
            Field::Stw => "stw_kn",
            Field::Depth => "depth_m",
            Field::Aws => "aws_kn",
            Field::Awa => "awa_deg",
            Field::Tws => "tws_kn",
            Field::Twd => "twd_deg",
            Field::Baro => "pressure_hpa",
            Field::WaterTemp => "water_c",
        }
    }
}

/// One moment of the boat, quantized.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Sample {
    /// Unix seconds, UTC.
    pub t: i64,
    q: [Option<i64>; 13],
}

impl Sample {
    pub fn new(t: i64) -> Self {
        Self { t, q: [None; 13] }
    }

    /// Set a value in its natural unit (see [`Field`]); non-finite is none.
    pub fn set(&mut self, f: Field, v: Option<f64>) {
        let (scale, wrap) = f.scale();
        self.q[f as usize] = v.filter(|v| v.is_finite()).map(|v| {
            let q = (v * scale).round() as i64;
            match wrap {
                Wrap::No => q,
                Wrap::Full => q.rem_euclid(360),
                Wrap::Half => (q + 180).rem_euclid(360) - 180,
            }
        });
    }

    pub fn get(&self, f: Field) -> Option<f64> {
        self.q[f as usize].map(|q| q as f64 / f.scale().0)
    }

    pub fn position(&self) -> Option<LatLon> {
        Some(LatLon::new(self.get(Field::Lat)?, self.get(Field::Lon)?))
    }

    pub fn time(&self) -> DateTime<Utc> {
        DateTime::from_timestamp(self.t, 0).unwrap_or_default()
    }

    fn mask(&self) -> u64 {
        self.q.iter().enumerate().fold(0, |m, (i, v)| if v.is_some() { m | 1 << i } else { m })
    }
}

// ---- varints, zigzag, CRC-32 -------------------------------------------

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let byte = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

fn get_varint(data: &[u8], at: &mut usize) -> Option<u64> {
    let mut v = 0u64;
    for shift in (0..64).step_by(7) {
        let b = *data.get(*at)?;
        *at += 1;
        v |= ((b & 0x7f) as u64) << shift;
        if b & 0x80 == 0 {
            return Some(v);
        }
    }
    None
}

fn zigzag(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)) as u64
}

fn unzigzag(v: u64) -> i64 {
    ((v >> 1) as i64) ^ -((v & 1) as i64)
}

/// CRC-32 (IEEE), bitwise: a block is a few hundred bytes a minute, and a
/// table would be the only thing here worth optimizing.
fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

const FILE_MAGIC: &[u8] = b"NCLOG1\n";
const BLOCK_MAGIC: [u8; 4] = [0xA7, b'L', b'G', b'B'];

/// The change from `prev` to `v`, the short way round for an angle.
fn delta(f: Field, prev: i64, v: i64) -> i64 {
    match f.scale().1 {
        Wrap::No => v - prev,
        Wrap::Full | Wrap::Half => (v - prev + 180).rem_euclid(360) - 180,
    }
}

fn apply(f: Field, prev: i64, d: i64) -> i64 {
    match f.scale().1 {
        Wrap::No => prev + d,
        Wrap::Full => (prev + d).rem_euclid(360),
        Wrap::Half => (prev + d + 180).rem_euclid(360) - 180,
    }
}

/// Encode a run of samples as one block. The first sample is absolute; each
/// later value is a change from the same value in the sample before, or
/// absolute where that sample lacked it.
pub fn encode_block(samples: &[Sample]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(samples.len() * 14);
    let mut prev: Option<&Sample> = None;
    for s in samples {
        put_varint(&mut payload, s.mask());
        match prev {
            None => put_varint(&mut payload, zigzag(s.t)),
            Some(p) => put_varint(&mut payload, zigzag(s.t - p.t)),
        }
        for f in FIELDS {
            let Some(v) = s.q[f as usize] else { continue };
            let code = match prev.and_then(|p| p.q[f as usize]) {
                Some(pv) => zigzag(delta(f, pv, v)),
                None => zigzag(v),
            };
            put_varint(&mut payload, code);
        }
        prev = Some(s);
    }
    let mut out = Vec::with_capacity(payload.len() + 12);
    out.extend_from_slice(&BLOCK_MAGIC);
    put_varint(&mut out, payload.len() as u64);
    out.extend_from_slice(&crc32(&payload).to_le_bytes());
    out.extend_from_slice(&payload);
    out
}

fn decode_payload(payload: &[u8], out: &mut Vec<Sample>) -> Option<()> {
    let mut at = 0;
    let mut prev: Option<Sample> = None;
    let mut decoded = Vec::new();
    while at < payload.len() {
        let mask = get_varint(payload, &mut at)?;
        let t = unzigzag(get_varint(payload, &mut at)?);
        let mut s = Sample::new(prev.map_or(t, |p| p.t + t));
        for f in FIELDS {
            if mask & (1 << f as usize) == 0 {
                continue;
            }
            let code = unzigzag(get_varint(payload, &mut at)?);
            s.q[f as usize] = Some(match prev.and_then(|p| p.q[f as usize]) {
                Some(pv) => apply(f, pv, code),
                None => code,
            });
        }
        decoded.push(s);
        prev = Some(s);
    }
    out.extend(decoded);
    Some(())
}

/// Every sample in a day file's bytes. A damaged block is skipped and the
/// reader resynchronises on the next block's magic.
pub fn decode(data: &[u8]) -> Vec<Sample> {
    let mut out = Vec::new();
    let mut at = if data.starts_with(FILE_MAGIC) { FILE_MAGIC.len() } else { 0 };
    while at + BLOCK_MAGIC.len() <= data.len() {
        if data[at..at + 4] != BLOCK_MAGIC {
            at += 1;
            continue;
        }
        let mut p = at + 4;
        let ok = (|| {
            let len = get_varint(data, &mut p)? as usize;
            let crc = u32::from_le_bytes(data.get(p..p + 4)?.try_into().ok()?);
            let payload = data.get(p + 4..p + 4 + len)?;
            if crc32(payload) != crc {
                return None;
            }
            decode_payload(payload, &mut out)?;
            Some(p + 4 + len)
        })();
        match ok {
            Some(next) => at = next,
            None => at += 1,
        }
    }
    out
}

// ---- files -----------------------------------------------------------------

/// Where the logbook lives.
pub fn default_dir() -> Option<PathBuf> {
    Some(crate::paths::config_dir()?.join("logbook"))
}

/// Tests, captures and the like point this elsewhere: `MANX_LOGBOOK`.
pub fn dir() -> PathBuf {
    std::env::var("MANX_LOGBOOK")
        .map(PathBuf::from)
        .ok()
        .or_else(default_dir)
        .unwrap_or_else(|| PathBuf::from("logbook"))
}

/// The day a moment belongs to, by the clock on the wall: half of a day's
/// sail must not land under yesterday because it is still yesterday in
/// Greenwich.
pub fn day_of(t: i64) -> NaiveDate {
    #[cfg(test)]
    return day_in(t, &Utc);
    #[cfg(not(test))]
    day_in(t, &chrono::Local)
}

fn day_in(t: i64, zone: &impl chrono::TimeZone) -> NaiveDate {
    DateTime::from_timestamp(t, 0).unwrap_or_default().with_timezone(zone).date_naive()
}

pub fn log_path(dir: &Path, day: NaiveDate) -> PathBuf {
    dir.join(format!("{day}.nclog"))
}

fn notes_path(dir: &Path, day: NaiveDate) -> PathBuf {
    dir.join(format!("{day}.notes"))
}

/// Every day with a log or notes, newest first.
pub fn days(dir: &Path) -> Vec<NaiveDate> {
    let mut out: Vec<NaiveDate> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let stem = name.strip_suffix(".nclog").or_else(|| name.strip_suffix(".notes"))?;
            NaiveDate::parse_from_str(stem, "%Y-%m-%d").ok()
        })
        .collect();
    out.sort_unstable_by(|a, b| b.cmp(a));
    out.dedup();
    out
}

pub fn read_day(dir: &Path, day: NaiveDate) -> Vec<Sample> {
    std::fs::read(log_path(dir, day)).map(|d| decode(&d)).unwrap_or_default()
}

/// Bytes on disk for a day, log and notes.
pub fn day_bytes(dir: &Path, day: NaiveDate) -> u64 {
    [log_path(dir, day), notes_path(dir, day)]
        .iter()
        .filter_map(|p| std::fs::metadata(p).ok())
        .map(|m| m.len())
        .sum()
}

pub fn delete_day(dir: &Path, day: NaiveDate) -> std::io::Result<()> {
    for path in [log_path(dir, day), notes_path(dir, day)] {
        match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    Ok(())
}

// ---- notes -----------------------------------------------------------------

/// A line in the logbook in the sailor's own words.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Note {
    /// Unix seconds, UTC.
    pub t: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lat: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lon: Option<f64>,
    pub text: String,
}

impl Note {
    pub fn position(&self) -> Option<LatLon> {
        Some(LatLon::new(self.lat?, self.lon?))
    }
}

/// A day's notes, in time order. One JSON object a line, so a note is an
/// append and a damaged line loses only itself.
pub fn read_notes(dir: &Path, day: NaiveDate) -> Vec<Note> {
    let bytes = std::fs::read(notes_path(dir, day)).unwrap_or_default();
    let text = String::from_utf8_lossy(&bytes);
    let mut notes: Vec<Note> = text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    notes.sort_by_key(|n| n.t);
    notes
}

pub fn add_note(dir: &Path, day: NaiveDate, note: &Note) -> std::io::Result<()> {
    use std::io::Write;
    std::fs::create_dir_all(dir)?;
    let line = serde_json::to_string(note).map_err(std::io::Error::other)?;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(notes_path(dir, day))?;
    // On a line of its own, whatever a power cut left before it.
    writeln!(f, "\n{line}")?;
    f.sync_data()
}

/// Remove a note (by its exact content), rewriting the day's file.
pub fn delete_note(dir: &Path, note: &Note) -> std::io::Result<()> {
    // The boat may have changed its time zone since.
    let its = day_of(note.t);
    let near = [Some(its), its.pred_opt(), its.succ_opt()];
    let Some(day) = near.into_iter().flatten().find(|d| read_notes(dir, *d).contains(note)) else {
        return Ok(());
    };
    let kept: Vec<String> = read_notes(dir, day)
        .into_iter()
        .filter(|n| n != note)
        .filter_map(|n| serde_json::to_string(&n).ok())
        .collect();
    let path = notes_path(dir, day);
    if kept.is_empty() {
        return std::fs::remove_file(path).or(Ok(()));
    }
    crate::paths::write_whole(&path, (kept.join("\n") + "\n").as_bytes())
}

// ---- summary ---------------------------------------------------------------

/// Under this over ground the boat is stopped.
pub const MOVING_KN: f64 = 0.5;

/// A day at a glance.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Summary {
    pub samples: usize,
    pub first: Option<Sample>,
    pub last: Option<Sample>,
    pub distance_nm: f64,
    /// Time under way with the logbook running, and the distance in it.
    pub underway_s: i64,
    underway_nm: f64,
    pub max_sog: Option<f64>,
    pub max_tws: Option<f64>,
    pub max_aws: Option<f64>,
    pub min_depth: Option<f64>,
}

impl Summary {
    /// Average over ground while under way.
    pub fn avg_sog(&self) -> Option<f64> {
        (self.underway_s > 60).then(|| self.underway_nm / (self.underway_s as f64 / 3600.0))
    }

    pub fn start(&self) -> Option<LatLon> {
        self.first.and_then(|s| s.position())
    }

    pub fn end(&self) -> Option<LatLon> {
        self.last.and_then(|s| s.position())
    }
}

/// Longer than this between two samples, seconds, the logbook was not running.
const LOG_GAP_S: i64 = 180;

/// Faster than any boat that keeps this logbook, knots.
const TOO_FAST_KN: f64 = 100.0;

/// The distance from one recorded position to the next, metres; none if no
/// boat goes that far in the time, so that the GPS jumped. Within 200 m it
/// may only be two readings close together in time, or the clock put right.
pub(super) fn sailed(a: (LatLon, i64), b: (LatLon, i64)) -> Option<f64> {
    let d = crate::geo::distance_m(a.0, b.0);
    let reach = TOO_FAST_KN * crate::geo::METRES_PER_NM / 3600.0 * (b.1 - a.1).max(0) as f64;
    (d <= reach.max(200.0)).then_some(d)
}

/// The positions as the boat sailed them, in pieces: a line across a jump
/// of the GPS would show water she never crossed.
pub fn track(samples: &[Sample]) -> Vec<Vec<LatLon>> {
    let mut pieces: Vec<Vec<LatLon>> = Vec::new();
    let mut last = None;
    for x in samples {
        let Some(p) = x.position() else { continue };
        let here = (p, x.t);
        match pieces.last_mut() {
            Some(piece) if last.is_some_and(|l| sailed(l, here).is_some()) => piece.push(p),
            _ => pieces.push(vec![p]),
        }
        last = Some(here);
    }
    pieces
}

pub fn summarize(samples: &[Sample]) -> Summary {
    let max = |a: Option<f64>, b: Option<f64>| match (a, b) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    };
    let mut s = Summary {
        samples: samples.len(),
        first: samples.first().copied(),
        last: samples.last().copied(),
        ..Default::default()
    };
    let mut last_pos: Option<(LatLon, &Sample)> = None;
    for (i, x) in samples.iter().enumerate() {
        s.max_sog = max(s.max_sog, x.get(Field::Sog));
        s.max_tws = max(s.max_tws, x.get(Field::Tws));
        s.max_aws = max(s.max_aws, x.get(Field::Aws));
        s.min_depth = match (s.min_depth, x.get(Field::Depth)) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        // Stopped, the position wanders with the GPS and the anchor chain,
        // miles of it in a night.
        let stopped = |x: &Sample| x.get(Field::Sog).is_some_and(|v| v < MOVING_KN);
        let mut run = 0.0;
        if let Some(p) = x.position() {
            if let Some((q, before)) = last_pos {
                let resting = stopped(x) && x.t - before.t <= LOG_GAP_S && stopped(before);
                if !resting {
                    run = sailed((q, before.t), (p, x.t)).unwrap_or(0.0) / crate::geo::METRES_PER_NM;
                }
            }
            last_pos = Some((p, x));
        }
        s.distance_nm += run;
        // Time under way: a sample moving, and not after a gap in the log.
        if i > 0 {
            let dt = x.t - samples[i - 1].t;
            if (1..=LOG_GAP_S).contains(&dt) && x.get(Field::Sog).is_some_and(|v| v >= MOVING_KN) {
                s.underway_s += dt;
                s.underway_nm += run;
            }
        }
    }
    s
}

// ---- export ----------------------------------------------------------------

/// The day's positions as a GPX 1.1 track, for any other plotter.
pub fn to_gpx(day: NaiveDate, samples: &[Sample], notes: &[Note]) -> String {
    let mut s = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <gpx version=\"1.1\" creator=\"Manx\" xmlns=\"http://www.topografix.com/GPX/1/1\">\n",
    );
    let esc = |t: &str| quick_xml::escape::escape(t).into_owned();
    for n in notes {
        if let Some(p) = n.position() {
            s.push_str(&format!(
                "  <wpt lat=\"{}\" lon=\"{}\"><time>{}</time><name>{}</name></wpt>\n",
                p.lat,
                p.lon,
                DateTime::from_timestamp(n.t, 0).unwrap_or_default().format("%Y-%m-%dT%H:%M:%SZ"),
                esc(&n.text)
            ));
        }
    }
    s.push_str(&format!("  <trk>\n    <name>Log {day}</name>\n    <trkseg>\n"));
    let mut last = None;
    for x in samples {
        if let Some(p) = x.position() {
            if last.is_some_and(|l| sailed(l, (p, x.t)).is_none()) {
                s.push_str("    </trkseg>\n    <trkseg>\n");
            }
            last = Some((p, x.t));
            s.push_str(&format!(
                "      <trkpt lat=\"{}\" lon=\"{}\"><time>{}</time></trkpt>\n",
                p.lat,
                p.lon,
                x.time().format("%Y-%m-%dT%H:%M:%SZ")
            ));
        }
    }
    s.push_str("    </trkseg>\n  </trk>\n</gpx>\n");
    s
}

/// Every sample, one row each, blank where a value was not recorded.
pub fn to_csv(samples: &[Sample]) -> String {
    let mut s = String::from("time_utc");
    for f in FIELDS {
        s.push(',');
        s.push_str(f.name());
    }
    s.push('\n');
    for x in samples {
        s.push_str(&x.time().format("%Y-%m-%dT%H:%M:%SZ").to_string());
        for f in FIELDS {
            s.push(',');
            if let Some(v) = x.get(f) {
                s.push_str(&v.to_string());
            }
        }
        s.push('\n');
    }
    s
}

/// Where exports go: the Downloads folder where there is one, else beside
/// the logbook.
pub fn export_dir() -> PathBuf {
    dirs::download_dir().unwrap_or_else(|| dir().join("export"))
}

// ---- the recorder ----------------------------------------------------------

/// A sample every this often under way…
pub const EVERY_MOVING: Duration = Duration::from_secs(10);
/// …and this often stopped.
pub const EVERY_STOPPED: Duration = Duration::from_secs(60);
/// Samples are written in a block this often under way…
const FLUSH_MOVING: Duration = Duration::from_secs(120);
/// …and this often stopped: a block's first sample is absolute, so a block
/// a minute at anchor would be mostly header.
const FLUSH_STOPPED: Duration = Duration::from_secs(600);

/// Takes samples at the right pace and appends them to the day's file.
#[derive(Debug)]
pub struct Recorder {
    dir: PathBuf,
    /// Today's samples, written and not, for the chart and the summary.
    pub today: Vec<Sample>,
    pub day: Option<NaiveDate>,
    /// How many of `today` are not yet written.
    pending: usize,
    /// Samples of earlier days that could not be written when their day
    /// ended (a full or missing disk), kept to be tried again.
    held: Vec<(NaiveDate, Vec<Sample>)>,
    /// Why the last attempt to write failed, while it does.
    pub trouble: Option<String>,
    last_sample: Option<Instant>,
    last_flush: Option<Instant>,
    moving: bool,
}

impl Recorder {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            today: Vec::new(),
            day: None,
            pending: 0,
            held: Vec::new(),
            trouble: None,
            last_sample: None,
            last_flush: None,
            moving: false,
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Offer a sample; it is kept if it is time for one. Returns whether it
    /// was. Writes a block when one is due.
    pub fn offer(&mut self, s: Sample, now: Instant) -> bool {
        let day = day_of(s.t);
        if self.day != Some(day) {
            // Midnight, or the first sample since starting: finish the
            // old day's file and pick up the new one where it left off.
            self.flush();
            // What the old day could not write must not be counted against
            // the new day's samples: set it aside under its own date.
            if let (Some(old), true) = (self.day, self.pending > 0) {
                let from = self.today.len().saturating_sub(self.pending);
                self.held.push((old, self.today.split_off(from)));
            }
            self.pending = 0;
            self.today = read_day(&self.dir, day);
            self.day = Some(day);
        }
        let moving = s.get(Field::Sog).is_some_and(|v| v >= MOVING_KN);
        let every = if moving { EVERY_MOVING } else { EVERY_STOPPED };
        // Starting to move takes a sample at once: the departure matters.
        let due = self.last_sample.is_none_or(|t| now.duration_since(t) >= every)
            || (moving && !self.moving);
        self.moving = moving;
        // Not two in one second. An earlier time is the clock having been set
        // back, and the boat sails on.
        if !due || self.today.last().is_some_and(|l| l.t == s.t) {
            return false;
        }
        self.today.push(s);
        self.pending += 1;
        self.last_sample = Some(now);
        let every_flush = if moving { FLUSH_MOVING } else { FLUSH_STOPPED };
        if self.last_flush.is_none_or(|t| now.duration_since(t) >= every_flush) {
            self.flush();
            self.last_flush = Some(now);
        }
        true
    }

    /// Append what is not yet written, as one block, and sync it.
    pub fn flush(&mut self) {
        // Earlier days first, oldest first, each into its own file.
        let dir = self.dir.clone();
        let mut trouble = None;
        self.held.retain(|(day, samples)| {
            let written = append(&log_path(&dir, *day), &encode_block(samples));
            trouble = written.as_ref().err().map(|e| e.to_string());
            written.is_err()
        });
        self.trouble = trouble;
        let (Some(day), true) = (self.day, self.pending > 0) else { return };
        let from = self.today.len().saturating_sub(self.pending);
        let block = encode_block(&self.today[from..]);
        match append(&log_path(&self.dir, day), &block) {
            Ok(()) => self.pending = 0,
            Err(e) => {
                log::warn!("logbook: could not write {}: {e}", self.dir.display());
                self.trouble = Some(e.to_string());
            }
        }
    }
}

fn append(path: &Path, block: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
    if f.metadata()?.len() == 0 {
        f.write_all(FILE_MAGIC)?;
    }
    f.write_all(block)?;
    f.sync_data()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(t: i64, lat: f64, lon: f64, sog: f64, cog: f64) -> Sample {
        let mut s = Sample::new(t);
        s.set(Field::Lat, Some(lat));
        s.set(Field::Lon, Some(lon));
        s.set(Field::Sog, Some(sog));
        s.set(Field::Cog, Some(cog));
        s
    }

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("manx-logbook-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn a_block_round_trips_exactly() {
        let mut a = sample(1_790_000_000, 57.058512, 9.894987, 5.4, 359.0);
        a.set(Field::Awa, Some(-35.0));
        a.set(Field::Depth, Some(4.2));
        let mut b = sample(1_790_000_010, 57.058712, 9.895187, 5.6, 2.0); // across north
        b.set(Field::Awa, Some(178.0)); // across dead aft, the long way
        let c = sample(1_790_000_020, 57.058912, 9.895387, 5.5, 3.0); // no depth, no wind
        let back = decode(&encode_block(&[a, b, c]));
        assert_eq!(back, vec![a, b, c]);
        assert_eq!(back[1].get(Field::Cog), Some(2.0));
        assert_eq!(back[1].get(Field::Awa), Some(178.0));
    }

    /// What goes in is rounded to what matters and wrapped the short way:
    /// the round trip above compares quantized values, so the quantizing
    /// itself is pinned here.
    #[test]
    fn values_are_quantized_and_angles_wrapped_on_the_way_in() {
        let mut s = Sample::new(1_790_000_000);
        s.set(Field::Lat, Some(-33.8567844)); // south…
        s.set(Field::Lon, Some(-151.2152967)); // …and west
        s.set(Field::Sog, Some(5.44));
        s.set(Field::Cog, Some(359.6)); // rounds to 360, which is 0
        s.set(Field::Heading, Some(-10.0));
        s.set(Field::Awa, Some(190.0)); // 190° to starboard is 170° to port
        s.set(Field::Depth, Some(f64::NAN)); // a sounder's garbage is no depth
        assert_eq!(s.get(Field::Lat), Some(-33.856784));
        assert_eq!(s.get(Field::Lon), Some(-151.215297));
        assert_eq!(s.get(Field::Sog), Some(5.4));
        assert_eq!(s.get(Field::Cog), Some(0.0));
        assert_eq!(s.get(Field::Heading), Some(350.0));
        assert_eq!(s.get(Field::Awa), Some(-170.0));
        assert_eq!(s.get(Field::Depth), None);
        // And the negative, wrapped values survive a block.
        let mut t = s;
        t.t += 10;
        t.set(Field::Cog, Some(358.0)); // two degrees back across north
        let back = decode(&encode_block(&[s, t]));
        assert_eq!(back, vec![s, t]);
        assert_eq!(back[1].get(Field::Cog), Some(358.0));
    }

    #[test]
    fn a_steady_sail_costs_a_dozen_bytes_a_sample() {
        let mut samples = Vec::new();
        for i in 0..360 {
            let mut s = sample(1_790_000_000 + i * 10, 57.0 + i as f64 * 1.5e-4, 10.0, 5.4, 12.0);
            for (f, v) in [(Field::Heading, 15.0), (Field::Stw, 5.1), (Field::Depth, 12.0 + (i % 7) as f64 * 0.1),
                           (Field::Aws, 14.0), (Field::Awa, 48.0), (Field::Tws, 11.0), (Field::Twd, 240.0)] {
                s.set(f, Some(v));
            }
            samples.push(s);
        }
        let bytes = encode_block(&samples).len();
        let per = bytes as f64 / samples.len() as f64;
        assert!(per < 16.0, "{per:.1} bytes a sample");
        assert_eq!(decode(&encode_block(&samples)), samples);
    }

    #[test]
    fn a_torn_block_loses_only_itself() {
        let a = encode_block(&[sample(100, 55.0, 11.0, 0.0, 0.0)]);
        let b = encode_block(&[sample(200, 55.1, 11.1, 0.0, 0.0)]);
        let c = encode_block(&[sample(300, 55.2, 11.2, 0.0, 0.0)]);
        let mut file = FILE_MAGIC.to_vec();
        file.extend_from_slice(&a);
        file.extend_from_slice(&b[..b.len() - 3]); // power cut mid-write
        file.extend_from_slice(&c);
        let back = decode(&file);
        assert_eq!(back.iter().map(|s| s.t).collect::<Vec<_>>(), vec![100, 300]);
    }

    /// A block whose bytes changed but whose length did not — a bad sector,
    /// not a power cut — fails its CRC and is skipped, rather than read back
    /// as a position the boat never had.
    #[test]
    fn a_corrupted_block_is_skipped_not_misread() {
        let a = encode_block(&[sample(100, 55.0, 11.0, 0.0, 0.0)]);
        let mut b = encode_block(&[sample(200, 55.1, 11.1, 0.0, 0.0)]);
        let c = encode_block(&[sample(300, 55.2, 11.2, 0.0, 0.0)]);
        // The last byte is the end of the course: changing it keeps every
        // varint well-formed, so only the CRC can tell.
        let last = b.len() - 1;
        b[last] ^= 0x01;
        let mut file = FILE_MAGIC.to_vec();
        for block in [&a, &b, &c] {
            file.extend_from_slice(block);
        }
        let back = decode(&file);
        assert_eq!(back.iter().map(|s| s.t).collect::<Vec<_>>(), vec![100, 300]);
    }

    #[test]
    fn the_recorder_paces_itself_and_the_file_reads_back() {
        let dir = scratch("rec");
        let mut r = Recorder::new(dir.clone());
        let t0 = Instant::now();
        let base = 1_790_000_000;
        let mut kept = 0;
        for i in 0..120 {
            // Moving for 60 s-steps of 1 s: one sample per 10 s.
            if r.offer(sample(base + i, 57.0 + i as f64 * 1e-5, 10.0, 5.0, 90.0), t0 + Duration::from_secs(i as u64)) {
                kept += 1;
            }
        }
        assert_eq!(kept, 12);
        r.flush();
        let back = read_day(&dir, day_of(base));
        assert_eq!(back.len(), 12);
        assert_eq!(back, r.today);
        let sum = summarize(&back);
        // Twelve samples ten seconds apart: 110 s under way, over 110e-5° of
        // latitude.
        assert_eq!(sum.underway_s, 110);
        let expected_nm = crate::geo::distance_m(LatLon::new(57.0, 10.0), LatLon::new(57.0011, 10.0))
            / crate::geo::METRES_PER_NM;
        assert!((sum.distance_nm - expected_nm).abs() < 1e-3, "{} vs {expected_nm}", sum.distance_nm);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// At anchor a sample a minute is plenty; getting under way takes one
    /// at once, because the departure is the moment that matters.
    #[test]
    fn the_recorder_slows_when_stopped_and_wakes_when_moving() {
        let dir = scratch("pace");
        let mut r = Recorder::new(dir.clone());
        let t0 = Instant::now();
        let base = 1_790_000_000;
        let at = |s: u64| t0 + Duration::from_secs(s);
        let mut kept = 0;
        for i in 0..63u64 {
            // Swinging at anchor: 0.2 kn.
            if r.offer(sample(base + i as i64, 57.0, 10.0, 0.2, 90.0), at(i)) {
                kept += 1;
            }
        }
        assert_eq!(kept, 2, "one a minute at anchor: 0 s and 60 s");
        // Five seconds after the last sample she moves: taken at once, not
        // ten seconds on and not at the next minute.
        assert!(r.offer(sample(base + 65, 57.0, 10.0, 4.0, 90.0), at(65)));
        // And under way, the ten-second pace holds.
        assert!(!r.offer(sample(base + 70, 57.0, 10.0, 4.0, 90.0), at(70)));
        assert!(r.offer(sample(base + 75, 57.0, 10.0, 4.0, 90.0), at(75)));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A disk that cannot be written at midnight UTC: nothing panics, and
    /// when it can be written again each day's samples are in that day's
    /// file. (The folder sits under a plain file, so it cannot be created.)
    #[test]
    fn a_failed_write_at_midnight_loses_nothing() {
        let root = scratch("held");
        std::fs::create_dir_all(&root).unwrap();
        let blocker = root.join("blocker");
        std::fs::write(&blocker, b"x").unwrap();
        let dir = blocker.join("log");
        let mut r = Recorder::new(dir.clone());
        let t0 = Instant::now();
        let before = 1_789_603_190; // 2026-09-16 23:59:50
        let after = before + 20;
        let later = after + 700;
        assert!(r.offer(sample(before, 57.0, 10.0, 5.0, 90.0), t0));
        assert!(r.offer(sample(after, 57.0001, 10.0, 5.0, 90.0), t0 + Duration::from_secs(20)));
        // Past the flush interval: another write is tried, and fails.
        assert!(r.offer(sample(later, 57.0002, 10.0, 5.0, 90.0), t0 + Duration::from_secs(720)));
        assert_eq!(r.today.iter().map(|s| s.t).collect::<Vec<_>>(), vec![after, later]);
        assert_eq!(r.today.len(), 2);
        assert!(r.trouble.is_some(), "and the crew can be told");

        std::fs::remove_file(&blocker).unwrap();
        r.flush();
        assert_eq!(r.trouble, None);
        assert_eq!(read_day(&dir, day_of(before)).iter().map(|s| s.t).collect::<Vec<_>>(), vec![before]);
        assert_eq!(
            read_day(&dir, day_of(after)).iter().map(|s| s.t).collect::<Vec<_>>(),
            vec![after, later]
        );
        // And nothing is written twice.
        r.flush();
        assert_eq!(read_day(&dir, day_of(before)).len(), 1);
        let _ = std::fs::remove_dir_all(root);
    }

    /// Midnight UTC starts a new file; the old day's samples are written
    /// to the old day's file.
    #[test]
    fn midnight_starts_a_new_day_file() {
        let dir = scratch("midnight");
        let mut r = Recorder::new(dir.clone());
        let t0 = Instant::now();
        // 2026-09-16 23:59:50, and ten seconds after midnight.
        let before = 1_789_603_190;
        let after = before + 20;
        assert_ne!(day_of(before), day_of(after));
        assert!(r.offer(sample(before, 57.0, 10.0, 5.0, 90.0), t0));
        assert!(r.offer(sample(after, 57.0001, 10.0, 5.0, 90.0), t0 + Duration::from_secs(20)));
        r.flush();
        assert_eq!(read_day(&dir, day_of(before)).iter().map(|s| s.t).collect::<Vec<_>>(), vec![before]);
        assert_eq!(read_day(&dir, day_of(after)).iter().map(|s| s.t).collect::<Vec<_>>(), vec![after]);
        assert_eq!(r.today.len(), 1, "today is the new day");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 5 kn north, one reading 60 NM off, then on as before: the line is not
    /// drawn there and back, and the miles are not counted.
    #[test]
    fn a_jump_of_the_gps_is_not_water_sailed() {
        // 5 kn is 1/12 NM a minute, 1/720 of a degree of latitude.
        let day: Vec<Sample> = (0..10)
            .map(|i| {
                let lat = 57.0 + f64::from(i) / 720.0;
                sample(1_790_000_000 + 60 * i64::from(i), if i == 5 { 58.0 } else { lat }, 11.0, 5.0, 0.0)
            })
            .collect();
        let pieces: Vec<usize> = track(&day).iter().map(Vec::len).collect();
        assert_eq!(pieces, [5, 1, 4]);
        let s = summarize(&day);
        // Nine minutes, less the two on either side of the jump.
        assert!((s.distance_nm - 7.0 / 12.0).abs() < 0.01, "{}", s.distance_nm);
        assert_eq!(to_gpx(day_of(day[0].t), &day, &[]).matches("<trkseg>").count(), 3);
        // A night at sea with Manx closed is one passage.
        let night = [sample(0, 57.0, 11.0, 5.0, 0.0), sample(8 * 3600, 57.6, 11.0, 5.0, 0.0)];
        assert_eq!(track(&night).len(), 1);
    }

    /// Six in the evening in Auckland is six in the morning in Greenwich, and
    /// one in the morning in Copenhagen still the day before there.
    #[test]
    fn a_day_is_the_one_on_the_boats_own_clock() {
        let zone = |hours: i32| chrono::FixedOffset::east_opt(hours * 3600).unwrap();
        let at = |text: &str| DateTime::parse_from_rfc3339(text).unwrap().timestamp();
        let date = |d| NaiveDate::from_ymd_opt(2026, 6, d).unwrap();
        assert_eq!(day_in(at("2026-06-10T08:00:00+12:00"), &zone(12)), date(10));
        assert_eq!(day_in(at("2026-06-10T01:00:00+02:00"), &zone(2)), date(10));
        assert_eq!(day_in(at("2026-06-10T23:00:00-08:00"), &zone(-8)), date(10));
    }

    /// Eight hours at anchor, swinging 20 m, are not a passage; and the
    /// average is over the hours the logbook ran.
    #[test]
    fn swinging_at_anchor_is_not_distance_sailed() {
        let swing = |i: i64| 57.0 + if i % 2 == 0 { 0.0 } else { 20.0 / 111_120.0 };
        let night: Vec<_> = (0..480).map(|i| sample(1_790_000_000 + 60 * i, swing(i), 11.0, 0.1, 0.0)).collect();
        assert_eq!(summarize(&night).distance_nm, 0.0);
        // An hour at 6 kn, ten hours with Manx closed, 60 NM on, another.
        let hour = |t: i64, lat: f64| {
            (0..=60).map(move |i| sample(1_790_000_000 + t + 60 * i, lat + 0.1 * i as f64 / 60.0, 11.0, 6.0, 0.0))
        };
        let passage: Vec<_> = hour(0, 57.0).chain(hour(11 * 3600, 58.1)).collect();
        let s = summarize(&passage);
        assert!((s.distance_nm - 72.0).abs() < 0.2, "{}", s.distance_nm);
        assert!((s.avg_sog().unwrap() - 6.0).abs() < 0.02, "{:?}", s.avg_sog());
    }

    /// A Pi finds the network and its clock goes back an hour: the hour is
    /// recorded, not waited out.
    #[test]
    fn a_clock_set_back_does_not_stop_the_logbook() {
        let mut r = Recorder::new(scratch("back"));
        let t0 = Instant::now();
        let (noon, back) = (1_790_000_000, 1_790_000_000 - 3600);
        assert_eq!(day_of(noon), day_of(back));
        assert!(r.offer(sample(noon, 57.0, 11.0, 5.0, 0.0), t0));
        for i in 1..=3 {
            let at = t0 + EVERY_MOVING * i;
            assert!(r.offer(sample(back + 10 * i64::from(i), 57.0, 11.0, 5.0, 0.0), at), "{i}");
        }
        r.flush();
        let read = read_day(r.dir(), day_of(noon));
        assert_eq!(read, r.today);
        assert_eq!(read.len(), 4);
        assert_eq!(summarize(&read).underway_s, 20, "the step back is not time under way");
        let _ = std::fs::remove_dir_all(r.dir());
    }

    #[test]
    fn the_summary_counts_only_time_under_way_and_not_across_gaps() {
        let mut v = Vec::new();
        // 60 s at 5 kn, then 60 s stopped, then a 10-minute gap in the log,
        // then 30 s at 5 kn.
        for (t, sog) in [(0, 5.0), (30, 5.0), (60, 5.0), (90, 0.1), (120, 0.1), (720, 5.0), (750, 5.0)] {
            let mut s = sample(1_790_000_000 + t, 57.0, 10.0, sog, 0.0);
            s.set(Field::Depth, Some(10.0 - t as f64 / 100.0));
            s.set(Field::Tws, Some(12.0 + t as f64 / 100.0));
            v.push(s);
        }
        let sum = summarize(&v);
        assert_eq!(sum.samples, 7);
        // Counted: 0→30 and 30→60 moving, 720→750 moving. Not counted: the
        // stopped samples at 90 and 120, and 120→720 across the gap.
        assert_eq!(sum.underway_s, 90);
        assert_eq!(sum.max_sog, Some(5.0));
        assert_eq!(sum.min_depth, Some(2.5));
        assert_eq!(sum.max_tws, Some(19.5));
        assert_eq!(sum.max_aws, None, "no wind instrument, no maximum");
        assert_eq!(sum.avg_sog(), Some(0.0), "she never moved over ground");
    }

    /// A note cut short by a power cut, in the middle of a letter, loses
    /// itself: not the notes before it, nor the next one written.
    #[test]
    fn a_note_cut_short_costs_only_itself() {
        let dir = scratch("cut-note");
        let note = |t, text: &str| Note { t, lat: None, lon: None, text: text.into() };
        let (first, last) = (note(1_790_000_000, "Tea"), note(1_790_000_600, "Reefed"));
        add_note(&dir, day_of(first.t), &first).unwrap();
        let path = notes_path(&dir, day_of(first.t));
        let mut bytes = std::fs::read(&path).unwrap();
        bytes.extend(b"{\"t\":1790000300,\"text\":\"L\xc3");
        std::fs::write(&path, bytes).unwrap();
        add_note(&dir, day_of(last.t), &last).unwrap();
        assert_eq!(read_notes(&dir, day_of(first.t)), vec![first, last]);
    }

    #[test]
    fn notes_add_read_and_delete() {
        let dir = scratch("notes");
        let n1 = Note { t: 1_790_000_000, lat: Some(57.0), lon: Some(10.0), text: "Reefed, wind 22 kn".into() };
        let n2 = Note { t: 1_790_000_600, lat: None, lon: None, text: "Tea".into() };
        let day = day_of(n1.t);
        add_note(&dir, day, &n2).unwrap();
        add_note(&dir, day, &n1).unwrap();
        assert_eq!(read_notes(&dir, day), vec![n1.clone(), n2.clone()]);
        assert_eq!(days(&dir), vec![day]);
        delete_note(&dir, &n1).unwrap();
        assert_eq!(read_notes(&dir, day), vec![n2]);
        // One written when the boat's clock was in another zone.
        let day_before = day.pred_opt().unwrap();
        add_note(&dir, day_before, &n1).unwrap();
        delete_note(&dir, &n1).unwrap();
        assert!(read_notes(&dir, day_before).is_empty());
        let gpx = to_gpx(day, &[sample(n1.t, 57.0, 10.0, 1.0, 0.0)], &[n1]);
        assert!(gpx.contains("<name>Reefed, wind 22 kn</name>"));
        assert!(crate::nav::gpx::parse(&gpx).is_ok());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn csv_has_a_column_per_field_and_blanks_for_missing() {
        let csv = to_csv(&[sample(1_790_000_000, 57.0, 10.0, 5.0, 90.0)]);
        let mut lines = csv.lines();
        assert!(lines.next().unwrap().starts_with("time_utc,lat,lon,sog_kn"));
        let row = lines.next().unwrap();
        assert_eq!(row.split(',').count(), 14);
        assert!(row.contains(",57,10,5,90,"));
    }
}
