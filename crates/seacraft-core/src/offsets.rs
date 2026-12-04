//! Table of offsets: half-breadths at stations × waterlines, plus buttock
//! heights at stations × buttocks.
//!
//! This is the drawing-office table a yard builds from: rows are stations along
//! the hull, columns are waterlines, and each cell is the half-breadth `y` where
//! the station section meets that waterline. A second table gives the height of
//! the hull shell on each buttock plane.
//!
//! Datum (see `skills/seacraft-hull-numerics/SKILL.md`): `x` forward, `y` starboard, `z` up, metres. Both
//! tables are read from the **refined** mesh, upright and at even keel:
//!
//! * waterline ordinates are heights **above the keel** (the baseline every
//!   draft and `KB`/`KM` in this crate is measured from);
//! * buttock ordinates are distances **from the centreline to starboard**.
//!
//! A cell is `None` when the station section does not reach that waterline
//! (the section is above it) or that buttock (the hull is narrower there) —
//! a printed table shows that as `-`, which is not the same as 0.000 on the
//! centreline. Treating "not reached" as zero is how a table silently acquires
//! a false knuckle.
//!
//! The section polylines come from [`crate::curves::station_polygons`], i.e. the
//! same cut, chaining and deck closing the Bonjean curves use, so the two
//! tables can never disagree about where the hull surface is.

use crate::curves::station_polygons;
use crate::hydro::Hull;
use crate::i18n::{Key, Locale, Tr};
use crate::math::Vec3;
use serde::Serialize;
use std::fmt::Write as _;

/// One station of the table.
#[derive(Debug, Clone, Serialize)]
pub struct OffsetStation {
    /// Station position, model `x` in metres.
    pub x: f64,
    /// Lowest point of the section, model `z`.
    pub keel_z: f64,
    /// Sheer (deck edge) height of the section, model `z`.
    pub deck_z: f64,
    /// Largest half-breadth on this station, metres.
    pub half_beam: f64,
    /// Half-breadth at the sheer, the deck edge ([`sheer_point`]); on a cambered deck that is
    /// below [`Self::deck_z`], the crown.
    pub sheer_half_breadth: f64,
    /// Height of the sheer, the deck edge, model `z`.
    pub sheer_z: f64,
    /// Half-breadths at [`TableOfOffsets::waterlines_m`], in order.
    pub waterline_half_breadths: Vec<Option<f64>>,
    /// Lowest hull height (model `z`) at [`TableOfOffsets::buttocks_m`], in
    /// order: the buttock curve of the profile view.
    pub buttock_heights: Vec<Option<f64>>,
}

/// The two tables, with their ordinate lists.
#[derive(Debug, Clone, Serialize)]
pub struct TableOfOffsets {
    /// Keel height in model `z` (the datum the waterline ordinates rise from).
    pub keel_z: f64,
    /// Waterline heights above the keel, metres, ascending.
    pub waterlines_m: Vec<f64>,
    /// Buttock offsets from the centreline, metres, ascending.
    pub buttocks_m: Vec<f64>,
    pub stations: Vec<OffsetStation>,
}

impl TableOfOffsets {
    /// Widest half-breadth anywhere in the table.
    pub fn max_half_breadth(&self) -> f64 {
        self.stations
            .iter()
            .fold(0.0_f64, |m, s| m.max(s.half_beam))
    }
}

/// The edges of a section polyline **including the closing one**.
///
/// `chain_paths` drops the repeated closing vertex and reports the path as
/// closed instead, so a plain `windows(2)` walk silently omits the last edge.
/// On a box that edge is the flat bottom, and the buttock lookup happily
/// returned the deck height for every offset — the section looked bottomless.
/// A path closed by `close_along_waterplane` repeats its first point, so the
/// extra wrap edge is zero length and contributes no crossing.
fn edges(poly: &[Vec3]) -> impl Iterator<Item = (Vec3, Vec3)> + '_ {
    let n = poly.len();
    (0..n).filter_map(move |i| {
        if n < 2 {
            return None;
        }
        Some((poly[i], poly[(i + 1) % n]))
    })
}

/// Largest `y` where the (closed) section polylines cross height `z`.
///
/// The polylines run from the deck down around the keel and back up, and are
/// closed with a chord across the deck, so the starboard crossing is the
/// maximum `y` of the crossings at that height.
fn half_breadth_at(polys: &[Vec<Vec3>], z: f64) -> Option<f64> {
    let mut best: Option<f64> = None;
    for poly in polys {
        for edge in edges(poly) {
            let (a, b) = edge;
            let (za, zb) = (a.z - z, b.z - z);
            // Count a crossing when the edge strictly straddles the height; an
            // edge lying in the plane contributes nothing (it is the deck).
            if (za < 0.0 && zb >= 0.0) || (za >= 0.0 && zb < 0.0) {
                let t = za / (za - zb);
                let y = a.y + (b.y - a.y) * t;
                if best.is_none_or(|m| y > m) {
                    best = Some(y);
                }
            }
        }
    }
    best.map(|y| y.max(0.0)).filter(|y| y.is_finite())
}

