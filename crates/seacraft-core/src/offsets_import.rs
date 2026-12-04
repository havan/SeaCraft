//! Reading a table of offsets: the printed drawing-office table, typed into a CSV file, or the one
//! `seacraft offsets --csv` writes.
//!
//! Datum (see `skills/seacraft-hull-numerics/SKILL.md`): `x` forward, `y` starboard, `z` up. Heights
//! in a table are measured from its **baseline**, a model `z` the file gives (`baseline`, default 0);
//! everything [`parse`] returns is in model metres. An empty cell or `-` means the station does not
//! reach that waterline, buttock or chine: it is left out, never read as 0, which would put a false
//! knuckle on the centreline.
//!
//! Two layouts, told apart by the first line that is neither blank nor a `#` comment:
//!
//! * **Long** (`kind,station_x,ordinate,value`), one reading per row, in metres. This is what
//!   `seacraft offsets --csv` writes. Kinds: `baseline` (value: its model `z`, anywhere in the
//!   file); `keel_height`, `sheer_height` (value: model `z` at the station);
//!   `sheer_half_breadth`; `half_breadth` (ordinate: waterline height above the baseline, value:
//!   `y`); `buttock_height` (ordinate: buttock `y`, value: model `z`); `chine_half_breadth` and
//!   `chine_height` (ordinate: chine number, 1 the lowest; value: `y` or model `z`); `stem` and
//!   `stern` (ordinate: height above the baseline, value: `x` of that end's profile on the
//!   centreline; no station).
//! * **Wide**, what a person types from a printed table, and what the Offsets view copies
//!   ([`crate::offsets::csv_wide`]): optional `baseline,<v>` and
//!   `units,<m|mm|ft|ft-in-8>` rows, then a header whose first cell is `station_x` and whose other
//!   cells are `keel`, `sheer`, `sheer_hb`, `wl:<height>`, `bt:<offset>`, `ch<n>:y` and `ch<n>:z`,
//!   in any order, then one row per station. In this layout `keel`, `sheer`, `bt:` and `ch<n>:z`
//!   cells are heights above the baseline, as a printed table gives them. A row whose first cell is `stem` or `stern` gives
//!   that end's profile: the `x` under each `wl:` column at that waterline, and under `keel` and
//!   `sheer` the `x` at the keel and sheer heights of the station nearest that end. Every length,
//!   headers included, is in the file's unit; `ft-in-8` cells are written `F-I-E` (feet, inches,
//!   eighths, with a trailing `+` for a sixteenth more) as printed American tables are, and a plain
//!   number in that unit is feet.
//!
//! Every station must give a keel and a sheer height. A table with chines must give every chine
//! at every station: chines that end partway along the hull are not supported yet.

use std::collections::BTreeMap;

use serde::Serialize;

/// One station of an imported table, in model metres.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StationOffsets {
    /// Station position, model `x`.
    pub x: f64,
    /// Height of the keel (the section's lowest point on the centreline), model `z`.
    pub keel_z: f64,
    /// Height of the sheer (deck edge), model `z`.
    pub sheer_z: f64,
    /// Half-breadth at the sheer, when the table gives it.
    pub sheer_half_breadth: Option<f64>,
    /// `(model z, y)` on the waterlines the station reaches, `z` ascending.
    pub half_breadths: Vec<(f64, f64)>,
    /// `(y, model z)` on the buttocks the station reaches, `y` ascending.
    pub buttocks: Vec<(f64, f64)>,
    /// `(y, model z)` of each hard chine, chine 1 (the lowest) first.
    pub chines: Vec<(f64, f64)>,
}

/// A table of offsets, every length in model metres.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OffsetsTable {
    /// Stations, `x` ascending and unique.
    pub stations: Vec<StationOffsets>,
    /// The forward end's profile on the centreline: `(model z, x)`, `z` ascending.
    pub stem: Vec<(f64, f64)>,
    /// The aft end's profile on the centreline: `(model z, x)`, `z` ascending.
    pub stern: Vec<(f64, f64)>,
    /// The drawing's keel, model z, once a station holding it was left out
    /// ([`crate::offsets_fit::leave_out`]): drafts on the drawing are measured from it. `None`
    /// means the lowest keel among the stations.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keel_datum: Option<f64>,
}

