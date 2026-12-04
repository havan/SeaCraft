//! Fitting a control net to a table of offsets.
//!
//! The net is a symmetric half model (`y >= 0`): one column of control points per station, keel
//! (row 0) to sheer (the last row), joined by quads as the example hulls are
//! (`examples::station_grid`). Each station's section is the table's points in order around the
//! section, a centripetal Catmull-Rom curve through them, resampled by arc length to the rows.
//!
//! A subdivision surface does not pass through its control points: refinement pulls them in. The
//! fit corrects for that by progressive iterative approximation: every pass refines the net, and
//! moves each control point by the gap between where it should be and where its own refined
//! vertex landed (refined vertex `i` is control point `i`, `subdiv.rs`). The gap shrinks each pass;
//! the fit stops when the largest is below `1e-5` of the length, or after `max_passes`.
//!
//! The hull is then measured as everything else is, on the refined mesh: each source point's
//! distance to the fitted station section (`curves::station_polygons`), in the section plane.
//! That is what [`FitReport`] says, and it is the only claim the fit makes: the hull is within
//! that distance of the table, not of the boat the table was taken from.
//!
//! Hard chines split each section at its chine points into pieces (keel to chine 1, ..., the last
//! chine to the sheer), each a curve of its own, so the section turns sharply there; a piece with
//! only its two ends is straight, as a plywood panel's section is. Every station gives every
//! chine, and each piece gets the same number of rows at every station (its mean share of the
//! girth), so each chine runs along one row of the net, creased from end to end.
//!
//! Ends: a stem or stern profile that reaches beyond the end station adds a column on the
//! centreline along it; otherwise an end station wider than 1 mm is closed by a flat transom
//! (one polygon to an apex on the centreline at the sheer, creased, as `demo.rs`), and a narrower
//! one is put on the centreline. The hull is open at the sheer, as FREE!ship models usually are;
//! `Hull` closes it with lids for the hydrostatics.

use serde::Serialize;

use crate::curves::station_polygons;
use crate::examples::{add_oriented, crease_loop, crease_path};
use crate::hydro::Hull;
use crate::math::Vec3;
use crate::mesh::{Layer, Surface};
use crate::offsets_import::{OffsetsTable, StationOffsets};
use crate::subdiv::{evaluate, SubdivisionMode, SubdivisionOptions};

/// How the net is built and fitted.
#[derive(Debug, Clone, Copy)]
pub struct FitOptions {
    /// Control points per station, keel to sheer (at least 3).
    pub rows: usize,
    /// The refinement the fit is made for and measured on.
    pub subdivision: SubdivisionOptions,
    /// Most correction passes.
    pub max_passes: usize,
}

impl Default for FitOptions {
    fn default() -> Self {
        Self {
            rows: 16,
            subdivision: SubdivisionOptions {
                level: 3,
                mode: SubdivisionMode::Loop,
            },
            max_passes: 60,
        }
    }
}

/// How close the fitted hull passes to one station's offsets.
#[derive(Debug, Clone, Serialize)]
pub struct StationFit {
    /// Station position, model `x`.
    pub x: f64,
    /// Offsets measured: waterline, buttock and chine readings (not the keel and sheer, which
    /// the net holds by construction). 0 for an end that lies on the centreline.
    pub points: usize,
    /// Largest distance from a reading to the fitted section, metres.
    pub worst_m: f64,
    /// Mean distance, metres.
    pub mean_m: f64,
}

/// Something about the table a user should look at.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FitWarning {
    /// A station with fewer than three readings besides its keel and sheer: the net between them
    /// is a guess.
    SparseStation { x: f64, points: usize },
    /// The net's lowest control point lies this far below the table's keel (more than 1 mm):
    /// a draft read off the drawing needs it added before it is set in the project. A draft given
    /// with the import is converted already.
    KeelDatum { below_m: f64 },
    /// A reading past the sheer by more than 1 mm, but by less than the slip the fit refuses: a
    /// waterline at the sheer height, rounded (to its printed precision, or to the 4 decimals
    /// SeaCraft writes heights with). It is taken as the sheer.
    PastSheer {
        x: f64,
        /// The reading's half-breadth and height, metres.
        y_m: f64,
        z_m: f64,
        /// Its distance from the sheer, metres.
        by_m: f64,
    },
    /// A reading the station's other readings disagree with by more than 1 mm, but by less than
    /// the slip the fit refuses (2 % of the beam, at least 10 mm): drawing precision, most likely
    /// near a flat part of the section. The hull passes through every reading.
    Disagreement {
        x: f64,
        /// The waterline or buttock the reading lies on.
        line: Line,
        /// The waterline's height or the buttock's offset, metres.
        at_m: f64,
        /// The reading: a half-breadth on a waterline, a height on a buttock, metres.
        reading_m: f64,
        /// How far the other readings put the hull beyond it, metres.
        by_m: f64,
    },
}

impl FitWarning {
    /// The warning in the user's language, as one line the CLI and the window both print.
    pub fn message(&self, tr: crate::i18n::Tr) -> String {
        use crate::i18n::Key;
        match self {
            FitWarning::SparseStation { x, points } => tr.fmt(
                Key::FitWarningSparse,
                &[("x", &format!("{x:.3}")), ("points", &points.to_string())],
            ),
            FitWarning::KeelDatum { below_m } => tr.fmt(
                Key::FitWarningKeelDatum,
                &[("mm", &format!("{:.1}", below_m * 1000.0))],
            ),
            FitWarning::PastSheer { x, y_m, z_m, by_m } => tr.fmt(
                Key::FitWarningPastSheer,
                &[
                    ("x", &format!("{x:.3}")),
                    ("y", &format!("{y_m:.3}")),
                    ("z", &format!("{z_m:.3}")),
                    ("by", &format!("{:.1}", by_m * 1000.0)),
                ],
            ),
            FitWarning::Disagreement {
                x,
                line,
                at_m,
                reading_m,
                by_m,
            } => tr.fmt(
                match line {
                    Line::Waterline => Key::FitWarningDisagreeWaterline,
                    Line::Buttock => Key::FitWarningDisagreeButtock,
                },
                &[
                    ("x", &format!("{x:.3}")),
                    ("at", &format!("{at_m:.3}")),
                    ("reading", &format!("{reading_m:.3}")),
                    ("by", &format!("{:.1}", by_m * 1000.0)),
                ],
            ),
        }
    }
}