/// Lowest `z` where the section polylines cross the buttock plane `y`.
///
/// That is the buttock curve the profile view draws: the hull's bottom at that
/// offset. A section crosses a buttock twice (bottom and deck edge); the lower
/// crossing is the one a builder lays off, so it is the one reported. `None`
/// when the station is narrower than the buttock.
fn buttock_height_at(polys: &[Vec<Vec3>], y: f64) -> Option<f64> {
    let mut best: Option<f64> = None;
    for poly in polys {
        for edge in edges(poly) {
            let (a, b) = edge;
            let (ya, yb) = (a.y - y, b.y - y);
            if (ya < 0.0 && yb >= 0.0) || (ya >= 0.0 && yb < 0.0) {
                let t = ya / (ya - yb);
                let z = a.z + (b.z - a.z) * t;
                if best.is_none_or(|m| z < m) {
                    best = Some(z);
                }
            }
        }
    }
    best.filter(|z| z.is_finite())
}

/// Default waterline ordinates: `count` heights from just above the keel to the
/// highest sheer, measured above the keel.
pub fn default_waterlines(hull: &Hull, count: usize) -> Vec<f64> {
    let n = count.max(2);
    let depth = (hull.model_max.z - hull.keel).max(0.0);
    (1..=n).map(|i| depth * i as f64 / n as f64).collect()
}

/// Default buttock ordinates: `count` offsets spread over the model's widest
/// half-breadth.
pub fn default_buttocks(hull: &Hull, count: usize) -> Vec<f64> {
    let n = count.max(2);
    let half = hull.verts.iter().map(|v| v.y.abs()).fold(0.0_f64, f64::max);
    (1..=n).map(|i| half * i as f64 / n as f64).collect()
}

/// Build the table for `stations` stations (midpoint sampled, see
/// [`crate::curves::station_xs`]) at the given waterline and buttock ordinates.
///
/// `waterlines_m` are heights above the keel and `buttocks_m` are starboard
/// offsets, both in metres; they are used in the order given, so sort them
/// before calling if the table should read bottom-up and centreline-out.
pub fn table_of_offsets(
    hull: &Hull,
    stations: usize,
    waterlines_m: &[f64],
    buttocks_m: &[f64],
) -> TableOfOffsets {
    let xs = crate::curves::station_xs(hull, stations);
    table_at(hull, &xs, waterlines_m, buttocks_m)
}

/// The table at the stations `xs` (model `x`), in the order given.
pub fn table_at(
    hull: &Hull,
    xs: &[f64],
    waterlines_m: &[f64],
    buttocks_m: &[f64],
) -> TableOfOffsets {
    let mut rows = Vec::with_capacity(xs.len());
    for &x in xs {
        let (_, polys) = station_polygons(hull, x);
        let keel_z = polys
            .iter()
            .flat_map(|p| p.iter())
            .fold(f64::INFINITY, |m, v| m.min(v.z));
        let deck_z = polys
            .iter()
            .flat_map(|p| p.iter())
            .fold(f64::NEG_INFINITY, |m, v| m.max(v.z));
        let half_beam = polys
            .iter()
            .flat_map(|p| p.iter())
            .fold(0.0_f64, |m, v| m.max(v.y));
        let waterline_half_breadths = waterlines_m
            .iter()
            .map(|wl| half_breadth_at(&polys, hull.keel + wl))
            .collect();
        let buttock_heights = buttocks_m
            .iter()
            .map(|b| buttock_height_at(&polys, *b))
            .collect();
        let sheer = sheer_point(&polys);
        rows.push(OffsetStation {
            x,
            keel_z: if keel_z.is_finite() {
                keel_z
            } else {
                hull.keel
            },
            deck_z: if deck_z.is_finite() {
                deck_z
            } else {
                hull.keel
            },
            half_beam: half_beam.max(0.0),
            sheer_half_breadth: sheer.map_or(0.0, |p| p.0),
            sheer_z: sheer.map_or(hull.keel, |p| p.1),
            waterline_half_breadths,
            buttock_heights,
        });
    }
    TableOfOffsets {
        keel_z: hull.keel,
        waterlines_m: waterlines_m.to_vec(),
        buttocks_m: buttocks_m.to_vec(),
        stations: rows,
    }
}

/// The sheer of a section, the deck edge: walking the section's upper outline out from the
/// centreline while it stays shallow (rising or falling at most 1 in 4), the last point reached.
/// On a cambered deck that is the deck edge, not the higher crown; on an open hull, whose section
/// is closed by a level lid across the sheer, the sheer itself; on tumblehome, the deck edge inside
/// the wider beam. `(y, z)`, or `None` when the station has no section.
pub fn sheer_point(polys: &[Vec<Vec3>]) -> Option<(f64, f64)> {
    let segs: Vec<(Vec3, Vec3)> = polys
        .iter()
        .flat_map(|p| {
            p.windows(2)
                .map(|w| (w[0], w[1]))
                .chain(p.last().zip(p.first()).map(|(a, b)| (*a, *b)))
        })
        .collect();
    // The highest point of the outline above `y`.
    let top = |y: f64| {
        segs.iter()
            .filter_map(|(a, b)| {
                let (lo, hi) = (a.y.min(b.y), a.y.max(b.y));
                if y < lo || y > hi {
                    None
                } else if hi - lo < 1e-12 {
                    Some(a.z.max(b.z))
                } else {
                    Some(a.z + (b.z - a.z) * (y - a.y) / (b.y - a.y))
                }
            })
            .fold(f64::NEG_INFINITY, f64::max)
    };
    let mut upper: Vec<(f64, f64)> = polys
        .iter()
        .flatten()
        .filter(|v| v.y >= -1e-9 && v.z >= top(v.y) - 1e-6)
        .map(|v| (v.y.max(0.0), v.z))
        .collect();
    upper.sort_by(|a, b| a.0.total_cmp(&b.0).then(b.1.total_cmp(&a.1)));
    let mut cur = *upper.first()?;
    for &p in &upper[1..] {
        let dy = p.0 - cur.0;
        if dy < 1e-9 {
            continue;
        }
        if (p.1 - cur.1).abs() > 0.25 * dy {
            break;
        }
        cur = p;
    }
    Some(cur)
}