impl OffsetsTable {
    /// The keel a draft on the drawing is measured from, model z: [`OffsetsTable::keel_datum`],
    /// else the lowest keel among the stations.
    pub fn keel_z(&self) -> f64 {
        self.keel_datum.unwrap_or_else(|| {
            self.stations
                .iter()
                .map(|st| st.keel_z)
                .fold(f64::INFINITY, f64::min)
        })
    }
}

/// The two CSV layouts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    /// One reading per row: `kind,station_x,ordinate,value`.
    Long,
    /// One station per row, a column per waterline, buttock and chine.
    Wide,
}

/// Read a table, telling the layout from its header.
pub fn parse(text: &str) -> Result<OffsetsTable, String> {
    let first = content_lines(text)
        .next()
        .map(|(_, l)| cells(l)[0].to_ascii_lowercase());
    let layout = match first.as_deref() {
        Some("kind") => Layout::Long,
        _ => Layout::Wide,
    };
    parse_layout(text, layout)
}

/// Read a table in the given layout.
pub fn parse_layout(text: &str, layout: Layout) -> Result<OffsetsTable, String> {
    match layout {
        Layout::Long => parse_long(text),
        Layout::Wide => parse_wide(text),
    }
}

/// Lines that carry data, numbered from 1 as an editor shows them.
fn content_lines(text: &str) -> impl Iterator<Item = (usize, &str)> {
    text.lines().enumerate().filter_map(|(i, l)| {
        // A spreadsheet's "CSV UTF-8" starts with a byte-order mark.
        let l = l.trim_start_matches('\u{feff}').trim();
        // A row of empty cells is a spreadsheet's blank line.
        let blank = l.chars().all(|c| c == ',' || c.is_whitespace());
        (!blank && !l.starts_with('#')).then_some((i + 1, l))
    })
}

/// The cells of a line, without the empty cells a spreadsheet pads short rows with, nor the
/// quotes a spreadsheet may put round every cell.
fn cells(line: &str) -> Vec<&str> {
    fn unquote(c: &str) -> &str {
        let c = c.trim();
        match c.strip_prefix('"').and_then(|r| r.strip_suffix('"')) {
            Some(inner) => inner.trim(),
            None => c,
        }
    }
    let mut c: Vec<&str> = line.split(',').map(unquote).collect();
    while c.len() > 1 && c.last().is_some_and(|l| l.is_empty()) {
        c.pop();
    }
    c
}

/// An empty cell or `-`: not reached.
fn is_blank(cell: &str) -> bool {
    cell.is_empty() || cell == "-"
}

/// A station's readings as they are gathered, before the checks.
#[derive(Default)]
struct Partial {
    keel: Option<f64>,
    sheer: Option<f64>,
    sheer_hb: Option<f64>,
    /// `(height above the baseline, y)`.
    half_breadths: Vec<(f64, f64)>,
    buttocks: Vec<(f64, f64)>,
    /// Chine number to `(y, z)`, either may be missing.
    chines: BTreeMap<usize, (Option<f64>, Option<f64>)>,
}

/// What a missing keel or sheer is called in the layout's own words.
struct Names {
    keel: &'static str,
    sheer: &'static str,
    hint: &'static str,
}

const LONG_NAMES: Names = Names {
    keel: "keel_height",
    sheer: "sheer_height",
    hint: "; a table written by `seacraft offsets --csv` from this version has one",
};
const WIDE_NAMES: Names = Names {
    keel: "keel",
    sheer: "sheer",
    hint: "",
};