/// What to leave out of a table to get past one of its stations' refusals.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LeaveOut {
    /// The whole station: the hull is drawn across it from its neighbours (an end station
    /// left out shortens the hull to the next one).
    Station { x: f64 },
    /// One reading of the station, by its half-breadth `y` and height `z` (a waterline's or a
    /// buttock's), as a typing slip is.
    Reading { x: f64, y: f64, z: f64 },
}

impl LeaveOut {
    /// What is left out, in the user's language: `station x = 4.000`, or the reading and its
    /// station.
    pub fn describe(&self, tr: crate::i18n::Tr) -> String {
        use crate::i18n::Key;
        match *self {
            LeaveOut::Station { x } => {
                tr.fmt(Key::FitLeaveOutStation, &[("x", &format!("{x:.3}"))])
            }
            LeaveOut::Reading { x, y, z } => tr.fmt(
                Key::FitLeaveOutReading,
                &[
                    ("x", &format!("{x:.3}")),
                    ("y", &format!("{y:.3}")),
                    ("z", &format!("{z:.3}")),
                ],
            ),
        }
    }
}

/// A station the fit refuses, why, and what leaving out gets past it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FitIssue {
    pub x: f64,
    /// The refusal, as [`fit`] gives it.
    pub message: String,
    pub leave_out: LeaveOut,
}

/// Every station of `table` the fit refuses, each with its remedy; empty when it fits as it is.
/// An error is a refusal of the table as a whole (too few stations, chines not given at every
/// station, …), which no leaving out cures.
pub fn issues(table: &OffsetsTable, opts: &FitOptions) -> Result<Vec<FitIssue>, String> {
    match station_sections(table, opts) {
        Ok(_) => Ok(Vec::new()),
        Err(Refusal::Stations(found)) => Ok(found),
        Err(Refusal::Table(m)) => Err(m),
    }
}

/// `table` without what `leave` names. A station is matched by `x`, a reading by its station,
/// half-breadth and height, all within 1e-9 m.
pub fn leave_out(table: &OffsetsTable, leave: &[LeaveOut]) -> OffsetsTable {
    let same = |a: f64, b: f64| (a - b).abs() < 1e-9;
    let mut out = table.clone();
    // The drawing's keel stays the datum of its draft, whichever stations go.
    out.keel_datum = Some(table.keel_z());
    for l in leave {
        match *l {
            LeaveOut::Station { x } => out.stations.retain(|st| !same(st.x, x)),
            LeaveOut::Reading { x, y, z } => {
                for st in out.stations.iter_mut().filter(|st| same(st.x, x)) {
                    st.half_breadths
                        .retain(|&(rz, ry)| !(same(ry, y) && same(rz, z)));
                    st.buttocks
                        .retain(|&(ry, rz)| !(same(ry, y) && same(rz, z)));
                }
            }
        }
    }
    out
}

/// How many problems [`resolve`] leaves out, when leaving them out gets a table the fit reads:
/// `None` when there is nothing to leave out, or leaving it out still leaves a table the fit
/// refuses (one station left, say). What a hint to leave out problems can promise.
pub fn leaving_out_reads(table: &OffsetsTable, opts: &FitOptions) -> Option<usize> {
    let (resolved, applied) = resolve(table, opts).ok()?;
    let reads = issues(&resolved, opts).is_ok_and(|left| left.is_empty());
    (reads && !applied.is_empty()).then_some(applied.len())
}

/// Leave out what the fit refuses until it refuses nothing: the issues found, round after
/// round, each with the remedy applied. A station still refused after a reading of it was left
/// out is left out whole. An error is a refusal of the table as a whole.
pub fn resolve(
    table: &OffsetsTable,
    opts: &FitOptions,
) -> Result<(OffsetsTable, Vec<FitIssue>), String> {
    let mut current = table.clone();
    let mut applied: Vec<FitIssue> = Vec::new();
    // Each round leaves out at least a reading, so the table's readings bound the rounds.
    let readings: usize = table
        .stations
        .iter()
        .map(|s| s.half_breadths.len() + s.buttocks.len() + 1)
        .sum();
    for _ in 0..=readings {
        let found = issues(&current, opts)?;
        if found.is_empty() {
            return Ok((current, applied));
        }
        for mut issue in found {
            let again = applied.iter().any(|a| {
                (a.x - issue.x).abs() < 1e-9 && matches!(a.leave_out, LeaveOut::Reading { .. })
            });
            let next = leave_out(&current, &[issue.leave_out.clone()]);
            if again || next == current {
                issue.leave_out = LeaveOut::Station { x: issue.x };
                current = leave_out(&current, &[issue.leave_out.clone()]);
            } else {
                current = next;
            }
            applied.push(issue);
        }
    }
    Err("the table still has stations the fit refuses after leaving out its problems".into())
}

/// Which kind of line a reading lies on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Line {
    Waterline,
    Buttock,
}