/// The two end stations, 1 mm inside the ends of the hull that counts in hydrostatics (a plane
/// lying in a transom face has no section; a bulwark beyond it has none worth a station), so a
/// table read back keeps its transom.
pub fn end_stations(hull: &Hull, waterlines_m: &[f64], buttocks_m: &[f64]) -> TableOfOffsets {
    let (lo, hi) = hull
        .tris
        .iter()
        .flatten()
        .map(|&i| hull.verts[i].x)
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), x| {
            (lo.min(x), hi.max(x))
        });
    let xs = if lo < hi {
        [lo + 1e-3, hi - 1e-3]
    } else {
        [hull.model_min.x + 1e-3, hull.model_max.x - 1e-3]
    };
    table_at(hull, &xs, waterlines_m, buttocks_m)
}

/// The tables as long CSV, `kind,station_x,ordinate,value`, which
/// [`crate::offsets_import::parse`] reads back: a `baseline` row (the keel, the datum the waterline
/// ordinates rise from), then per station, `ends` included and sorted by `x`, its `keel_height`,
/// `sheer_height` and `sheer_half_breadth`, its `half_breadth` rows (ordinate: waterline height
/// above the keel) and its `buttock_height` rows (ordinate: buttock offset, value: model `z`).
/// A cell the station does not reach has no row, nor does a station the hull does not reach.
pub fn csv_long(table: &TableOfOffsets, ends: &TableOfOffsets) -> String {
    let stations = written_stations(table, ends);
    let mut text = String::from("kind,station_x,ordinate,value\n");
    let _ = writeln!(text, "baseline,,,{:.6}", table.keel_z);
    for st in stations {
        let _ = writeln!(text, "keel_height,{:.4},,{:.6}", st.x, st.keel_z);
        let _ = writeln!(text, "sheer_height,{:.4},,{:.6}", st.x, st.sheer_z);
        let _ = writeln!(
            text,
            "sheer_half_breadth,{:.4},,{:.6}",
            st.x, st.sheer_half_breadth
        );
        for (wl, y) in table.waterlines_m.iter().zip(&st.waterline_half_breadths) {
            if let Some(y) = y {
                let _ = writeln!(text, "half_breadth,{:.4},{:.4},{:.6}", st.x, wl, y);
            }
        }
        for (b, z) in table.buttocks_m.iter().zip(&st.buttock_heights) {
            if let Some(z) = z {
                let _ = writeln!(text, "buttock_height,{:.4},{:.4},{:.6}", st.x, b, z);
            }
        }
    }
    text
}

/// The tables in the wide layout a person types from a printed table, which
/// [`crate::offsets_import::parse`] reads back as it reads [`csv_long`]: a `baseline` row (the
/// keel, which the heights rise from), a header (`station_x,keel,sheer,sheer_hb`, a `wl:<height>`
/// column per waterline, a `bt:<offset>` column per buttock), then a row per station, `ends`
/// included and sorted by `x`. Heights are above the keel, half-breadths and offsets from the
/// centreline, in metres; a cell the station does not reach is empty. A spreadsheet opens it as
/// the table, and the import takes it as it is.
pub fn csv_wide(table: &TableOfOffsets, ends: &TableOfOffsets) -> String {
    let base = table.keel_z;
    let mut text = String::new();
    let _ = writeln!(text, "baseline,{base:.6}");
    text.push_str("station_x,keel,sheer,sheer_hb");
    for wl in &table.waterlines_m {
        let _ = write!(text, ",wl:{wl:.4}");
    }
    for b in &table.buttocks_m {
        let _ = write!(text, ",bt:{b:.4}");
    }
    text.push('\n');
    for st in written_stations(table, ends) {
        let _ = write!(
            text,
            "{:.4},{:.6},{:.6},{:.6}",
            st.x,
            st.keel_z - base,
            st.sheer_z - base,
            st.sheer_half_breadth
        );
        for y in &st.waterline_half_breadths {
            text.push(',');
            if let Some(y) = y {
                let _ = write!(text, "{y:.6}");
            }
        }
        for z in &st.buttock_heights {
            text.push(',');
            if let Some(z) = z {
                let _ = write!(text, "{:.6}", z - base);
            }
        }
        text.push('\n');
    }
    text
}

/// The stations an export writes: the table's and the ends, by `x`, leaving out those the hull
/// does not reach (no keel or sheer to give).
pub fn written_stations<'a>(
    table: &'a TableOfOffsets,
    ends: &'a TableOfOffsets,
) -> Vec<&'a OffsetStation> {
    let mut stations: Vec<&OffsetStation> = table
        .stations
        .iter()
        .chain(&ends.stations)
        .filter(|st| st.deck_z > st.keel_z && st.sheer_z > st.keel_z)
        .collect();
    stations.sort_by(|a, b| a.x.total_cmp(&b.x));
    stations
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn cell(v: Option<f64>) -> String {
    match v {
        Some(x) => format!("{x:.3}"),
        None => "-".to_string(),
    }
}