/// Check the gathered stations and put them in model metres.
fn finish(
    partials: Vec<(f64, Partial)>,
    baseline: f64,
    stem: Vec<(f64, f64)>,
    stern: Vec<(f64, f64)>,
    names: &Names,
) -> Result<OffsetsTable, String> {
    if partials.is_empty() {
        return Err("the table has no stations".into());
    }
    let chine_numbers: Vec<usize> = {
        let mut n: Vec<usize> = partials
            .iter()
            .flat_map(|(_, p)| p.chines.keys().copied())
            .collect();
        n.sort_unstable();
        n.dedup();
        n
    };
    let mut stations = Vec::with_capacity(partials.len());
    for (x, p) in partials {
        let at = format!("station x = {x:.3}");
        let keel_z = p
            .keel
            .ok_or_else(|| format!("{at}: no {} given{}", names.keel, names.hint))?;
        let sheer_z = p
            .sheer
            .ok_or_else(|| format!("{at}: no {} given{}", names.sheer, names.hint))?;
        let mut chines = Vec::with_capacity(chine_numbers.len());
        for n in &chine_numbers {
            match p.chines.get(n) {
                Some((Some(y), Some(z))) => chines.push((*y, *z)),
                _ => {
                    return Err(format!(
                        "{at}: chine {n} is missing; chines that end partway along the hull are not supported"
                    ))
                }
            }
        }
        let mut half_breadths: Vec<(f64, f64)> = p
            .half_breadths
            .iter()
            .map(|&(h, y)| (baseline + h, y))
            .collect();
        half_breadths.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut buttocks = p.buttocks;
        buttocks.sort_by(|a, b| a.0.total_cmp(&b.0));
        stations.push(StationOffsets {
            x,
            keel_z,
            sheer_z,
            sheer_half_breadth: p.sheer_hb,
            half_breadths,
            buttocks,
            chines,
        });
    }
    stations.sort_by(|a, b| a.x.total_cmp(&b.x));
    // Each cell is a finite number; one added to the baseline may not be.
    for st in &stations {
        let lengths = [st.keel_z, st.sheer_z]
            .into_iter()
            .chain(st.half_breadths.iter().flat_map(|&(a, b)| [a, b]))
            .chain(st.buttocks.iter().flat_map(|&(a, b)| [a, b]))
            .chain(st.chines.iter().flat_map(|&(a, b)| [a, b]));
        if lengths.into_iter().any(|v| !v.is_finite()) {
            return Err(format!(
                "station x = {:.3}: a length is too large once the baseline is added",
                st.x
            ));
        }
    }
    if stem
        .iter()
        .chain(&stern)
        .any(|&(z, x)| !z.is_finite() || !x.is_finite())
    {
        return Err("a stem or stern height is too large once the baseline is added".into());
    }
    let by_z = |mut v: Vec<(f64, f64)>| {
        v.sort_by(|a, b| a.0.total_cmp(&b.0));
        v
    };
    Ok(OffsetsTable {
        stations,
        stem: by_z(stem),
        stern: by_z(stern),
        keel_datum: None,
    })
}

fn number(cell: &str, line: usize, what: &str) -> Result<f64, String> {
    cell.parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
        .ok_or_else(|| format!("line {line}: {what} `{cell}` is not a number"))
}

fn parse_long(text: &str) -> Result<OffsetsTable, String> {
    let mut lines = content_lines(text);
    match lines.next() {
        Some((_, h))
            if cells(&h.to_ascii_lowercase()) == ["kind", "station_x", "ordinate", "value"] => {}
        Some((n, h)) => {
            return Err(format!(
                "line {n}: expected the header kind,station_x,ordinate,value, found `{h}`"
            ))
        }
        None => return Err("the table has no stations".into()),
    }
    let mut baseline = 0.0;
    let mut partials: Vec<(f64, Partial)> = Vec::new();
    let (mut stem, mut stern) = (Vec::new(), Vec::new());
    // Profile rows wait for the baseline, which may come later in the file.
    let mut profile_rows: Vec<(bool, f64, f64)> = Vec::new();
    for (n, line) in lines {
        let mut c = cells(line);
        if c.len() > 4 {
            return Err(format!("line {n}: expected 4 cells, found {}", c.len()));
        }
        // Cells a spreadsheet left off the end are empty.
        c.resize(4, "");
        let kind = c[0].to_ascii_lowercase();
        if is_blank(c[3]) {
            continue;
        }
        let value = number(c[3], n, "value")?;
        match kind.as_str() {
            "baseline" => {
                baseline = value;
                continue;
            }
            "stem" | "stern" => {
                let h = number(c[2], n, "height")?;
                profile_rows.push((kind == "stem", h, value));
                continue;
            }
            _ => {}
        }
        let x = number(c[1], n, "station_x")?;
        let i = match partials.iter().position(|(px, _)| (px - x).abs() < 1e-9) {
            Some(i) => i,
            None => {
                partials.push((x, Partial::default()));
                partials.len() - 1
            }
        };
        let p = &mut partials[i].1;
        match kind.as_str() {
            "keel_height" => p.keel = Some(value),
            "sheer_height" => p.sheer = Some(value),
            "sheer_half_breadth" => p.sheer_hb = Some(value),
            "half_breadth" => p.half_breadths.push((number(c[2], n, "waterline")?, value)),
            "buttock_height" => p.buttocks.push((number(c[2], n, "buttock")?, value)),
            "chine_half_breadth" | "chine_height" => {
                let k = c[2]
                    .parse::<usize>()
                    .ok()
                    .filter(|k| *k >= 1)
                    .ok_or_else(|| format!("line {n}: chine number `{}` is not 1, 2, ...", c[2]))?;
                let e = p.chines.entry(k).or_default();
                if kind == "chine_half_breadth" {
                    e.0 = Some(value);
                } else {
                    e.1 = Some(value);
                }
            }
            _ => return Err(format!("line {n}: unknown kind `{}`", c[0])),
        }
    }
    for (is_stem, h, x) in profile_rows {
        let v = if is_stem { &mut stem } else { &mut stern };
        v.push((baseline + h, x));
    }
    finish(partials, baseline, stem, stern, &LONG_NAMES)
}