/// What the fit reached.
#[derive(Debug, Clone, Serialize)]
pub struct FitReport {
    pub stations: Vec<StationFit>,
    /// Largest distance over every station, metres.
    pub worst_m: f64,
    /// Mean distance over every reading, metres.
    pub mean_m: f64,
    /// Correction passes made.
    pub passes: usize,
    /// Largest gap left between a control point's target and its refined vertex, metres.
    pub vertex_gap_m: f64,
    /// How far the net's lowest control point lies below the table's keel
    /// ([`OffsetsTable::keel_z`]), metres; negative when it lies above, as where the stations
    /// holding the table's keel were left out.
    /// SeaCraft measures drafts from the lowest control point, and the correction pulls it below
    /// the keel where the keel line bends, so a draft read off the drawing needs this added
    /// ([`FitReport::draft_from_table`]).
    pub keel_below_table_m: f64,
    pub warnings: Vec<FitWarning>,
}

impl FitReport {
    /// A draft measured from the table's keel, as SeaCraft measures it: from the net's lowest
    /// control point. The waterline stays where the drawing puts it.
    pub fn draft_from_table(&self, draft: f64) -> f64 {
        draft + self.keel_below_table_m
    }

    /// [`FitReport::draft_from_table`], refused when the waterline would fall below the fitted
    /// hull (the table's keel lies on a station left out, and the hull that remains is higher).
    pub fn draft_on_net(&self, draft: f64) -> Result<f64, String> {
        let d = self.draft_from_table(draft);
        if d > 0.0 {
            Ok(d)
        } else {
            Err(format!(
                "a draft of {draft} m from the table's keel puts the waterline {:.3} m below the \
                 fitted hull's keel: the table's lowest keel is on a station left out",
                -d
            ))
        }
    }
}

/// Most rows (control points per station, keel to sheer) a fit takes: more takes minutes and gains
/// nothing a table's readings can show.
pub const MAX_ROWS: usize = 64;
/// A net keel further than this below the table's keel is reported.
const KEEL_DATUM_NOTE_M: f64 = 1e-3;
/// An end station narrower than this is put on the centreline; wider, it is a transom.
const END_WIDTH_M: f64 = 1e-3;
/// A profile must reach this far beyond the end station to add a column.
const PROFILE_REACH_M: f64 = 1e-3;
/// Readings that disagree by more than this are reported.
const DISAGREE_M: f64 = 1e-3;
/// Readings that disagree by more than this share of the beam (or [`SLIP_MIN_M`]) are a slip, and
/// refused. Drawing precision (an eighth of an inch is 3.2 mm) stays well below it: rounded to
/// that, the demo's table disagrees by 5.5 mm at most, where its bilge is nearly flat.
const SLIP_SHARE_OF_BEAM: f64 = 0.02;
const SLIP_MIN_M: f64 = 1e-2;
/// Readings closer than this are one point.
const SAME_POINT_M: f64 = 1e-6;
/// Curve samples per span between readings.
const SAMPLES_PER_SPAN: usize = 32;

/// A point of a section, `(y, z)`.
type Yz = (f64, f64);

/// Why [`station_sections`] refused: the table as a whole, or stations, each with its remedy.
enum Refusal {
    Table(String),
    Stations(Vec<FitIssue>),
}

/// Every station's section, keel to sheer, split at the chines and smoothed, with the readings'
/// disagreement warnings; or every station refused, not only the first.
#[allow(clippy::type_complexity)]
fn station_sections(
    table: &OffsetsTable,
    opts: &FitOptions,
) -> Result<(Vec<Vec<Vec<Yz>>>, Vec<FitWarning>), Refusal> {
    let table_err = |m: String| Refusal::Table(m);
    let n = table.stations.len();
    if n < 2 {
        return Err(table_err(
            "a table of offsets needs at least two stations".into(),
        ));
    }
    if opts.rows < 3 {
        return Err(table_err("the fit needs at least 3 rows".into()));
    }
    if opts.rows > MAX_ROWS {
        return Err(table_err(format!(
            "the fit takes at most {MAX_ROWS} rows (control points per station)"
        )));
    }
    let chines = table.stations[0].chines.len();
    if table.stations.iter().any(|s| s.chines.len() != chines) {
        return Err(table_err("every station must give the same chines".into()));
    }
    let last = n - 1;
    let collapsed = |i: usize| (i == 0 || i == last) && widest(&table.stations[i]) <= END_WIDTH_M;

    // Sections, keel to sheer, split at the chines; each piece a curve of its own.
    let beam = 2.0 * table.stations.iter().map(widest).fold(0.0, f64::max);
    let slip_m = (SLIP_SHARE_OF_BEAM * beam).max(SLIP_MIN_M);
    // The lines the table reads somewhere: a station blank on one of them between its keel and
    // sheer has a cell missing.
    let lines = TableLines {
        waterlines: table
            .stations
            .iter()
            .flat_map(|s| s.half_breadths.iter().map(|r| r.0))
            .collect(),
        buttocks: table
            .stations
            .iter()
            .flat_map(|s| s.buttocks.iter().map(|r| r.0))
            .collect(),
    };
    if lines.waterlines.is_empty() && lines.buttocks.is_empty() && chines == 0 {
        return Err(table_err(
            "the table gives no waterlines, buttocks or chines, only keels and sheers: every section would be invented"
                .into(),
        ));
    }
    let mut disagreements = Vec::new();
    let mut pieces: Vec<Vec<Vec<Yz>>> = Vec::with_capacity(n);
    let mut found = Vec::new();
    for (i, st) in table.stations.iter().enumerate() {
        let mut culprit = None;
        match section_pieces(
            st,
            collapsed(i),
            &lines,
            slip_m,
            &mut disagreements,
            &mut culprit,
        ) {
            Ok(section) => pieces.push(section.iter().map(|p| smooth(p)).collect()),
            Err(message) => found.push(FitIssue {
                x: st.x,
                message,
                leave_out: match culprit {
                    Some((y, z)) => LeaveOut::Reading { x: st.x, y, z },
                    None => LeaveOut::Station { x: st.x },
                },
            }),
        }
    }
    if !found.is_empty() {
        return Err(Refusal::Stations(found));
    }
    Ok((pieces, disagreements))
}