/// The table as a standalone HTML page: both tables, station keel and sheer
/// heights, and the ordinate lists the cells belong to.
pub fn html(table: &TableOfOffsets, title: &str) -> String {
    html_tr(table, title, Tr::new(Locale::En))
}

/// Localized form of [`html`].
pub fn html_tr(table: &TableOfOffsets, title: &str, tr: Tr) -> String {
    let mut out = String::with_capacity(4096);
    let _ = write!(
        out,
        "<!DOCTYPE html>\n<html lang=\"{}\">\n<head>\n<meta charset=\"utf-8\">\n<title>{}</title>\n",
        tr.locale().code(),
        esc(title)
    );
    out.push_str(
        "<style>\n\
         body{font:13px/1.45 ui-sans-serif,system-ui,sans-serif;color:#1b1b1b;margin:28px;background:#fff}\n\
         h1{font-size:17px;margin:0 0 4px}h2{font-size:14px;margin:26px 0 8px}\n\
         .note{color:#555;margin:0 0 16px}\n\
         table{border-collapse:collapse;margin:0 0 8px}\n\
         th,td{border:1px solid #c8c8c8;padding:3px 8px;text-align:right;font-variant-numeric:tabular-nums}\n\
         th{background:#f2f5f8;font-weight:600}\n\
         td.x,th.x{background:#fafafa;font-weight:600;text-align:left}\n\
         tfoot td{border:none;color:#555;padding-top:6px}\n\
         </style>\n</head>\n<body>\n",
    );
    let _ = writeln!(out, "<h1>{}</h1>", esc(title));
    let keel_z = format!("{:.3}", table.keel_z);
    let _ = writeln!(
        out,
        "<p class=\"note\">{}</p>",
        esc(&tr.fmt(Key::OffsetsHtmlNote, &[("keel_z", &keel_z)]))
    );

    // ---- waterline table ------------------------------------------------
    let _ = write!(
        out,
        "<h2>{}</h2>\n<table>\n<thead><tr><th class=\"x\">x [m]</th>",
        esc(tr.s(Key::OffsetsHtmlWaterlinesHeading))
    );
    for wl in &table.waterlines_m {
        let _ = write!(out, "<th>WL {wl:.2}</th>");
    }
    let _ = writeln!(
        out,
        "<th>{}</th><th>{}</th><th>B/2</th></tr></thead>\n<tbody>",
        esc(tr.s(Key::OffsetsHtmlColKeelZ)),
        esc(tr.s(Key::OffsetsHtmlColSheerZ))
    );
    for s in &table.stations {
        let _ = write!(out, "<tr><td class=\"x\">{:.3}</td>", s.x);
        for v in &s.waterline_half_breadths {
            let _ = write!(out, "<td>{}</td>", cell(*v));
        }
        let _ = writeln!(
            out,
            "<td>{:.3}</td><td>{:.3}</td><td>{:.3}</td></tr>",
            s.keel_z, s.sheer_z, s.half_beam
        );
    }
    out.push_str("</tbody>\n</table>\n");

    // ---- buttock table --------------------------------------------------
    let _ = write!(
        out,
        "<h2>{}</h2>\n<table>\n<thead><tr><th class=\"x\">x [m]</th>",
        esc(tr.s(Key::OffsetsHtmlButtocksHeading))
    );
    for b in &table.buttocks_m {
        let _ = write!(out, "<th>B {b:.2}</th>");
    }
    out.push_str("</tr></thead>\n<tbody>\n");
    for s in &table.stations {
        let _ = write!(out, "<tr><td class=\"x\">{:.3}</td>", s.x);
        for v in &s.buttock_heights {
            let _ = write!(out, "<td>{}</td>", cell(*v));
        }
        out.push_str("</tr>\n");
    }
    let _ = writeln!(
        out,
        "</tbody>\n</table>\n<p class=\"note\">{}</p>\n</body>\n</html>",
        esc(tr.s(Key::OffsetsHtmlButtockNote))
    );
    out
}

/// The table as a printable PDF: half-breadths, then heights on buttocks, in millimetres, and
/// with `imperial` the same two again in feet, inches and eighths. Heights are above the keel
/// datum, [`TableOfOffsets::keel_z`].
pub fn pdf(
    table: &TableOfOffsets,
    title: &str,
    imperial: bool,
) -> Result<crate::pdf::Document, String> {
    pdf_tr(table, title, imperial, Tr::new(Locale::En))
}