/// A length unit of the wide layout.
#[derive(Clone, Copy)]
enum Unit {
    Metre,
    Millimetre,
    Foot,
    FtIn8,
}

impl Unit {
    fn parse(cell: &str, line: usize) -> Result<Self, String> {
        match cell.to_ascii_lowercase().as_str() {
            "m" => Ok(Unit::Metre),
            "mm" => Ok(Unit::Millimetre),
            "ft" => Ok(Unit::Foot),
            "ft-in-8" => Ok(Unit::FtIn8),
            _ => Err(format!(
                "line {line}: unknown unit `{cell}` (m, mm, ft or ft-in-8)"
            )),
        }
    }

    /// A length in this unit, in metres.
    fn length(self, cell: &str, line: usize) -> Result<f64, String> {
        match self {
            Unit::Metre => number(cell, line, "length"),
            Unit::Millimetre => Ok(number(cell, line, "length")? * 0.001),
            Unit::Foot => Ok(number(cell, line, "length")? * 0.3048),
            // A plain number is feet (`1e-3` too), before it is split at `-`.
            Unit::FtIn8 if number(cell, line, "length").is_ok() => {
                Ok(number(cell, line, "length")? * 0.3048)
            }
            Unit::FtIn8 => {
                let (sign, body) = match cell.strip_prefix('-') {
                    Some(rest) => (-1.0, rest),
                    None => (1.0, cell),
                };
                let parts: Vec<&str> = body.split('-').collect();
                if parts.len() > 3 || parts.iter().any(|p| p.is_empty()) {
                    return Err(format!("line {line}: `{cell}` is not feet-inches-eighths"));
                }
                let mut v = [0.0; 3];
                for (k, (slot, p)) in v.iter_mut().zip(&parts).enumerate() {
                    // `5+` in the eighths is five eighths and a sixteenth.
                    let (p, plus) = match p.strip_suffix('+') {
                        Some(rest) if k == 2 => (rest, 0.5),
                        _ => (*p, 0.0),
                    };
                    *slot = number(p, line, "length")? + plus;
                }
                if parts.len() == 1 {
                    return Ok(sign * v[0] * 0.3048);
                }
                Ok(sign * (v[0] * 12.0 + v[1] + v[2] / 8.0) * 0.0254)
            }
        }
    }
}

/// A wide-layout column.
#[derive(Clone, Copy, PartialEq)]
enum Column {
    Keel,
    Sheer,
    SheerHb,
    /// A waterline at this height above the baseline (m).
    Waterline(f64),
    /// A buttock at this offset (m).
    Buttock(f64),
    ChineY(usize),
    ChineZ(usize),
}

fn column(cell: &str, unit: Unit, line: usize) -> Result<Column, String> {
    let lower = cell.to_ascii_lowercase();
    let chine = |rest: &str| -> Option<(usize, bool)> {
        let (k, axis) = rest.split_once(':')?;
        let k = k.parse::<usize>().ok().filter(|k| *k >= 1)?;
        match axis {
            "y" => Some((k, true)),
            "z" => Some((k, false)),
            _ => None,
        }
    };
    Ok(match lower.as_str() {
        "keel" => Column::Keel,
        "sheer" => Column::Sheer,
        "sheer_hb" => Column::SheerHb,
        _ => {
            if let Some(h) = lower.strip_prefix("wl:") {
                Column::Waterline(unit.length(h.trim(), line)?)
            } else if let Some(b) = lower.strip_prefix("bt:") {
                Column::Buttock(unit.length(b.trim(), line)?)
            } else if let Some((k, is_y)) = lower.strip_prefix("ch").and_then(chine) {
                if is_y {
                    Column::ChineY(k)
                } else {
                    Column::ChineZ(k)
                }
            } else {
                return Err(format!(
                    "line {line}: unknown column `{cell}` (keel, sheer, sheer_hb, wl:<height>, bt:<offset>, ch<n>:y, ch<n>:z)"
                ));
            }
        }
    })
}