/// Fit a symmetric half-model net to `table`. See the module documentation.
pub fn fit(table: &OffsetsTable, opts: &FitOptions) -> Result<(Surface, FitReport), String> {
    let (pieces, disagreements) = station_sections(table, opts).map_err(|r| match r {
        Refusal::Table(m) => m,
        Refusal::Stations(found) => found[0].message.clone(),
    })?;
    let n = table.stations.len();
    let chines = table.stations[0].chines.len();
    let last = n - 1;
    let collapsed = |i: usize| (i == 0 || i == last) && widest(&table.stations[i]) <= END_WIDTH_M;
    let faces = allocate_faces(&pieces, opts.rows - 1, &collapsed)?;
    // The row each chine lies on, the same at every station.
    let chine_rows: Vec<usize> = faces
        .iter()
        .scan(0, |row, f| {
            *row += f;
            Some(*row)
        })
        .take(chines)
        .collect();
    let mut columns: Vec<Vec<Vec3>> = Vec::with_capacity(n + 2);
    for (st, pc) in table.stations.iter().zip(&pieces) {
        let mut column = Vec::with_capacity(opts.rows);
        for (k, piece) in pc.iter().enumerate() {
            let points = resample(piece, faces[k] + 1);
            column.extend(points.into_iter().skip(usize::from(k > 0)));
        }
        columns.push(
            column
                .into_iter()
                .map(|(y, z)| Vec3::new(st.x, y, z))
                .collect(),
        );
    }

    // End profiles that reach beyond the end stations.
    let aft_profile = profile_column(&table.stern, &table.stations[0], &columns[0], false);
    let fwd_profile = profile_column(&table.stem, &table.stations[last], &columns[last], true);
    let has_aft = aft_profile.is_some();
    if let Some(c) = aft_profile {
        columns.insert(0, c);
    }
    if let Some(c) = fwd_profile.clone() {
        columns.push(c);
    }

    let mut s = Surface::new();
    s.layers = vec![Layer {
        name: "Hull".into(),
        ..Layer::default()
    }];
    let idx: Vec<Vec<usize>> = columns
        .iter()
        .map(|c| c.iter().map(|&p| s.add_point(p)).collect())
        .collect();
    let mut targets: Vec<Option<Vec3>> = columns.iter().flatten().map(|&p| Some(p)).collect();
    for i in 0..idx.len() - 1 {
        for j in 0..opts.rows - 1 {
            s.add_face(
                vec![idx[i][j], idx[i][j + 1], idx[i + 1][j + 1], idx[i + 1][j]],
                0,
            );
        }
    }
    // Transoms.
    let mut rings = Vec::new();
    let ends = [
        (!has_aft && !collapsed(0), 0usize, -1.0),
        (
            fwd_profile.is_none() && !collapsed(last),
            idx.len() - 1,
            1.0,
        ),
    ];
    for (closes, col, dir) in ends {
        if !closes {
            continue;
        }
        let top = columns[col][opts.rows - 1];
        let apex = s.add_point(Vec3::new(top.x, 0.0, top.z));
        targets.push(None);
        let mut ring = idx[col].clone();
        ring.push(apex);
        rings.push(add_oriented(&mut s, ring, 0, Vec3::new(dir, 0.0, 0.0)));
    }
    s.initialize_trace();
    for ring in &rings {
        crease_loop(&mut s, ring);
    }
    for &row in &chine_rows {
        let path: Vec<usize> = idx.iter().map(|c| c[row]).collect();
        crease_path(&mut s, &path);
    }

    let (passes, vertex_gap_m) = correct(&mut s, &targets, opts);
    let x0 = columns.first().map_or(0.0, |c| min_x(c));
    let x1 = columns.last().map_or(0.0, |c| max_x(c));
    let beam = columns.iter().flatten().fold(0.0_f64, |m, p| m.max(p.y));
    s.settings.name = "Imported offsets".into();
    s.settings.length = x1 - x0;
    s.settings.beam = 2.0 * beam;
    s.settings.draft = 0.0;

    let mut report = measure(&s, table, opts, passes, vertex_gap_m, &|i| collapsed(i));
    report.warnings.extend(disagreements);
    let net_keel = s.points.iter().map(|p| p.p.z).fold(f64::INFINITY, f64::min);
    // Negative where the drawing's keel is on a station left out and the hull that remains is
    // higher.
    report.keel_below_table_m = table.keel_z() - net_keel;
    if report.keel_below_table_m > KEEL_DATUM_NOTE_M {
        report.warnings.push(FitWarning::KeelDatum {
            below_m: report.keel_below_table_m,
        });
    }
    Ok((s, report))
}

fn min_x(c: &[Vec3]) -> f64 {
    c.iter().fold(f64::INFINITY, |m, p| m.min(p.x))
}

fn max_x(c: &[Vec3]) -> f64 {
    c.iter().fold(f64::NEG_INFINITY, |m, p| m.max(p.x))
}

/// The widest reading of a station.
fn widest(st: &StationOffsets) -> f64 {
    st.half_breadths
        .iter()
        .map(|p| p.1)
        .chain(st.buttocks.iter().map(|p| p.0))
        .chain(st.chines.iter().map(|p| p.0))
        .chain(st.sheer_half_breadth)
        .fold(0.0, f64::max)
}