/// Localized form of [`pdf`].
pub fn pdf_tr(
    table: &TableOfOffsets,
    title: &str,
    imperial: bool,
    tr: Tr,
) -> Result<crate::pdf::Document, String> {
    use crate::pdf::{add_table_tr, Pdf, Table};
    use crate::units::{ft_in_8ths, millimetres};
    if table.stations.is_empty() {
        return Err(tr.s(Key::OffsetsErrEmpty).into());
    }
    let subtitle = tr.s(Key::OffsetsPdfSubtitle);
    let footer = crate::not_validated_note(tr.locale());
    let station_col = tr.s(Key::OffsetsColStation);
    let keel_col = tr.s(Key::OffsetsColKeel);
    let sheer_col = tr.s(Key::OffsetsColSheer);
    let mut doc = Pdf::new(title);
    // The unit in the titles, the x column's heading, and how a length and an x are written.
    type Write = fn(f64) -> String;
    let mut systems: Vec<(&str, &str, Write, Write)> = vec![(
        tr.s(Key::OffsetsUnitMillimetres),
        "x [m]",
        millimetres,
        |x| format!("{x:.3}"),
    )];
    if imperial {
        systems.push((
            tr.s(Key::OffsetsUnitImperial),
            "x [ft-in-8]",
            ft_in_8ths,
            ft_in_8ths,
        ));
    }
    for (unit, x_head, length, x) in systems {
        let cell = |v: Option<f64>| v.map_or_else(|| "-".to_owned(), length);
        let height = |z: f64| length(z - table.keel_z);
        let station = |i: usize| (i + 1).to_string();

        let mut header = vec![station_col.to_owned(), x_head.to_owned()];
        header.extend(
            table
                .waterlines_m
                .iter()
                .map(|h| format!("WL {}", length(*h))),
        );
        header.extend([keel_col, sheer_col, "B/2"].map(String::from));
        let rows: Vec<Vec<String>> = table
            .stations
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let mut row = vec![station(i), x(s.x)];
                row.extend(s.waterline_half_breadths.iter().map(|v| cell(*v)));
                row.extend([height(s.keel_z), height(s.sheer_z), length(s.half_beam)]);
                row
            })
            .collect();
        let half_breadths = tr.fmt(
            Key::OffsetsPdfHalfBreadthsTitle,
            &[("title", title), ("unit", unit)],
        );
        add_table_tr(
            &mut doc,
            &Table {
                title: &half_breadths,
                subtitle,
                header: &header,
                rows: &rows,
                footer,
                repeat: 2,
            },
            tr,
        );

        let mut header = vec![station_col.to_owned(), x_head.to_owned()];
        header.extend(table.buttocks_m.iter().map(|b| format!("B {}", length(*b))));
        let rows: Vec<Vec<String>> = table
            .stations
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let mut row = vec![station(i), x(s.x)];
                row.extend(
                    s.buttock_heights
                        .iter()
                        .map(|v| cell(v.map(|z| z - table.keel_z))),
                );
                row
            })
            .collect();
        let buttocks = tr.fmt(
            Key::OffsetsPdfButtocksTitle,
            &[("title", title), ("unit", unit)],
        );
        add_table_tr(
            &mut doc,
            &Table {
                title: &buttocks,
                subtitle,
                header: &header,
                rows: &rows,
                footer,
                repeat: 2,
            },
            tr,
        );
    }
    doc.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hydro::HydroOptions;
    use crate::mesh::VertexKind;
    use crate::subdiv::{SubdivisionMode, SubdivisionOptions};
    use crate::Surface;

    fn loop_of(pts: &[(f64, f64)]) -> Vec<Vec<Vec3>> {
        vec![pts.iter().map(|&(y, z)| Vec3::new(0.0, y, z)).collect()]
    }

    /// The sheer is the deck edge: on a cambered deck the crown is higher, on an open hull the
    /// lid across the sheer is level, on tumblehome the beam is wider.
    #[test]
    fn sheer_is_the_deck_edge() {
        let cambered = loop_of(&[
            (0.0, 0.0),
            (1.0, 0.0),
            (1.0, 1.0),
            (0.5, 1.075),
            (0.0, 1.1),
            (-0.5, 1.075),
            (-1.0, 1.0),
            (-1.0, 0.0),
        ]);
        let open = loop_of(&[
            (0.0, 0.0),
            (0.8, 0.1),
            (1.0, 0.5),
            (1.2, 1.0),
            (-1.2, 1.0),
            (-1.0, 0.5),
            (-0.8, 0.1),
        ]);
        let tumblehome = loop_of(&[
            (0.0, 0.0),
            (1.0, 0.5),
            (0.6, 0.9),
            (0.3, 0.95),
            (0.0, 0.96),
            (-0.3, 0.95),
            (-0.6, 0.9),
            (-1.0, 0.5),
        ]);
        for (what, polys, want) in [
            ("cambered", cambered, (1.0, 1.0)),
            ("open", open, (1.2, 1.0)),
            ("tumblehome", tumblehome, (0.6, 0.9)),
        ] {
            let got = sheer_point(&polys).unwrap_or_else(|| panic!("{what}: no sheer"));
            assert!(
                (got.0 - want.0).abs() < 1e-9 && (got.1 - want.1).abs() < 1e-9,
                "{what}: {got:?}"
            );
        }
    }

    /// The printed table's sheer column is the deck edge, as the CSV's is, not the crown of a
    /// cambered deck.
    #[test]
    fn the_printed_sheer_is_the_deck_edge() {
        let table = TableOfOffsets {
            keel_z: 0.0,
            waterlines_m: vec![],
            buttocks_m: vec![],
            stations: vec![OffsetStation {
                x: 1.0,
                keel_z: 0.0,
                deck_z: 1.1,
                sheer_z: 1.0,
                half_beam: 1.0,
                sheer_half_breadth: 1.0,
                waterline_half_breadths: vec![],
                buttock_heights: vec![],
            }],
        };
        let page = html(&table, "t");
        assert!(
            page.contains("<td>0.000</td><td>1.000</td><td>1.000</td>"),
            "{page}"
        );
    }

    /// A station the hull does not reach is not written: it has no keel or sheer to give.
    #[test]
    fn csv_long_leaves_out_stations_without_a_section() {
        let st = |x: f64, deck: f64| OffsetStation {
            x,
            keel_z: 0.0,
            deck_z: deck,
            sheer_z: deck,
            half_beam: 1.0,
            sheer_half_breadth: 1.0,
            waterline_half_breadths: vec![],
            buttock_heights: vec![],
        };
        let table = TableOfOffsets {
            keel_z: 0.0,
            waterlines_m: vec![],
            buttocks_m: vec![],
            stations: vec![st(1.0, 1.0), st(2.0, 0.0)],
        };
        let none = TableOfOffsets {
            stations: vec![],
            ..table.clone()
        };
        let csv = csv_long(&table, &none);
        assert!(csv.contains("keel_height,1.0000"), "{csv}");
        assert!(!csv.contains(",2.0000,"), "{csv}");
    }

    /// The wide copy reads back as the same table as the long export: the same stations, ends
    /// included, and the same readings (to the 4 decimals the wide copy writes).
    #[test]
    fn csv_wide_reads_back_as_csv_long_does() {
        let s = crate::demo::demo_hull(false);
        let hull = Hull::new(
            &s,
            SubdivisionOptions {
                level: 2,
                mode: SubdivisionMode::Loop,
            },
        );
        let wls = default_waterlines(&hull, 8);
        let bts = default_buttocks(&hull, 4);
        let table = table_of_offsets(&hull, 12, &wls, &bts);
        let ends = end_stations(&hull, &wls, &bts);
        let long = crate::offsets_import::parse(&csv_long(&table, &ends)).unwrap();
        let wide_text = csv_wide(&table, &ends);
        assert!(wide_text
            .lines()
            .nth(1)
            .unwrap()
            .starts_with("station_x,keel,sheer,sheer_hb,wl:"));
        let wide = crate::offsets_import::parse(&wide_text).unwrap();
        assert_eq!(wide.stations.len(), long.stations.len());
        assert_eq!(wide.stations.len(), 14, "12 stations and the two ends");
        let close = |a: f64, b: f64| (a - b).abs() < 1e-4;
        for (w, l) in wide.stations.iter().zip(&long.stations) {
            assert!(close(w.x, l.x) && close(w.keel_z, l.keel_z) && close(w.sheer_z, l.sheer_z));
            assert!(close(
                w.sheer_half_breadth.unwrap(),
                l.sheer_half_breadth.unwrap()
            ));
            assert_eq!(w.half_breadths.len(), l.half_breadths.len(), "x = {}", w.x);
            assert_eq!(w.buttocks.len(), l.buttocks.len(), "x = {}", w.x);
            for (a, b) in w.half_breadths.iter().zip(&l.half_breadths) {
                assert!(close(a.0, b.0) && close(a.1, b.1), "{a:?} {b:?}");
            }
            for (a, b) in w.buttocks.iter().zip(&l.buttocks) {
                assert!(close(a.0, b.0) && close(a.1, b.1), "{a:?} {b:?}");
            }
        }
    }

    fn barge(length: f64, beam: f64, depth: f64) -> Surface {
        let mut s = Surface::new();
        s.layers = vec![crate::Layer {
            name: "Hull".into(),
            symmetric: false,
            use_in_hydrostatics: true,
            visible: true,
            ..crate::Layer::default()
        }];
        s.settings = crate::ProjectSettings {
            name: "barge".into(),
            length,
            beam,
            draft: depth,
            water_density: 1000.0,
            appendage_coefficient: 1.0,
            main_particulars_set: true,
            ..crate::ProjectSettings::default()
        };
        let (l, b, d) = (length, beam, depth);
        let corners = [
            (0.0, 0.0, 0.0),
            (l, 0.0, 0.0),
            (l, b, 0.0),
            (0.0, b, 0.0),
            (0.0, 0.0, d),
            (l, 0.0, d),
            (l, b, d),
            (0.0, b, d),
        ];
        for (x, y, z) in corners {
            s.add_point(Vec3::new(x, y - b * 0.5, z));
        }
        for face in [
            vec![0, 3, 2, 1],
            vec![4, 5, 6, 7],
            vec![0, 1, 5, 4],
            vec![1, 2, 6, 5],
            vec![2, 3, 7, 6],
            vec![3, 0, 4, 7],
        ] {
            s.add_face(face, 0);
        }
        s.initialize_trace();
        for edge in &mut s.edges {
            edge.crease = true;
        }
        for point in &mut s.points {
            point.kind = VertexKind::Corner;
        }
        s
    }

    #[test]
    fn box_offsets_are_the_box() {
        let s = barge(10.0, 4.0, 3.0);
        let hull = Hull::new(
            &s,
            SubdivisionOptions {
                level: 2,
                mode: SubdivisionMode::Loop,
            },
        );
        let table = table_of_offsets(&hull, 9, &[0.5, 1.5, 2.5, 3.5], &[0.5, 1.9, 2.5]);
        assert_eq!(table.stations.len(), 9);
        for st in &table.stations {
            assert!(
                (st.half_beam - 2.0).abs() < 1e-9,
                "half beam {}",
                st.half_beam
            );
            assert!((st.keel_z - 0.0).abs() < 1e-9);
            assert!((st.deck_z - 3.0).abs() < 1e-9);
            // Inside the box the side is vertical, so every waterline below the
            // deck is the same half-breadth; above it the cell is empty.
            for (i, v) in st.waterline_half_breadths.iter().enumerate() {
                if i < 3 {
                    assert!(
                        (v.expect("a crossing below the deck") - 2.0).abs() < 1e-9,
                        "waterline {}: {v:?}",
                        i
                    );
                } else {
                    assert_eq!(*v, None, "waterline above the deck must be empty");
                }
            }
            // A box has a flat bottom: every buttock inside the half beam reads
            // z = 0 (the buttock curve lies on the keel), the wider one is empty.
            assert!(
                st.buttock_heights[0].unwrap().abs() < 1e-9,
                "{:?}",
                st.buttock_heights
            );
            assert!(
                st.buttock_heights[1].unwrap().abs() < 1e-9,
                "{:?}",
                st.buttock_heights
            );
            assert_eq!(st.buttock_heights[2], None);
        }
    }

    #[test]
    fn demo_offsets_match_the_hydrostatic_beam() {
        let s = crate::demo::demo_hull(false);
        let opts = HydroOptions::from_surface(
            &s,
            SubdivisionOptions {
                level: 3,
                mode: SubdivisionMode::Loop,
            },
        );
        let hull = Hull::new(&s, opts.subdivision);
        let hydro = crate::hydro::compute(&s, &opts);
        let wls = default_waterlines(&hull, 10);
        let table = table_of_offsets(&hull, 21, &wls, &default_buttocks(&hull, 4));

        // The section maximum is the model's half beam at the sheer (2.0 m),
        // which is wider than the waterline beam: the topsides flare.
        assert!(
            (table.max_half_breadth() - 2.0).abs() < 0.02,
            "widest half-breadth {}",
            table.max_half_breadth()
        );

        // A waterline at the design draft reproduces half the measured BWL.
        let at_design = table_of_offsets(&hull, 41, &[opts.draft], &[]);
        let widest = at_design
            .stations
            .iter()
            .filter_map(|s| s.waterline_half_breadths[0])
            .fold(0.0_f64, f64::max);
        let want = hydro.bwl * 0.5;
        assert!(
            (widest - want).abs() / want < 0.01,
            "half-breadth at T = {:.2} was {widest:.4}, BWL/2 is {want:.4}",
            opts.draft
        );

        // Nothing may exceed the hull's own beam.
        for st in &table.stations {
            assert!(st.half_beam <= 2.02, "station {} too wide", st.x);
            for v in st.waterline_half_breadths.iter().flatten() {
                assert!(*v >= -1e-9 && *v <= 2.02, "offset {v} at x {}", st.x);
            }
        }
        let mid = &table.stations[10];
        assert!(mid.half_beam > 1.5, "midship half beam {}", mid.half_beam);
        // A deep waterline is reached near midships and not at the ends. (The
        // topmost default waterline sits at the highest sheer, a single point
        // at the stem, so it is not a useful check.)
        let deep: Vec<bool> = table
            .stations
            .iter()
            .map(|s| s.waterline_half_breadths[table.waterlines_m.len() - 2].is_some())
            .collect();
        assert!(
            deep.iter().any(|x| *x),
            "a deep waterline is reached somewhere"
        );
        assert!(
            deep.iter().any(|x| !*x),
            "a deep waterline is not reached at the ends"
        );
    }

    #[test]
    fn html_table_is_well_formed() {
        let s = barge(10.0, 4.0, 3.0);
        let hull = Hull::new(
            &s,
            SubdivisionOptions {
                level: 2,
                mode: SubdivisionMode::Loop,
            },
        );
        // The second waterline is above the deck, so half its cells are empty.
        let table = table_of_offsets(&hull, 5, &[1.0, 4.0], &[1.0]);
        let page = html(&table, "barge <offsets>");
        assert!(page.starts_with("<!DOCTYPE html>"));
        assert!(page.trim_end().ends_with("</html>"));
        assert_eq!(
            page.matches("<tr>").count(),
            2 + 5 + 5,
            "two headers, ten rows"
        );
        assert!(
            page.contains("barge &lt;offsets&gt;"),
            "the title is escaped"
        );
        assert!(
            !page.contains("NaN") && !page.contains("inf"),
            "no invalid numbers"
        );
        // An empty cell is a dash, not a zero.
        assert!(page.contains("<td>-</td>"));
    }

    fn box_table(stations: usize, waterlines: &[f64], buttocks: &[f64]) -> TableOfOffsets {
        let s = barge(10.0, 4.0, 2.0);
        let hull = Hull::new(
            &s,
            SubdivisionOptions {
                level: 2,
                mode: SubdivisionMode::Loop,
            },
        );
        table_of_offsets(&hull, stations, waterlines, buttocks)
    }

    const SUBTITLE: &str =
        "Heights are above the baseline (keel). \"-\" means the section does not reach.";

    /// Closed form: the box is 4 m wide, so every half-breadth below the deck is 2000 mm.
    #[test]
    fn a_box_table_reads_in_millimetres() {
        let doc = pdf(&box_table(5, &[1.0], &[1.0]), "Box", false).unwrap();
        assert_eq!(doc.pages, 2);
        let text = crate::pdf::shown_text(&doc.bytes);
        for want in [
            "2000",
            "Box: half-breadths, millimetres",
            "Box: heights on buttocks, millimetres",
            SUBTITLE,
            crate::NOT_VALIDATED_NOTE,
            "WL 1000",
            "B 1000",
        ] {
            assert!(text.iter().any(|t| t == want), "{want} in {text:?}");
        }
        assert!(doc.missing.is_empty(), "{:?}", doc.missing);
    }

    #[test]
    fn a_cell_the_section_does_not_reach_is_a_dash() {
        // The box is 2 m deep: a waterline at 3 m is above every section.
        let doc = pdf(&box_table(5, &[3.0], &[1.0]), "Box", false).unwrap();
        let page = crate::pdf::page_text(&doc.bytes, 0);
        // Each row reads station, x, the waterline's cell, keel, sheer, half-breadth.
        let row = page.iter().position(|t| t == "1").unwrap();
        assert_eq!(page[row + 2], "-", "{page:?}");
        assert_eq!(&page[row + 3..row + 6], ["0", "2000", "2000"], "{page:?}");
    }

    /// Closed form: 2.0 m = 78.740 in = 1260/16 in = 6 ft 6 12/16 in, so `6-6-6`.
    #[test]
    fn imperial_adds_its_tables_after_the_metric_ones() {
        let table = box_table(5, &[1.0], &[1.0]);
        let metric = pdf(&table, "Box", false).unwrap();
        let both = pdf(&table, "Box", true).unwrap();
        assert_eq!(both.pages, 4);
        for page in 0..2 {
            assert_eq!(
                crate::pdf::page_stream(&both.bytes, page),
                crate::pdf::page_stream(&metric.bytes, page),
                "page {page}"
            );
        }
        let third = crate::pdf::page_text(&both.bytes, 2);
        assert!(third.iter().any(|t| t == "6-6-6"), "{third:?}");
        assert!(
            third
                .iter()
                .any(|t| t == "Box: half-breadths, feet-inches-eighths"),
            "{third:?}"
        );
        let fourth = crate::pdf::page_text(&both.bytes, 3);
        assert!(
            fourth
                .iter()
                .any(|t| t == "Box: heights on buttocks, feet-inches-eighths"),
            "{fourth:?}"
        );
    }

    #[test]
    fn long_tables_continue_with_the_header_repeated() {
        // 40 stations are more rows than a page holds.
        let doc = pdf(&box_table(40, &[1.0], &[1.0]), "Box", false).unwrap();
        assert_eq!(doc.pages, 4, "two pages for each table");
        for page in 0..2 {
            let text = crate::pdf::page_text(&doc.bytes, page);
            assert!(text.iter().any(|t| t == "Station"), "page {page}");
        }
        // 20 waterlines are more columns than a page holds.
        let wls: Vec<f64> = (1..=20).map(|i| i as f64 * 0.1).collect();
        let doc = pdf(&box_table(5, &wls, &[1.0]), "Box", false).unwrap();
        assert_eq!(doc.pages, 3, "two pages of half-breadths, one of buttocks");
        for page in 0..2 {
            let text = crate::pdf::page_text(&doc.bytes, page);
            for head in ["Station", "x [m]"] {
                assert!(text.iter().any(|t| t == head), "{head} on page {page}");
            }
        }
        let second = crate::pdf::page_text(&doc.bytes, 1);
        assert!(second.iter().any(|t| t == "B/2"), "{second:?}");
    }

    #[test]
    fn page_markers_follow_the_document_language() {
        let table = box_table(40, &[1.0], &[1.0]);
        let en = pdf(&table, "Box", false).unwrap();
        let text = crate::pdf::page_text(&en.bytes, 0);
        assert!(text.iter().any(|t| t == "Page 1 of 2"), "{text:?}");
        let tr = pdf_tr(&table, "Box", false, Tr::new(Locale::Tr)).unwrap();
        let text = crate::pdf::page_text(&tr.bytes, 1);
        assert!(text.iter().any(|t| t == "Sayfa 2 / 2"), "{text:?}");
        assert!(!text.iter().any(|t| t.starts_with("Page ")), "{text:?}");
    }

    #[test]
    fn an_empty_table_is_an_error() {
        let mut table = box_table(5, &[1.0], &[1.0]);
        table.stations.clear();
        let err = pdf(&table, "Box", false).unwrap_err();
        assert!(err.contains("nothing to tabulate"), "{err}");
    }

    #[test]
    fn turkish_offsets_html_and_pdf_localize_headings_and_render_all_glyphs() {
        let tr = Tr::new(Locale::Tr);
        let mut table = box_table(5, &[1.0], &[1.0]);

        let page = html_tr(&table, "Kutu <ofset>", tr);
        assert!(page.contains("<html lang=\"tr\">"));
        assert!(page.contains("Kutu &lt;ofset&gt;"));
        for want in [
            "Su hatlarında yarı genişlikler",
            "omurga z",
            "küpeşte z",
            "Boyuna kesitlerde (Bato hatlarında) yükseklikler",
        ] {
            assert!(page.contains(want), "missing `{want}` in Turkish HTML");
        }

        let doc = pdf_tr(&table, "Kutu", true, tr).unwrap();
        assert!(doc.missing.is_empty(), "{:?}", doc.missing);
        let shown = crate::pdf::shown_text(&doc.bytes);
        for want in [
            "Posta",
            "Omurga",
            "Küpeşte",
            "Kutu: yarı genişlikler, milimetre",
            "Kutu: yarı genişlikler, fit-inç-sekizlik",
            "Kutu: boyuna kesit yükseklikleri, milimetre",
            crate::not_validated_note(Locale::Tr),
        ] {
            assert!(shown.iter().any(|t| t == want), "{want} in {shown:?}");
        }

        table.stations.clear();
        let err = pdf_tr(&table, "Kutu", false, tr).unwrap_err();
        assert!(err.contains("posta yok"), "{err}");
    }
}