fn parse_wide(text: &str) -> Result<OffsetsTable, String> {
    let mut lines = content_lines(text);
    let mut unit = Unit::Metre;
    let mut baseline_cell: Option<(usize, String)> = None;
    let header = loop {
        let Some((n, line)) = lines.next() else {
            return Err("the table has no stations".into());
        };
        let c = cells(line);
        match c[0].to_ascii_lowercase().as_str() {
            "station_x" => break (n, c.iter().map(|s| s.to_string()).collect::<Vec<_>>()),
            "units" if c.len() == 2 => unit = Unit::parse(c[1], n)?,
            "baseline" if c.len() == 2 => baseline_cell = Some((n, c[1].to_string())),
            // The Offsets view's display table, which SeaCraft 0.8.0 copied.
            "x (m)" => {
                return Err(format!(
                    "line {n}: this is the table the Offsets view showed, without the sheer or the ends; copy it again from the Offsets view, which now copies it in the layout read here"
                ))
            }
            _ => {
                return Err(format!(
                    "line {n}: expected `baseline,<value>`, `units,<unit>` or the header starting station_x"
                ))
            }
        }
    };
    let baseline = match &baseline_cell {
        Some((n, cell)) => unit.length(cell, *n)?,
        None => 0.0,
    };
    let columns: Vec<Column> = header
        .1
        .iter()
        .skip(1)
        .map(|c| column(c, unit, header.0))
        .collect::<Result<_, _>>()?;
    // One column a measurement: two would leave the reading to their order.
    for (i, a) in columns.iter().enumerate() {
        if let Some(j) = columns[..i].iter().position(|b| b == a) {
            return Err(format!(
                "line {}: `{}` and `{}` give the same measurement twice",
                header.0,
                header.1[j + 1],
                header.1[i + 1]
            ));
        }
    }

    let mut partials: Vec<(f64, Partial)> = Vec::new();
    let mut profile_rows: Vec<(bool, usize, Vec<String>)> = Vec::new();
    for (n, line) in lines {
        let c = cells(line);
        if c.len() > columns.len() + 1 {
            return Err(format!(
                "line {n}: {} cells, the header has {}",
                c.len(),
                columns.len() + 1
            ));
        }
        let first = c[0].to_ascii_lowercase();
        if first == "stem" || first == "stern" {
            profile_rows.push((
                first == "stem",
                n,
                c.iter().map(|s| s.to_string()).collect(),
            ));
            continue;
        }
        let x = unit.length(c[0], n)?;
        if partials.iter().any(|(px, _)| (px - x).abs() < 1e-9) {
            return Err(format!("line {n}: station x = {x:.3} appears twice"));
        }
        let mut p = Partial::default();
        for (col, cell) in columns.iter().zip(c.iter().skip(1)) {
            if is_blank(cell) {
                continue;
            }
            let v = unit.length(cell, n)?;
            match *col {
                Column::Keel => p.keel = Some(baseline + v),
                Column::Sheer => p.sheer = Some(baseline + v),
                Column::SheerHb => p.sheer_hb = Some(v),
                Column::Waterline(h) => p.half_breadths.push((h, v)),
                Column::Buttock(b) => p.buttocks.push((b, baseline + v)),
                Column::ChineY(k) => p.chines.entry(k).or_default().0 = Some(v),
                Column::ChineZ(k) => p.chines.entry(k).or_default().1 = Some(baseline + v),
            }
        }
        partials.push((x, p));
    }

    // Profile rows read the keel and sheer heights of the station nearest their end.
    let (mut stem, mut stern) = (Vec::new(), Vec::new());
    for (is_stem, n, c) in profile_rows {
        let end = if is_stem {
            partials.iter().max_by(|a, b| a.0.total_cmp(&b.0))
        } else {
            partials.iter().min_by(|a, b| a.0.total_cmp(&b.0))
        };
        let out = if is_stem { &mut stem } else { &mut stern };
        for (col, cell) in columns.iter().zip(c.iter().skip(1)) {
            if is_blank(cell) {
                continue;
            }
            let x = unit.length(cell, n)?;
            let z = match *col {
                Column::Waterline(h) => baseline + h,
                Column::Keel | Column::Sheer => {
                    let p = end.map(|(_, p)| p);
                    let z = if matches!(col, Column::Keel) {
                        p.and_then(|p| p.keel)
                    } else {
                        p.and_then(|p| p.sheer)
                    };
                    z.ok_or_else(|| {
                        format!("line {n}: no station with a keel and sheer height to place this profile point on")
                    })?
                }
                _ => {
                    return Err(format!(
                        "line {n}: a {} row gives x only under keel, sheer and wl: columns",
                        if is_stem { "stem" } else { "stern" }
                    ))
                }
            };
            out.push((z, x));
        }
    }
    finish(partials, baseline, stem, stern, &WIDE_NAMES)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Dyadic numbers, so the long and wide forms agree bit for bit.
    const LONG: &str = "kind,station_x,ordinate,value
baseline,,,0.25
keel_height,1.0,,0.25
sheer_height,1.0,,1.25
sheer_half_breadth,1.0,,0.5
half_breadth,1.0,0.25,0.3125
half_breadth,1.0,0.5,0.375
buttock_height,1.0,0.125,0.3125
keel_height,2.0,,0.375
sheer_height,2.0,,1.125
sheer_half_breadth,2.0,,0.4375
half_breadth,2.0,0.25,0.28125
half_breadth,2.0,0.5,0.34375
buttock_height,2.0,0.125,0.34375
";

    /// The same table typed wide: heights above the baseline.
    const WIDE: &str = "# the same table, typed
baseline,0.25
units,m
station_x,keel,sheer,sheer_hb,wl:0.25,wl:0.5,bt:0.125
1.0,0,1.0,0.5,0.3125,0.375,0.0625
2.0,0.125,0.875,0.4375,0.28125,0.34375,0.09375
";

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-12
    }

    #[test]
    fn long_layout_reads_what_offsets_csv_writes() {
        let t = parse(LONG).unwrap();
        assert_eq!(t.stations.len(), 2);
        let s = &t.stations[0];
        assert!(close(s.x, 1.0) && close(s.keel_z, 0.25) && close(s.sheer_z, 1.25));
        assert_eq!(s.sheer_half_breadth, Some(0.5));
        assert_eq!(s.half_breadths[0], (0.5, 0.3125));
        assert_eq!(s.buttocks[0], (0.125, 0.3125));
    }

    #[test]
    fn wide_layout_matches_long() {
        assert_eq!(parse(WIDE).unwrap(), parse(LONG).unwrap());
    }

    #[test]
    fn dash_and_empty_cells_are_not_reached() {
        let t =
            parse("station_x,keel,sheer,wl:0.1,wl:0.2,wl:0.3\n1.0,0,1,-,,0.3\n2,0,1,0.1,0.2,0.3\n")
                .unwrap();
        assert_eq!(t.stations[0].half_breadths, vec![(0.3, 0.3)]);
    }

    /// The Offsets view's display table, as SeaCraft 0.8.0 copied it, is refused with what to do.
    #[test]
    fn the_old_offsets_view_copy_says_to_copy_again() {
        let e = parse("x (m),Keel z (m),Deck z (m),Half beam (m),WL 0.51 (m)\n0.1,0,1,1,0.5\n")
            .unwrap_err();
        assert!(e.contains("line 1") && e.contains("copy it again"), "{e}");
    }

    /// A spreadsheet's "CSV UTF-8": a byte-order mark, CRLF, and short rows padded with empty cells.
    #[test]
    fn a_spreadsheet_csv_with_a_bom_and_padded_rows_parses() {
        let wide = "\u{feff}units,m,,,\r\nbaseline,0,,,\r\nstation_x,keel,sheer,sheer_hb,wl:0.5\r\n0,0,1,0.5,0.4\r\n1,0,1,0.5,0.4\r\n2,0,1,0.5,,\r\n";
        let t = parse(wide).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(t.stations.len(), 3);
        assert!(t.stations[2].half_breadths.is_empty());
        let long = "\u{feff}kind,station_x,ordinate,value\r\nkeel_height,0,,0\r\nsheer_height,0,,1\r\nkeel_height,1,,0\r\nsheer_height,1,,1\r\nhalf_breadth,1,0.5,0.3,,\r\nhalf_breadth,0,0.5,,\r\n";
        let t = parse(long).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(t.stations[1].half_breadths, vec![(0.5, 0.3)]);
        assert!(t.stations[0].half_breadths.is_empty());
    }

    #[test]
    fn wide_ft_in_8_parses_to_metres() {
        let t = parse("units,ft-in-8\nstation_x,keel,sheer,wl:1-0-0\n1,0,4,3-4-5\n2,0,4,3-4-5\n")
            .unwrap();
        let (z, y) = t.stations[0].half_breadths[0];
        assert!(close(z, 0.3048));
        assert!(close(y, (3.0 * 12.0 + 4.0 + 5.0 / 8.0) * 0.0254));
        assert!(close(t.stations[0].x, 0.3048) && close(t.stations[0].sheer_z, 4.0 * 0.3048));
    }

    /// Printed American tables, and SeaCraft's own imperial PDF, add `+` for one sixteenth more.
    #[test]
    fn ft_in_8_plus_is_a_sixteenth_more() {
        let t = parse("units,ft-in-8\nstation_x,keel,sheer,wl:1-0-0\n1,0,4,3-4-5+\n2,0,4,3-4-5\n")
            .unwrap();
        let y = t.stations[0].half_breadths[0].1;
        assert!(close(y, (3.0 * 12.0 + 4.0 + 5.5 / 8.0) * 0.0254), "{y}");
        assert!(
            parse("units,ft-in-8\nstation_x,keel,sheer,wl:1-0-0\n1,0,4,3-4+\n2,0,4,3-4-5\n")
                .is_err()
        );
    }

    /// A spreadsheet ends a table with rows of empty cells; a long table may write one station's
    /// `x` two ways.
    #[test]
    fn blank_rows_and_near_equal_stations_are_read() {
        let t = parse("station_x,keel,sheer,wl:0.5\n1,0,1,0.4\n2,0,1,0.4\n,,,\n,,,\n").unwrap();
        assert_eq!(t.stations.len(), 2);
        let long = format!("{LONG}half_breadth,1.0000000000001,0.75,0.4\n");
        let t = parse(&long).unwrap();
        assert_eq!(
            t.stations.len(),
            2,
            "{:?}",
            t.stations.iter().map(|s| s.x).collect::<Vec<_>>()
        );
    }

    #[test]
    fn wide_mm_scales_everything() {
        let t = parse("units,mm\nbaseline,100\nstation_x,keel,sheer,wl:250\n1000,0,1000,310\n2000,0,1000,300\n")
            .unwrap();
        let s = &t.stations[0];
        assert!(close(s.x, 1.0) && close(s.keel_z, 0.1));
        assert!(close(s.half_breadths[0].0, 0.35) && close(s.half_breadths[0].1, 0.31));
    }

    #[test]
    fn stem_and_stern_rows_give_the_end_profiles() {
        let t = parse(
            "station_x,keel,sheer,wl:0.5\n1,0.0,1.2,0.4\n9,0.2,1.4,0.3\nstem,10.0,10.4,10.2\nstern,0.5,0.2,0.4\n",
        )
        .unwrap();
        // Keel and sheer cells of `stem` sit at the last station's keel and sheer heights.
        assert_eq!(t.stem, vec![(0.2, 10.0), (0.5, 10.2), (1.4, 10.4)]);
        assert_eq!(t.stern, vec![(0.0, 0.5), (0.5, 0.4), (1.2, 0.2)]);
    }

    #[test]
    fn long_stem_rows_are_heights_above_the_baseline() {
        let text = format!("{LONG}stem,,0.5,3.0\nstem,,0.0,2.8\n");
        let t = parse(&text).unwrap();
        assert_eq!(t.stem, vec![(0.25, 2.8), (0.75, 3.0)]);
    }

    #[test]
    fn chines_parse_in_both_layouts() {
        let long = "kind,station_x,ordinate,value
keel_height,1.0,,0
sheer_height,1.0,,1
chine_half_breadth,1.0,1,0.45
chine_height,1.0,1,0.12
";
        let wide = "station_x,keel,sheer,ch1:y,ch1:z\n1.0,0,1,0.45,0.12\n";
        assert_eq!(parse(long).unwrap().stations[0].chines, vec![(0.45, 0.12)]);
        assert_eq!(parse(wide).unwrap().stations[0].chines, vec![(0.45, 0.12)]);
    }

    #[test]
    fn chine_missing_at_a_station_is_refused() {
        let wide = "station_x,keel,sheer,ch1:y,ch1:z\n1.0,0,1,0.45,0.12\n2.5,0,1,,\n";
        let e = parse(wide).unwrap_err();
        assert!(e.contains("2.500") && e.contains("partway"), "{e}");
    }

    #[test]
    fn parse_refuses_duplicate_station() {
        let e = parse("station_x,keel,sheer,wl:0.5\n2.0,0,1,0.4\n2.0,0,1,0.41\n").unwrap_err();
        assert!(e.contains("2.000"), "{e}");
    }

    #[test]
    fn long_without_keel_heights_says_what_is_missing() {
        let e = parse("kind,station_x,ordinate,value\nhalf_breadth,1.0,0.25,0.31\n").unwrap_err();
        assert!(
            e.contains("keel_height") && e.contains("seacraft offsets --csv"),
            "{e}"
        );
    }

    #[test]
    fn unknown_kind_names_the_line() {
        let e =
            parse("kind,station_x,ordinate,value\nkeel_height,1.0,,0\nfoo,1.0,,2\n").unwrap_err();
        assert!(e.starts_with("line 3:"), "{e}");
    }

    #[test]
    fn unknown_wide_column_names_the_line() {
        let e = parse("# header next\nstation_x,keel,sheer,frame\n").unwrap_err();
        assert!(e.starts_with("line 2:") && e.contains("frame"), "{e}");
    }

    #[test]
    fn stations_come_out_sorted() {
        let t = parse("station_x,keel,sheer,wl:0.5\n3,0,1,0.4\n1,0,1,0.4\n2,0,1,0.4\n").unwrap();
        let xs: Vec<f64> = t.stations.iter().map(|s| s.x).collect();
        assert_eq!(xs, vec![1.0, 2.0, 3.0]);
    }

    #[test]
    fn an_empty_file_has_no_stations() {
        assert!(parse("# nothing\n\n").unwrap_err().contains("no stations"));
    }

    /// A spreadsheet may quote every cell; the quotes are not part of the value.
    #[test]
    fn quoted_cells_are_read() {
        let plain = parse("station_x,keel,sheer,wl:0.5\n1,0,1,0.4\n2,0,1,0.3\n").unwrap();
        let quoted = parse(
            "\"station_x\",\"keel\",\"sheer\",\"wl:0.5\"\n\"1\",\"0\",\"1\",\"0.4\"\n2,0,1,0.3\n",
        )
        .unwrap();
        assert_eq!(plain, quoted);
        let long = parse("\"kind\",\"station_x\",\"ordinate\",\"value\"\nkeel_height,1,,0\n");
        assert!(
            !long.as_ref().is_err_and(|e| e.contains("header")),
            "{long:?}"
        );
    }

    /// In feet-inches-eighths, a plain number of feet is read whole before it is split at `-`.
    #[test]
    fn ft_in_8_reads_a_plain_number_of_feet() {
        let t = parse("units,ft-in-8\nstation_x,keel,sheer,wl:1e-3\n1,0,1,0-6-0\n2,0,1,0-6-0\n")
            .unwrap();
        assert!((t.stations[0].half_breadths[0].0 - 1e-3 * 0.3048).abs() < 1e-12);
    }

    /// Two columns for one measurement are refused, not settled by their order.
    #[test]
    fn a_repeated_column_is_refused() {
        for header in [
            "station_x,keel,sheer,keel,wl:0.5",
            "station_x,keel,sheer,wl:0.5,wl:0.50",
            "station_x,keel,sheer,ch1:y,ch1:z,CH1:Y",
        ] {
            let row = vec!["0.3"; header.split(',').count()].join(",");
            let e = parse(&format!("{header}\n{row}\n")).unwrap_err();
            assert!(e.contains("twice"), "{header}: {e}");
        }
    }

    /// A length too large to hold once the baseline is added is refused as such.
    #[test]
    fn a_length_past_the_largest_number_is_refused() {
        let e = parse("baseline,1e308\nstation_x,keel,sheer,wl:0.5\n1,0,1e308,0.4\n2,0,1,0.3\n")
            .unwrap_err();
        assert!(e.contains("too large"), "{e}");
    }
}