/// The readings that the report measures: waterlines, buttocks, chines, as `(y, z)`.
fn readings(st: &StationOffsets) -> Vec<Yz> {
    st.half_breadths
        .iter()
        .map(|&(z, y)| (y, z))
        .chain(st.buttocks.iter().copied())
        .chain(st.chines.iter().copied())
        .collect()
}

/// A station's readings in order around the section, keel first, checked for agreement, and
/// split at its chines into pieces: keel to chine 1, ..., the last chine to the top. Neighbouring
/// pieces share their chine point.
/// The waterline heights (model `z`) and buttock offsets a table reads at any station.
struct TableLines {
    waterlines: Vec<f64>,
    buttocks: Vec<f64>,
}

fn section_pieces(
    st: &StationOffsets,
    on_centreline: bool,
    lines: &TableLines,
    slip_m: f64,
    warnings: &mut Vec<FitWarning>,
    culprit: &mut Option<Yz>,
) -> Result<Vec<Vec<Yz>>, String> {
    let at = format!("station x = {:.3}", st.x);
    if st.sheer_z <= st.keel_z {
        return Err(format!("{at}: the sheer is not above the keel"));
    }
    if !on_centreline {
        if st.sheer_half_breadth.is_none() {
            return Err(format!(
                "{at}: no half-breadth at the sheer (sheer_half_breadth, or sheer_hb in the wide layout); without it the hull would stop at the top reading"
            ));
        }
        // Nothing between keel and sheer is a blank row only where the table reads a line: a
        // station above every waterline and inside every buttock (an overhang) has nothing to
        // read, and its section is the line from keel to sheer, with the sparse warning.
        let sheer_hb = st.sheer_half_breadth.unwrap_or(0.0);
        let could_read = lines
            .waterlines
            .iter()
            .any(|&z| z > st.keel_z && z < st.sheer_z)
            || lines.buttocks.iter().any(|&y| y > 0.0 && y < sheer_hb);
        if readings(st).is_empty() && could_read {
            return Err(format!(
                "{at}: no half-breadths, buttocks or chines between the keel and the sheer; the section there would be invented"
            ));
        }
    }
    // Each point with its chine number, if it is a chine.
    let mut pts: Vec<(Yz, Option<usize>)> = vec![((0.0, st.keel_z), None)];
    pts.extend(st.half_breadths.iter().map(|&(z, y)| ((y, z), None)));
    pts.extend(st.buttocks.iter().map(|&p| (p, None)));
    pts.extend(st.chines.iter().enumerate().map(|(k, &p)| (p, Some(k))));
    // A pointed end's sheer is on the centreline whether or not the table gives its half-breadth
    // (a printed table often leaves the stem's blank).
    match st.sheer_half_breadth {
        Some(y) => pts.push(((y, st.sheer_z), None)),
        None if on_centreline => pts.push(((0.0, st.sheer_z), None)),
        None => {}
    }
    if pts
        .iter()
        .any(|&((y, z), _)| y < 0.0 || !y.is_finite() || !z.is_finite())
    {
        return Err(format!("{at}: a half-breadth is negative"));
    }
    if on_centreline {
        for p in &mut pts {
            p.0 .0 = 0.0;
        }
    }
    if on_centreline {
        pts.sort_by(|a, b| a.0 .1.total_cmp(&b.0 .1).then(a.0 .0.total_cmp(&b.0 .0)));
    } else {
        // Seen from the centreline at the height of the widest reading, the readings go round in
        // order: below that height a section widens going up, above it (tumblehome) it narrows,
        // and a flared section is widest at its sheer, where the view then sits.
        let wide =
            pts.iter()
                .map(|(p, _)| *p)
                .fold((0.0, st.keel_z), |w, p| if p.0 > w.0 { p } else { w });
        // Seen from the keel line itself (a box whose bottom corner is widest), readings on the
        // bottom a hair above it would sort after the corner: look from a tenth of the depth up.
        let eye = wide.1.max(st.keel_z + 0.1 * (st.sheer_z - st.keel_z));
        let angle = |p: &Yz| p.0.atan2(eye - p.1);
        pts.sort_by(|a, b| {
            angle(&a.0)
                .total_cmp(&angle(&b.0))
                .then(a.0 .1.total_cmp(&b.0 .1))
                .then(a.0 .0.total_cmp(&b.0 .0))
        });
    }
    // One point where readings meet; a chine keeps its name.
    let mut merged: Vec<(Yz, Option<usize>)> = Vec::with_capacity(pts.len());
    for (p, tag) in pts {
        match merged.last_mut() {
            Some((q, qtag)) if (p.0 - q.0).hypot(p.1 - q.1) < SAME_POINT_M => match (*qtag, tag) {
                (Some(a), Some(b)) if !on_centreline => {
                    return Err(format!(
                        "{at}: chines {} and {} meet; chines must stay apart along the whole hull",
                        a.min(b) + 1,
                        a.max(b) + 1
                    ));
                }
                // Chines that run into a stem on the centreline: each keeps its row there.
                (Some(_), Some(_)) => merged.push((p, tag)),
                _ => *qtag = qtag.or(tag),
            },
            _ => merged.push((p, tag)),
        }
    }
    // Keep the keel first even when a reading sits on the centreline below it.
    if let Some(k) = merged
        .iter()
        .position(|(p, _)| p.0 == 0.0 && p.1 == st.keel_z)
    {
        let keel = merged.remove(k);
        merged.insert(0, keel);
    }
    if !on_centreline {
        // The sheer ends the section: a reading after it makes the section turn back on itself,
        // unless it is the sheer, rounded (a waterline at the sheer height, written to the
        // table's precision): within the slip limit it is taken as the sheer.
        let sheer = (st.sheer_half_breadth.unwrap_or(0.0), st.sheer_z);
        let from_sheer = |p: Yz| (p.0 - sheer.0).hypot(p.1 - sheer.1);
        while let Some(&(last, tag)) = merged.last() {
            let by = from_sheer(last);
            if by < SAME_POINT_M || tag.is_some() || by > slip_m {
                break;
            }
            merged.pop();
            if by > DISAGREE_M {
                warnings.push(FitWarning::PastSheer {
                    x: st.x,
                    y_m: last.0,
                    z_m: last.1,
                    by_m: by,
                });
            }
        }
        let (last, tag) = *merged.last().expect("the keel");
        if from_sheer(last) >= SAME_POINT_M {
            if tag.is_none() {
                *culprit = Some(last);
            }
            return Err(format!(
                "{at}: the reading y = {:.3} m at z = {:.3} m lies beyond the sheer: the section would turn back on itself; check the table (a section in two pieces, such as through a bulbous bow, is not supported)",
                last.0, last.1
            ));
        }
    }
    let plain: Vec<Yz> = merged.iter().map(|(p, _)| *p).collect();
    if !on_centreline {
        warnings.extend(check_agreement(st, &plain, &at, slip_m, culprit)?);
    }
    let mut pieces = vec![Vec::new()];
    let mut next = 0;
    for (i, (p, tag)) in merged.iter().enumerate() {
        pieces.last_mut().expect("a piece").push(*p);
        if let Some(k) = *tag {
            if k != next {
                return Err(format!(
                    "{at}: chine {} lies below chine {}; chines are numbered from the lowest",
                    next + 1,
                    k + 1
                ));
            }
            let at_an_end = i == 0 || i == merged.len() - 1;
            if at_an_end && !on_centreline {
                return Err(format!(
                    "{at}: chine {} lies on the keel or the sheer",
                    k + 1
                ));
            }
            next += 1;
            pieces.push(vec![*p]);
        }
    }
    if !on_centreline {
        check_outliers(&merged, &at, slip_m, culprit)?;
    }
    Ok(pieces)
}

/// Faces per piece, the same at every station, summing to `total`: each piece's mean share of
/// the girth over the stations that are not on the centreline, at least one face each.
fn allocate_faces(
    pieces: &[Vec<Vec<Yz>>],
    total: usize,
    collapsed: &dyn Fn(usize) -> bool,
) -> Result<Vec<usize>, String> {
    let m = pieces[0].len();
    if total < m {
        return Err(format!("{} chines need at least {} rows", m - 1, m + 1));
    }
    let mut share = vec![0.0; m];
    for (i, pc) in pieces.iter().enumerate() {
        let girth: Vec<f64> = pc.iter().map(|p| arc_length(p)).collect();
        let sum: f64 = girth.iter().sum();
        if collapsed(i) || sum <= 0.0 {
            continue;
        }
        for (s, g) in share.iter_mut().zip(&girth) {
            *s += g / sum;
        }
    }
    let sum: f64 = share.iter().sum();
    if sum <= 0.0 {
        share = vec![1.0; m];
    }
    let sum: f64 = share.iter().sum();
    let mut faces: Vec<usize> = share
        .iter()
        .map(|s| ((total as f64 * s / sum).round() as usize).max(1))
        .collect();
    while faces.iter().sum::<usize>() > total {
        let k = (0..m)
            .filter(|&k| faces[k] > 1)
            .max_by_key(|&k| faces[k])
            .expect("a piece with more than one face");
        faces[k] -= 1;
    }
    while faces.iter().sum::<usize>() < total {
        let k = (0..m)
            .max_by(|&a, &b| (share[a] / faces[a] as f64).total_cmp(&(share[b] / faces[b] as f64)))
            .expect("a piece");
        faces[k] += 1;
    }
    Ok(faces)
}

fn arc_length(poly: &[Yz]) -> f64 {
    poly.windows(2)
        .map(|w| (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1))
        .sum()
}

/// Each waterline reading must be the outermost crossing at its height, and each buttock reading
/// the lowest at its offset, of the polyline through all the readings. A reading that is not is a
/// slip in the table (or a table this fit cannot read), and fitting it would bury the slip in a
/// fair-looking hull.
fn check_agreement(
    st: &StationOffsets,
    pts: &[Yz],
    at: &str,
    slip_m: f64,
    culprit: &mut Option<Yz>,
) -> Result<Vec<FitWarning>, String> {
    let mut found = Vec::new();
    let mut note = |line, at_m, reading_m, by_m| {
        found.push(FitWarning::Disagreement {
            x: st.x,
            line,
            at_m,
            reading_m,
            by_m,
        })
    };
    for &(z, y) in &st.half_breadths {
        let out = crossings(pts, |p| p.1 - z, |a, b, t| a.0 + (b.0 - a.0) * t)
            .fold(f64::NEG_INFINITY, f64::max);
        if out > y + DISAGREE_M {
            if out - y <= slip_m {
                note(Line::Waterline, z, y, out - y);
                continue;
            }
            *culprit = Some((y, z));
            return Err(format!(
                "{at}: the waterline at {z:.3} m gives half-breadth {y:.3} m, but the other offsets put the hull out to {out:.3} m there; check the table (a section in two pieces, such as through a bulbous bow, is not supported)"
            ));
        }
    }
    for &(y, z) in &st.buttocks {
        let low = crossings(pts, |p| p.0 - y, |a, b, t| a.1 + (b.1 - a.1) * t)
            .fold(f64::INFINITY, f64::min);
        if low < z - DISAGREE_M {
            if z - low <= slip_m {
                note(Line::Buttock, y, z, z - low);
                continue;
            }
            *culprit = Some((y, z));
            return Err(format!(
                "{at}: the buttock at {y:.3} m gives height {z:.3} m, but the other offsets put the hull down to {low:.3} m there; check the table (a section in two pieces, such as through a bulbous bow, is not supported)"
            ));
        }
    }
    Ok(found)
}

/// Refuse a reading that juts out from its neighbours: further off the chord between the readings
/// either side of it than that chord is long, and further than a slip (`slip_m`). That is a slip
/// such as 4.8 typed for 0.48, which [`check_agreement`] does not see when it lies outside the hull
/// with no reading beyond it; a corner of the section, even a right angle, lies off its chord by at
/// most half the chord. The keel, the chines and the sheer end the pieces and are not judged.
fn check_outliers(
    pts: &[(Yz, Option<usize>)],
    at: &str,
    slip_m: f64,
    culprit: &mut Option<Yz>,
) -> Result<(), String> {
    for k in 1..pts.len().saturating_sub(1) {
        if pts[k].1.is_some() {
            continue;
        }
        let (a, (y, z), b) = (pts[k - 1].0, pts[k].0, pts[k + 1].0);
        let chord = (b.0 - a.0).hypot(b.1 - a.1);
        let off = distance_to_segment((y, z), a, b);
        if off > slip_m && off > chord {
            *culprit = Some((y, z));
            return Err(format!(
                "{at}: the reading y = {y:.3} m at z = {z:.3} m juts {:.0} mm out of the section its neighbours draw; check the table",
                off * 1000.0
            ));
        }
    }
    Ok(())
}

/// Distance from `p` to the segment `a`–`b`.
fn distance_to_segment(p: Yz, a: Yz, b: Yz) -> f64 {
    let (dy, dz) = (b.0 - a.0, b.1 - a.1);
    let len2 = dy * dy + dz * dz;
    let t = if len2 > 0.0 {
        (((p.0 - a.0) * dy + (p.1 - a.1) * dz) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (p.0 - a.0 - t * dy).hypot(p.1 - a.1 - t * dz)
}

/// Where the polyline `pts` crosses the level `f = 0`, as `value(a, b, t)`.
fn crossings<'a>(
    pts: &'a [Yz],
    f: impl Fn(&Yz) -> f64 + 'a,
    value: impl Fn(&Yz, &Yz, f64) -> f64 + 'a,
) -> impl Iterator<Item = f64> + 'a {
    pts.windows(2).filter_map(move |w| {
        let (fa, fb) = (f(&w[0]), f(&w[1]));
        if fa == fb {
            return (fa == 0.0).then(|| value(&w[0], &w[1], 0.0).max(value(&w[0], &w[1], 1.0)));
        }
        let t = fa / (fa - fb);
        (0.0..=1.0).contains(&t).then(|| value(&w[0], &w[1], t))
    })
}

/// A centripetal Catmull-Rom curve through `pts`, densely sampled. Two points give a line.
fn smooth(pts: &[Yz]) -> Vec<Yz> {
    if pts.len() < 3 {
        return pts.to_vec();
    }
    let m = pts.len();
    let get = |i: isize| -> Yz {
        if i < 0 {
            // Reflect the second point through the first.
            (2.0 * pts[0].0 - pts[1].0, 2.0 * pts[0].1 - pts[1].1)
        } else if i as usize >= m {
            (
                2.0 * pts[m - 1].0 - pts[m - 2].0,
                2.0 * pts[m - 1].1 - pts[m - 2].1,
            )
        } else {
            pts[i as usize]
        }
    };
    let knot = |a: Yz, b: Yz| (a.0 - b.0).hypot(a.1 - b.1).sqrt().max(1e-12);
    let mut out = vec![pts[0]];
    for i in 0..m - 1 {
        let (p0, p1, p2, p3) = (
            get(i as isize - 1),
            get(i as isize),
            get(i as isize + 1),
            get(i as isize + 2),
        );
        let t0 = 0.0;
        let t1 = t0 + knot(p0, p1);
        let t2 = t1 + knot(p1, p2);
        let t3 = t2 + knot(p2, p3);
        let lerp = |a: Yz, b: Yz, ta: f64, tb: f64, t: f64| -> Yz {
            let w = (t - ta) / (tb - ta);
            (a.0 + (b.0 - a.0) * w, a.1 + (b.1 - a.1) * w)
        };
        for k in 1..=SAMPLES_PER_SPAN {
            let t = t1 + (t2 - t1) * k as f64 / SAMPLES_PER_SPAN as f64;
            let a1 = lerp(p0, p1, t0, t1, t);
            let a2 = lerp(p1, p2, t1, t2, t);
            let a3 = lerp(p2, p3, t2, t3, t);
            let b1 = lerp(a1, a2, t0, t2, t);
            let b2 = lerp(a2, a3, t1, t3, t);
            out.push(lerp(b1, b2, t1, t2, t));
        }
    }
    out
}

/// `n` points spread evenly by arc length along the polyline, ends included.
fn resample(poly: &[Yz], n: usize) -> Vec<Yz> {
    let mut acc = vec![0.0];
    for w in poly.windows(2) {
        acc.push(acc[acc.len() - 1] + (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1));
    }
    let total = acc[acc.len() - 1];
    if poly.len() < 2 || total <= 0.0 {
        return vec![poly[0]; n];
    }
    (0..n)
        .map(|k| {
            let s = total * k as f64 / (n - 1) as f64;
            let i = acc.partition_point(|&a| a <= s).clamp(1, poly.len() - 1);
            let span = acc[i] - acc[i - 1];
            let t = if span > 0.0 {
                ((s - acc[i - 1]) / span).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let (a, b) = (poly[i - 1], poly[i]);
            (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t)
        })
        .collect()
}

/// A column on the centreline along an end profile `(z, x)` that reaches beyond the end station,
/// its rows at heights spread as the end station's are.
fn profile_column(
    profile: &[(f64, f64)],
    end: &StationOffsets,
    end_column: &[Vec3],
    forward: bool,
) -> Option<Vec<Vec3>> {
    if profile.len() < 2 {
        return None;
    }
    let beyond = if forward {
        profile
            .iter()
            .map(|p| p.1 - end.x)
            .fold(f64::NEG_INFINITY, f64::max)
    } else {
        profile
            .iter()
            .map(|p| end.x - p.1)
            .fold(f64::NEG_INFINITY, f64::max)
    };
    if beyond <= PROFILE_REACH_M {
        return None;
    }
    let (z0, z1) = (profile[0].0, profile[profile.len() - 1].0);
    let x_at = |z: f64| -> f64 {
        let i = profile
            .partition_point(|p| p.0 <= z)
            .clamp(1, profile.len() - 1);
        let (a, b) = (profile[i - 1], profile[i]);
        if b.0 > a.0 {
            let t = ((z - a.0) / (b.0 - a.0)).clamp(0.0, 1.0);
            a.1 + (b.1 - a.1) * t
        } else {
            a.1
        }
    };
    let depth = end.sheer_z - end.keel_z;
    Some(
        end_column
            .iter()
            .map(|p| {
                let f = ((p.z - end.keel_z) / depth).clamp(0.0, 1.0);
                let z = z0 + f * (z1 - z0);
                Vec3::new(x_at(z), 0.0, z)
            })
            .collect(),
    )
}

/// Progressive iterative approximation: move each control point by the gap between its target
/// and its refined vertex until the gaps are small. Returns the passes made and the last gap.
fn correct(s: &mut Surface, targets: &[Option<Vec3>], opts: &FitOptions) -> (usize, f64) {
    let (lo, hi) = s.extents();
    let tol = 1e-5 * (hi.x - lo.x).max(1e-3);
    let mut best: (f64, Vec<Vec3>) = (f64::INFINITY, Vec::new());
    let mut passes = 0;
    loop {
        let m = evaluate(s, opts.subdivision);
        let gap = targets
            .iter()
            .enumerate()
            .filter_map(|(k, t)| t.map(|t| (t - m.verts[k]).length()))
            .fold(0.0, f64::max);
        if gap < best.0 {
            best = (gap, s.points.iter().map(|p| p.p).collect());
        }
        if gap < tol || passes >= opts.max_passes {
            break;
        }
        for (k, t) in targets.iter().enumerate() {
            if let Some(t) = t {
                let p = &mut s.points[k].p;
                *p += *t - m.verts[k];
                // A half model: the centreline stays on it, and nothing crosses it.
                p.y = if t.y == 0.0 { 0.0 } else { p.y.max(0.0) };
            }
        }
        passes += 1;
    }
    for (p, b) in s.points.iter_mut().zip(&best.1) {
        p.p = *b;
    }
    (passes, best.0)
}

/// Each reading's distance to the fitted section at its station, on the refined mesh.
fn measure(
    s: &Surface,
    table: &OffsetsTable,
    opts: &FitOptions,
    passes: usize,
    vertex_gap_m: f64,
    collapsed: &dyn Fn(usize) -> bool,
) -> FitReport {
    let hull = Hull::new(s, opts.subdivision);
    let last = table.stations.len() - 1;
    let mut stations = Vec::with_capacity(table.stations.len());
    let mut warnings = Vec::new();
    let (mut worst_m, mut sum, mut count) = (0.0_f64, 0.0, 0usize);
    for (i, st) in table.stations.iter().enumerate() {
        if collapsed(i) {
            stations.push(StationFit {
                x: st.x,
                points: 0,
                worst_m: 0.0,
                mean_m: 0.0,
            });
            continue;
        }
        let pts = readings(st);
        if pts.len() < 3 {
            warnings.push(FitWarning::SparseStation {
                x: st.x,
                points: pts.len(),
            });
        }
        // A plane lying in a transom face has no section: cut 1 mm inside.
        let x = match i {
            0 => st.x + 1e-3,
            i if i == last => st.x - 1e-3,
            _ => st.x,
        };
        let (_, polys) = station_polygons(&hull, x);
        let (mut w, mut sm) = (0.0_f64, 0.0);
        for &(y, z) in &pts {
            let d = distance_to(&polys, y, z);
            w = w.max(d);
            sm += d;
        }
        worst_m = worst_m.max(w);
        sum += sm;
        count += pts.len();
        stations.push(StationFit {
            x: st.x,
            points: pts.len(),
            worst_m: w,
            mean_m: if pts.is_empty() {
                0.0
            } else {
                sm / pts.len() as f64
            },
        });
    }
    FitReport {
        stations,
        worst_m,
        mean_m: if count > 0 { sum / count as f64 } else { 0.0 },
        passes,
        vertex_gap_m,
        keel_below_table_m: 0.0,
        warnings,
    }
}

/// Distance in the section plane from `(y, z)` to the nearest edge of the polylines.
fn distance_to(polys: &[Vec<Vec3>], y: f64, z: f64) -> f64 {
    let mut best = f64::INFINITY;
    for p in polys {
        let n = p.len();
        for i in 0..n {
            let (a, b) = (p[i], p[(i + 1) % n]);
            let (dy, dz) = (b.y - a.y, b.z - a.z);
            let l2 = dy * dy + dz * dz;
            let t = if l2 > 0.0 {
                (((y - a.y) * dy + (z - a.z) * dz) / l2).clamp(0.0, 1.0)
            } else {
                0.0
            };
            best = best.min((a.y + t * dy - y).hypot(a.z + t * dz - z));
        }
    }
    best
}
