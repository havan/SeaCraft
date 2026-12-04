//! The offsets fit against tables written from closed forms, never from SeaCraft geometry.
//!
//! Oracles: `docs/oracles.md` §56 (the Wigley closed forms of §44, reached through a table).

use seacraft_core::hydro::{Hull, HydroOptions, Hydrostatics};
use seacraft_core::math::Vec3;
use seacraft_core::offsets_fit::{
    fit, issues, leave_out, resolve, FitOptions, FitWarning, LeaveOut,
};
use seacraft_core::offsets_import::{OffsetsTable, StationOffsets};
use seacraft_core::Surface;

const L: f64 = 10.0;
const B: f64 = 1.0;
const T: f64 = 0.625;
const D: f64 = 1.0;

/// Wigley's half-breadth (`examples/wigley.rs`): parabolic below T, wall-sided above.
fn wigley_y(x: f64, z: f64) -> f64 {
    let xi = 2.0 * x / L - 1.0;
    let zeta = ((T - z) / T).max(0.0);
    0.5 * B * (1.0 - xi * xi) * (1.0 - zeta * zeta)
}

fn wigley_table(xs: &[f64], wls: &[f64], profiles: bool) -> OffsetsTable {
    let stations = xs
        .iter()
        .map(|&x| StationOffsets {
            x,
            keel_z: 0.0,
            sheer_z: D,
            sheer_half_breadth: Some(wigley_y(x, D)),
            half_breadths: wls.iter().map(|&z| (z, wigley_y(x, z))).collect(),
            buttocks: vec![],
            chines: vec![],
        })
        .collect();
    let (stem, stern) = if profiles {
        (vec![(0.0, L), (D, L)], vec![(0.0, 0.0), (D, 0.0)])
    } else {
        (vec![], vec![])
    };
    OffsetsTable {
        keel_datum: None,
        stations,
        stem,
        stern,
    }
}

fn steps(from: f64, to: f64, step: f64) -> Vec<f64> {
    let n = ((to - from) / step).round() as usize;
    (0..=n).map(|i| from + step * i as f64).collect()
}

/// Upright hydrostatics at `draft`, midship section at the middle of the waterline.
fn measure(s: &Surface, draft: f64) -> Hydrostatics {
    let opts0 = FitOptions::default();
    let hull = Hull::new(s, opts0.subdivision);
    let mut opts = HydroOptions::from_surface(s, opts0.subdivision);
    opts.draft = draft;
    opts.mainframe_x = None;
    let first = hull.hydrostatics(&opts);
    opts.mainframe_x = Some(first.wl_aft_x + 0.5 * first.lwl);
    hull.hydrostatics(&opts)
}

fn rel(got: f64, want: f64) -> f64 {
    (got - want).abs() / want.abs()
}

fn assert_wigley(s: &Surface, case: &str) {
    let h = measure(s, T);
    let v = 4.0 / 9.0 * L * B * T;
    println!(
        "{case}: V {:.5} ({:+.3} %) Cb {:.5} BWL {:.5} LWL {:.5}",
        h.volume_m3,
        100.0 * (h.volume_m3 - v) / v,
        h.block_coefficient,
        h.bwl,
        h.lwl
    );
    assert!(
        rel(h.volume_m3, v) < 0.001,
        "{case}: volume {}",
        h.volume_m3
    );
    assert!(
        (h.block_coefficient - 4.0 / 9.0).abs() < 5e-4,
        "{case}: Cb {}",
        h.block_coefficient
    );
    assert!(rel(h.bwl, B) < 5e-4, "{case}: BWL {}", h.bwl);
    assert!(rel(h.lwl, L) < 5e-4, "{case}: LWL {}", h.lwl);
}

#[test]
fn wigley_from_its_equation_with_closed_ends() {
    let table = wigley_table(&steps(0.0, L, 0.5), &steps(0.0625, D, 0.0625), false);
    let (s, _) = fit(&table, &FitOptions::default()).unwrap();
    assert_wigley(&s, "closed ends");
}

#[test]
fn wigley_from_its_equation_with_end_profiles() {
    let table = wigley_table(&steps(0.5, L - 0.5, 0.5), &steps(0.0625, D, 0.0625), true);
    let (s, _) = fit(&table, &FitOptions::default()).unwrap();
    assert_wigley(&s, "end profiles");
}

#[test]
fn report_says_how_far_the_table_is() {
    let table = wigley_table(&steps(0.0, L, 0.5), &steps(0.0625, D, 0.0625), false);
    let (_, r) = fit(&table, &FitOptions::default()).unwrap();
    println!(
        "report: worst {:.5} mean {:.5} passes {} gap {:.2e}",
        r.worst_m, r.mean_m, r.passes, r.vertex_gap_m
    );
    assert!(r.worst_m < 0.001, "worst {}", r.worst_m);
    assert!(r.vertex_gap_m < 1e-4, "gap {}", r.vertex_gap_m);
    assert_eq!(r.stations.len(), table.stations.len());
    // The two ends lie on the centreline: a line, not a section to measure.
    let inner = &r.stations[1..r.stations.len() - 1];
    assert!(inner.iter().all(|st| st.points > 0));
    assert_eq!(r.stations[0].points, 0);
}

#[test]
fn fit_needs_two_stations() {
    let table = wigley_table(&[5.0], &[0.25, 0.5], false);
    let e = fit(&table, &FitOptions::default()).unwrap_err();
    assert!(e.contains("two stations"), "{e}");
}

#[test]
fn sparse_station_is_warned() {
    let mut table = wigley_table(&steps(0.0, L, 1.0), &steps(0.125, D, 0.125), false);
    table.stations[5].half_breadths.truncate(1);
    let (_, r) = fit(&table, &FitOptions::default()).unwrap();
    assert!(r.warnings.iter().any(|w| matches!(
        w,
        FitWarning::SparseStation { x, points: 1 } if (*x - 5.0).abs() < 1e-9
    )));
}

/// A waterline cell that disagrees with the other offsets (a typing slip, 0.1 for 0.41) is refused,
/// naming the station and the waterline.
#[test]
fn fit_refuses_offsets_that_disagree() {
    let mut table = wigley_table(&steps(0.0, L, 1.0), &steps(0.125, D, 0.125), false);
    let st = &mut table.stations[2];
    // Waterline 0.5 m says 0.1, but the waterlines below and above it are near 0.3.
    st.half_breadths[3] = (0.5, 0.1);
    let e = fit(&table, &FitOptions::default()).unwrap_err();
    assert!(e.contains("2.000") && e.contains("0.500"), "{e}");
}

/// A top waterline at the sheer height, written a hair above it (the export rounds waterline
/// heights to 4 decimals, a printed table to its precision), is the sheer: within 1 mm silently,
/// within the slip limit with a warning. Further past the sheer it is refused.
#[test]
fn a_reading_just_past_the_sheer_is_the_sheer() {
    for (above, warned) in [(0.0005, false), (0.004, true)] {
        let mut table = wigley_table(&steps(0.0, L, 1.0), &steps(0.125, D, 0.125), false);
        for st in &mut table.stations {
            st.half_breadths.last_mut().unwrap().0 = D + above;
        }
        let (_, r) = fit(&table, &FitOptions::default())
            .unwrap_or_else(|e| panic!("{above} m past the sheer: {e}"));
        let disagree = r
            .warnings
            .iter()
            .any(|w| matches!(w, FitWarning::PastSheer { .. }));
        assert_eq!(disagree, warned, "{above} m: {:?}", r.warnings);
    }
    let mut table = wigley_table(&steps(0.0, L, 1.0), &steps(0.125, D, 0.125), false);
    table.stations[3].half_breadths.last_mut().unwrap().0 = D + 0.05;
    let Err(e) = fit(&table, &FitOptions::default()) else {
        panic!("50 mm past the sheer is refused");
    };
    assert!(e.contains("3.000") && e.contains("beyond the sheer"), "{e}");
}

/// The demo's table at the defaults the CLI and the Offsets view use (21 stations, 6 waterlines,
/// 4 buttocks), whose top waterline is the sheer height, read back. Frozen SeaCraft output
/// (`docs/oracles.md` §56).
#[test]
fn demo_default_table_round_trip() {
    use seacraft_core::offsets;
    let src = seacraft_core::demo::demo_hull(true);
    let hull = Hull::new(&src, FitOptions::default().subdivision);
    let wls = offsets::default_waterlines(&hull, 6);
    let bts = offsets::default_buttocks(&hull, 4);
    let table = offsets::table_of_offsets(&hull, 21, &wls, &bts);
    let ends = offsets::end_stations(&hull, &wls, &bts);
    for (layout, csv) in [
        ("long", offsets::csv_long(&table, &ends)),
        ("wide", offsets::csv_wide(&table, &ends)),
    ] {
        let parsed = seacraft_core::offsets_import::parse(&csv).unwrap();
        let (s, r) =
            fit(&parsed, &FitOptions::default()).unwrap_or_else(|e| panic!("{layout}: {e}"));
        let (want, got) = (measure(&src, 0.62), measure(&s, 0.62));
        let dv = (got.volume_m3 - want.volume_m3) / want.volume_m3;
        println!(
            "demo default table ({layout}): worst {:.5} mean {:.5} V {:+.3} %",
            r.worst_m,
            r.mean_m,
            100.0 * dv
        );
        assert!(r.worst_m < 0.006, "{layout}: worst {}", r.worst_m);
        assert!(dv.abs() < 0.005, "{layout}: volume {:+.3} %", 100.0 * dv);
    }
}

/// The kayık example, decked, with a keel that rises steeply into its stem and stern: its table of
/// offsets read back. The correction pulls the net's lowest control point below the table's keel to
/// bring the refined keel down onto it, and SeaCraft measures drafts from the lowest control point,
/// so the report says by how much, warns, and converts a draft read off the drawing: at the
/// converted draft the fitted hull floats with the example's volume.
#[test]
fn kayik_round_trip_converts_the_draft_to_the_net_keel() {
    use seacraft_core::examples::{build, Example};
    use seacraft_core::offsets;
    let (src, _) = build(Example::Kayik9m).unwrap();
    let t = src.settings.draft;
    let hull = Hull::new(&src, FitOptions::default().subdivision);
    let wls = offsets::default_waterlines(&hull, 12);
    let bts = offsets::default_buttocks(&hull, 6);
    let table = offsets::table_of_offsets(&hull, 24, &wls, &bts);
    let ends = offsets::end_stations(&hull, &wls, &bts);
    let parsed = seacraft_core::offsets_import::parse(&offsets::csv_long(&table, &ends)).unwrap();
    let (s, r) = fit(&parsed, &FitOptions::default()).unwrap();
    let (want, got) = (measure(&src, t), measure(&s, r.draft_from_table(t)));
    println!(
        "kayik: keel below table {:.4} worst {:.5} V {:.4} vs {:.4} ({:+.3} %)",
        r.keel_below_table_m,
        r.worst_m,
        got.volume_m3,
        want.volume_m3,
        100.0 * (got.volume_m3 - want.volume_m3) / want.volume_m3
    );
    assert!(r.keel_below_table_m > 0.01, "{}", r.keel_below_table_m);
    assert!(r
        .warnings
        .iter()
        .any(|w| matches!(w, FitWarning::KeelDatum { .. })));
    assert!(
        rel(got.volume_m3, want.volume_m3) < 0.015,
        "volume {} vs {}",
        got.volume_m3,
        want.volume_m3
    );
}

/// A printed table read off a drawing to the nearest eighth of an inch: the demo's offsets rounded
/// to 3.175 mm. Its waterlines and buttocks then disagree by a few millimetres at the bilge (5.5 mm
/// at x = 6.3, measured), which is drawing precision, not a slip: the table is fitted, and the
/// report names the disagreement.
#[test]
fn a_table_rounded_to_an_eighth_of_an_inch_is_fitted_with_a_warning() {
    use seacraft_core::offsets;
    let src = seacraft_core::demo::demo_hull(true);
    let hull = Hull::new(&src, FitOptions::default().subdivision);
    let wls = offsets::default_waterlines(&hull, 10);
    let bts = offsets::default_buttocks(&hull, 5);
    let table = offsets::table_of_offsets(&hull, 20, &wls, &bts);
    let ends = offsets::end_stations(&hull, &wls, &bts);
    let mut parsed =
        seacraft_core::offsets_import::parse(&offsets::csv_long(&table, &ends)).unwrap();
    let eighth = |v: f64| (v / 0.003175).round() * 0.003175;
    for st in &mut parsed.stations {
        st.keel_z = eighth(st.keel_z);
        st.sheer_z = eighth(st.sheer_z);
        st.sheer_half_breadth = st.sheer_half_breadth.map(eighth);
        st.half_breadths.iter_mut().for_each(|r| r.1 = eighth(r.1));
        st.buttocks.iter_mut().for_each(|r| r.1 = eighth(r.1));
    }
    let (_, r) = fit(&parsed, &FitOptions::default()).expect("drawing precision is not refused");
    let by: Vec<f64> = r
        .warnings
        .iter()
        .filter_map(|w| match w {
            FitWarning::Disagreement { by_m, .. } => Some(*by_m),
            _ => None,
        })
        .collect();
    assert!(
        !by.is_empty(),
        "the disagreement is reported: {:?}",
        r.warnings
    );
    assert!(by.iter().all(|&d| d > 0.001 && d < 0.01), "{by:?}");
    assert!(r.worst_m < 0.007, "worst {}", r.worst_m);
}

/// A box-like table: both ends are transoms, closed by a creased face.
#[test]
fn transom_end_is_closed_and_creased() {
    let stations = steps(0.0, 4.0, 0.5)
        .into_iter()
        .map(|x| StationOffsets {
            x,
            keel_z: 0.0,
            sheer_z: 1.0,
            sheer_half_breadth: Some(0.5),
            half_breadths: steps(0.25, 0.75, 0.25)
                .into_iter()
                .map(|z| (z, 0.5))
                .collect(),
            buttocks: vec![(0.25, 0.0), (0.5, 0.0)],
            chines: vec![],
        })
        .collect();
    let table = OffsetsTable {
        keel_datum: None,
        stations,
        stem: vec![],
        stern: vec![],
    };
    let (s, _) = fit(&table, &FitOptions::default()).unwrap();
    let aft = s
        .faces
        .iter()
        .position(|f| f.len() > 4 && f.iter().all(|&p| s.points[p].p.x.abs() < 1e-6))
        .expect("a transom face at x = 0");
    let ring = &s.faces[aft];
    for k in 0..ring.len() {
        let (a, b) = (ring[k], ring[(k + 1) % ring.len()]);
        let e = s
            .edges
            .iter()
            .find(|e| (e.a == a && e.b == b) || (e.a == b && e.b == a))
            .unwrap();
        assert!(e.crease, "transom edge {a}-{b} not creased");
    }
    // The bilge corner is not creased, so the fit rounds it: 2.1 % short of 4 x 1 x 0.5 when
    // measured (frozen SeaCraft output, not an oracle); this test is about the transom.
    let h = measure(&s, 0.5);
    println!("box: V {:.5}", h.volume_m3);
    assert!(rel(h.volume_m3, 2.0) < 0.03, "box volume {}", h.volume_m3);
}

// ---- Hard chines (Task 2b) ----

/// Edges of the net whose both ends lie within 1 mm of `(y, z)` as a function of `x`.
fn edges_along(s: &Surface, on: impl Fn(Vec3) -> bool) -> Vec<bool> {
    s.edges
        .iter()
        .filter(|e| on(s.points[e.a].p) && on(s.points[e.b].p) && e.a != e.b)
        .map(|e| e.crease)
        .collect()
}

/// A V-bottom prism with transoms: keel (0, 0), chine (0.5, 0.2), sheer (0.6, 0.6), 4 m long.
/// Volume to T = 0.4 by hand: below the chine `∫₀^0.2 2.5 z dz = 0.05`, above it
/// `∫_0.2^0.4 (0.5 + 0.25 (z − 0.2)) dz = 0.105`, so `2 × 4 × 0.155 = 1.24 m³`.
#[test]
fn v_bottom_prism_with_transoms() {
    let stations = steps(0.0, 4.0, 0.5)
        .into_iter()
        .map(|x| StationOffsets {
            x,
            keel_z: 0.0,
            sheer_z: 0.6,
            sheer_half_breadth: Some(0.6),
            half_breadths: vec![(0.1, 0.25), (0.3, 0.525), (0.5, 0.575)],
            buttocks: vec![],
            chines: vec![(0.5, 0.2)],
        })
        .collect();
    let table = OffsetsTable {
        keel_datum: None,
        stations,
        stem: vec![],
        stern: vec![],
    };
    let (s, r) = fit(&table, &FitOptions::default()).unwrap();
    let h = measure(&s, 0.4);
    println!("v-bottom: V {:.5} worst {:.5}", h.volume_m3, r.worst_m);
    assert!(rel(h.volume_m3, 1.24) < 1e-3, "volume {}", h.volume_m3);
    assert!(r.worst_m < 1e-4, "worst {}", r.worst_m);
    let chine = edges_along(&s, |p| (p.y - 0.5).abs() < 1e-3 && (p.z - 0.2).abs() < 1e-3);
    assert_eq!(chine.len(), 8, "chine edges");
    assert!(chine.iter().all(|&c| c), "every chine edge creased");
}

/// Tumblehome: an elliptic section `y = sqrt(1 − ((z − 0.5)/0.5)²)` (buttocks give its round bottom), widest (1 m) at `z` 0.5 and
/// 0.6 m wide at its sheer, `z` 0.9, on a 4 m prism. It is fitted keel to sheer in order, never
/// folded back from the sheer to the beam. Midship area to `T` 0.5, half the ellipse: `π · 1 · 0.5 / 2
/// = 0.7854` m².
#[test]
fn tumblehome_is_fitted_in_order() {
    let y = |z: f64| (1.0 - ((z - 0.5) / 0.5).powi(2)).max(0.0).sqrt();
    let stations = steps(0.0, 4.0, 0.5)
        .into_iter()
        .map(|x| StationOffsets {
            x,
            keel_z: 0.0,
            sheer_z: 0.9,
            sheer_half_breadth: Some(y(0.9)),
            half_breadths: steps(0.05, 0.85, 0.05)
                .into_iter()
                .map(|z| (z, y(z)))
                .collect(),
            // The round bottom below the first waterline.
            buttocks: steps(0.1, 0.4, 0.1)
                .into_iter()
                .map(|b| (b, 0.5 - 0.5 * (1.0 - b * b).sqrt()))
                .collect(),
            chines: vec![],
        })
        .collect();
    let table = OffsetsTable {
        keel_datum: None,
        stations,
        stem: vec![],
        stern: vec![],
    };
    let (s, r) = fit(&table, &FitOptions::default()).unwrap();
    let h = measure(&s, 0.5);
    let area = std::f64::consts::PI * 0.5 / 2.0;
    println!(
        "tumblehome: Am {:.5} worst {:.5}",
        h.mainframe_area_m2, r.worst_m
    );
    assert!(r.worst_m < 0.002, "worst {}", r.worst_m);
    assert!(
        rel(h.mainframe_area_m2, area) < 0.005,
        "Am {} vs {area}",
        h.mainframe_area_m2
    );
}

/// A waterline cell typed ten times too wide (4.8 for 0.48) lies far outside the section the other
/// readings draw: refused with its station, not folded into the net.
#[test]
fn a_cell_far_outside_the_section_is_refused() {
    let mut table = wigley_table(&steps(0.0, L, 1.0), &steps(0.125, D, 0.125), false);
    // The top waterline below the sheer, z 0.875: nothing but the sheer lies above it.
    let r = &mut table.stations[2].half_breadths[6];
    assert_eq!(r.0, 0.875);
    r.1 *= 10.0;
    let Err(e) = fit(&table, &FitOptions::default()) else {
        panic!("the stray cell is refused");
    };
    assert!(e.contains("x = 2.000"), "{e}");
}

/// More rows than [`MAX_ROWS`] are refused: such a fit takes minutes and gains nothing a table's
/// readings can show.
#[test]
fn fit_refuses_too_many_rows() {
    let table = wigley_table(&steps(0.0, L, 1.0), &steps(0.125, D, 0.125), false);
    let opts = FitOptions {
        rows: seacraft_core::offsets_fit::MAX_ROWS + 1,
        ..FitOptions::default()
    };
    let Err(e) = fit(&table, &opts) else {
        panic!("refused");
    };
    assert!(e.contains("64"), "{e}");
}

/// A station that gives nothing between its keel and sheer heights, or no half-breadth at the
/// sheer, is refused with its `x`: the fit would invent the section (a hull pinched to a point,
/// or one that stops at the top waterline).
#[test]
fn a_station_without_its_section_is_refused() {
    let base = wigley_table(&steps(0.0, L, 1.0), &steps(0.125, D, 0.125), false);
    let mut empty = base.clone();
    empty.stations[4].half_breadths.clear();
    empty.stations[4].sheer_half_breadth = None;
    let mut no_sheer = base.clone();
    no_sheer.stations[4].sheer_half_breadth = None;
    no_sheer.stations[4].half_breadths.retain(|r| r.0 <= 0.5);
    let mut bare = base.clone();
    bare.stations[4].half_breadths.clear();
    for (what, t) in [
        ("empty", empty),
        ("no sheer half-breadth", no_sheer),
        ("bare", bare),
    ] {
        let e = fit(&t, &FitOptions::default())
            .err()
            .unwrap_or_else(|| panic!("{what}: fitted"));
        assert!(e.contains("x = 4.000"), "{what}: {e}");
    }
}

/// A refusal that comes from one station is an issue with its remedy: a slip names the reading to
/// leave out, and leaving it out lets the table fit through the rest.
#[test]
fn a_slip_is_an_issue_whose_reading_can_be_left_out() {
    let mut table = wigley_table(&steps(0.0, L, 1.0), &steps(0.125, D, 0.125), false);
    table.stations[2].half_breadths[3] = (0.5, 0.1);
    let found = issues(&table, &FitOptions::default()).unwrap();
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].message.contains("2.000"), "{}", found[0].message);
    assert_eq!(
        found[0].leave_out,
        LeaveOut::Reading {
            x: 2.0,
            y: 0.1,
            z: 0.5
        }
    );
    let fixed = leave_out(&table, &[found[0].leave_out.clone()]);
    assert_eq!(
        fixed.stations[2].half_breadths.len(),
        table.stations[2].half_breadths.len() - 1
    );
    let (_, r) = fit(&fixed, &FitOptions::default()).unwrap();
    assert!(r.worst_m < 0.002, "worst {}", r.worst_m);
    // resolve does the same in one call.
    let (resolved, applied) = resolve(&table, &FitOptions::default()).unwrap();
    assert_eq!(applied.len(), 1);
    assert_eq!(resolved, fixed);
}

/// A station the fit cannot read (blank cells where the table reads waterlines) can only be left
/// out whole; a table with nothing wrong has no issues.
#[test]
fn a_blank_station_is_left_out_whole() {
    let mut table = wigley_table(&steps(0.0, L, 1.0), &steps(0.125, D, 0.125), false);
    assert!(issues(&table, &FitOptions::default()).unwrap().is_empty());
    table.stations[4].half_breadths.clear();
    let (resolved, applied) = resolve(&table, &FitOptions::default()).unwrap();
    assert_eq!(applied.len(), 1);
    assert_eq!(applied[0].leave_out, LeaveOut::Station { x: 4.0 });
    assert_eq!(resolved.stations.len(), table.stations.len() - 1);
    fit(&resolved, &FitOptions::default()).unwrap();
}

/// The container ship's bulbous bow makes its forward end station two pieces (the bulb's tip
/// below, the stem above), which the fit cannot read: resolved, the tip's waterline reading is left
/// out and the hull fits. Frozen SeaCraft output (`docs/oracles.md` §56).
#[test]
fn the_container_ship_fits_without_its_bulb_stations() {
    use seacraft_core::examples::{build, Example};
    use seacraft_core::offsets;
    let (src, _) = build(Example::Container230m).unwrap();
    let hull = Hull::new(&src, FitOptions::default().subdivision);
    let wls = offsets::default_waterlines(&hull, 6);
    let bts = offsets::default_buttocks(&hull, 4);
    let table = offsets::table_of_offsets(&hull, 21, &wls, &bts);
    let ends = offsets::end_stations(&hull, &wls, &bts);
    let parsed = seacraft_core::offsets_import::parse(&offsets::csv_wide(&table, &ends)).unwrap();
    assert!(
        fit(&parsed, &FitOptions::default()).is_err(),
        "the bulb is refused"
    );
    let (resolved, applied) = resolve(&parsed, &FitOptions::default()).unwrap();
    println!(
        "container: left out {:?}",
        applied.iter().map(|i| &i.leave_out).collect::<Vec<_>>()
    );
    assert!(!applied.is_empty());
    assert!(
        applied.iter().all(|i| i.x > 200.0),
        "only bow stations: {applied:?}"
    );
    let (s, r) = fit(&resolved, &FitOptions::default()).unwrap();
    let t = src.settings.draft;
    let (want, got) = (measure(&src, t), measure(&s, r.draft_from_table(t)));
    println!(
        "container: worst {:.4} mean {:.4} V {:+.3} %",
        r.worst_m,
        r.mean_m,
        100.0 * (got.volume_m3 - want.volume_m3) / want.volume_m3
    );
    assert!(r.worst_m < 0.15, "worst {}", r.worst_m);
    assert!(rel(got.volume_m3, want.volume_m3) < 0.015);
}

/// A table of keels and sheers alone, with no waterline, buttock or chine anywhere, is refused:
/// every section would be invented.
#[test]
fn a_table_without_readings_is_refused() {
    let mut table = wigley_table(&steps(0.0, L, 1.0), &[], false);
    table
        .stations
        .iter_mut()
        .for_each(|s| s.half_breadths.clear());
    let Err(e) = fit(&table, &FitOptions::default()) else {
        panic!("fitted from keels and sheers alone");
    };
    assert!(e.contains("no waterlines, buttocks or chines"), "{e}");
}

/// A pointed end with its sheer half-breadth left blank, as a printed table leaves the stem's: its
/// section is the stem line from keel to sheer, not a point at the keel.
#[test]
fn a_pointed_end_without_its_sheer_half_breadth_keeps_its_height() {
    let mut table = wigley_table(&steps(0.0, L, 1.0), &steps(0.125, D, 0.125), false);
    for st in [0, table.stations.len() - 1] {
        table.stations[st].sheer_half_breadth = None;
        table.stations[st].half_breadths.clear();
    }
    let (s, _) = fit(&table, &FitOptions::default()).unwrap();
    for end in [0.0, L] {
        let top = s
            .points
            .iter()
            .filter(|p| (p.p.x - end).abs() < 1e-9)
            .map(|p| p.p.z)
            .fold(f64::NEG_INFINITY, f64::max);
        assert!(
            (top - D).abs() < 0.01,
            "x = {end}: the end reaches z = {top}"
        );
    }
}

/// A box section whose bottom corner is the widest reading (sides rounded 1 mm inside it), with a
/// bottom buttock 1 mm up: read round in order, not folded back or refused.
#[test]
fn a_box_widest_at_its_bottom_corner_is_read_in_order() {
    for bt in [0.30, 0.20] {
        let st = |x: f64| StationOffsets {
            x,
            keel_z: 0.0,
            sheer_z: 1.0,
            sheer_half_breadth: Some(0.499),
            half_breadths: vec![(0.25, 0.499), (0.5, 0.499), (0.75, 0.499)],
            buttocks: vec![(bt, 0.001), (0.5, 0.0)],
            chines: vec![],
        };
        let table = OffsetsTable {
            keel_datum: None,
            stations: vec![st(0.0), st(1.0), st(2.0)],
            stem: vec![],
            stern: vec![],
        };
        let (_, r) =
            fit(&table, &FitOptions::default()).unwrap_or_else(|e| panic!("buttock {bt}: {e}"));
        // Folded back, the bottom buttock pulls the hull 23 mm off the readings (0.30), or the
        // table is refused as a cell jutting out (0.20).
        assert!(r.worst_m < 0.003, "buttock {bt}: worst {}", r.worst_m);
    }
}

/// A station in an overhang, whose section lies above the table's top waterline and inside its
/// first buttock (the yacht example's bow, x = 9.55), gives nothing between its keel and sheer
/// because there is nothing the table could read there: it is fitted from its keel and sheer, with
/// the sparse warning, not refused as a station with blank cells.
#[test]
fn an_overhang_station_above_every_waterline_is_fitted() {
    let mut table = wigley_table(&steps(0.0, L, 1.0), &steps(0.125, 0.75, 0.125), false);
    let x = 9.5;
    table.stations.insert(
        10,
        StationOffsets {
            x,
            keel_z: 0.8,
            sheer_z: D,
            sheer_half_breadth: Some(wigley_y(x, D)),
            half_breadths: vec![],
            buttocks: vec![],
            chines: vec![],
        },
    );
    let (_, r) = fit(&table, &FitOptions::default()).unwrap_or_else(|e| panic!("{e}"));
    assert!(
        r.warnings
            .iter()
            .any(|w| matches!(w, FitWarning::SparseStation { x, .. } if *x == 9.5)),
        "{:?}",
        r.warnings
    );
    // The same station with a waterline the table reads elsewhere between its keel and sheer
    // has a blank cell: refused.
    table.stations[0].half_breadths.push((0.9, 0.0));
    let Err(e) = fit(&table, &FitOptions::default()) else {
        panic!("a blank cell at a waterline the table reads is refused");
    };
    assert!(e.contains("x = 9.500"), "{e}");
}

/// Chines that meet (two at one point, one on the keel or at the sheer) are refused with the
/// station, never a panic: meeting chines are the obvious stand-in for a chine that ends partway.
#[test]
fn chines_that_meet_are_refused() {
    let table = |at: usize, chines: Vec<(f64, f64)>| OffsetsTable {
        keel_datum: None,
        stations: steps(0.0, 2.0, 0.5)
            .into_iter()
            .enumerate()
            .map(|(i, x)| StationOffsets {
                x,
                keel_z: 0.0,
                sheer_z: 0.6,
                sheer_half_breadth: Some(0.6),
                half_breadths: vec![(0.1, 0.25), (0.5, 0.575)],
                buttocks: vec![],
                chines: if i == at {
                    chines.clone()
                } else {
                    vec![(0.4, 0.15), (0.55, 0.3)]
                },
            })
            .collect(),
        stem: vec![],
        stern: vec![],
    };
    for (what, chines) in [
        ("two chines at one point", vec![(0.4, 0.15), (0.4, 0.15)]),
        ("a chine on the keel", vec![(0.0, 0.0), (0.55, 0.3)]),
        ("a chine at the sheer", vec![(0.4, 0.15), (0.6, 0.6)]),
    ] {
        let r = std::panic::catch_unwind(|| fit(&table(2, chines.clone()), &FitOptions::default()));
        let r = r.unwrap_or_else(|_| panic!("{what}: panicked"));
        let e = r.err().unwrap_or_else(|| panic!("{what}: fitted"));
        assert!(
            e.contains("x = 1.000") && e.contains("chine"),
            "{what}: {e}"
        );
    }
}

/// A flat-bottom skiff: rocker `z = 0.05 ((x − 2)/2)²`, chine at the bottom's height with
/// half-breadth `0.5 (1 − (x/4)²)`, straight flared sides, a raked stem at `x` 4 to 4.2.
#[test]
fn flat_bottom_skiff_with_a_stem_profile() {
    let rocker = |x: f64| 0.05 * ((x - 2.0) / 2.0).powi(2);
    let sheer = |x: f64| 0.5 + 0.05 * x;
    let chine = |x: f64| 0.5 * (1.0 - (x / 4.0).powi(2));
    let side = |x: f64, z: f64| chine(x) + 0.15 * (z - rocker(x)) / (sheer(x) - rocker(x));
    let stations: Vec<StationOffsets> = steps(0.0, 3.5, 0.5)
        .into_iter()
        .map(|x| StationOffsets {
            x,
            keel_z: rocker(x),
            sheer_z: sheer(x),
            sheer_half_breadth: Some(chine(x) + 0.15),
            half_breadths: [0.15, 0.3, 0.45]
                .iter()
                .filter(|&&z| z > rocker(x) + 1e-3)
                .map(|&z| (z, side(x, z)))
                .collect(),
            buttocks: vec![(0.5 * chine(x), rocker(x))],
            chines: vec![(chine(x), rocker(x))],
        })
        .collect();
    let table = OffsetsTable {
        keel_datum: None,
        stations,
        stem: vec![(rocker(4.0), 4.0), (sheer(4.0), 4.2)],
        stern: vec![],
    };
    let (s, r) = fit(&table, &FitOptions::default()).unwrap();
    println!("skiff: worst {:.5} mean {:.5}", r.worst_m, r.mean_m);
    assert!(r.worst_m < 1e-3, "worst {}", r.worst_m);
    // Creases between two faces (boundaries are creased by the kernel anyway): the transom's
    // 15 edges between its rows, and the chine's 7 station gaps and one into the stem column.
    let faces = s.edge_face_counts();
    let creased = s
        .edges
        .iter()
        .zip(&faces)
        .filter(|(e, &f)| e.crease && f == 2)
        .count();
    assert_eq!(creased, 15 + 8, "interior creased edges");
    let h = measure(&s, 0.1);
    assert!(
        !h.warnings
            .iter()
            .any(|w| w.code == "open_hull_lid_submerged"),
        "closed below the waterline"
    );
}

// ---- Round trip through `seacraft offsets --csv` (Task 3) ----

/// The demo hull's offsets written as CSV and read back: the fitted hull passes within the
/// tolerance of every reading, and floats at the design draft with the demo's displacement.
/// Frozen SeaCraft output (`docs/oracles.md` §56), not an external oracle.
#[test]
fn demo_round_trip_through_csv() {
    use seacraft_core::offsets;
    let src = seacraft_core::demo::demo_hull(true);
    let level = FitOptions::default().subdivision;
    let hull = Hull::new(&src, level);
    let wls = offsets::default_waterlines(&hull, 12);
    let bts = offsets::default_buttocks(&hull, 6);
    let table = offsets::table_of_offsets(&hull, 24, &wls, &bts);
    let ends = offsets::end_stations(&hull, &wls, &bts);
    let csv = offsets::csv_long(&table, &ends);
    let parsed = seacraft_core::offsets_import::parse(&csv).unwrap();
    assert_eq!(parsed.stations.len(), 26);
    let (s, r) = fit(&parsed, &FitOptions::default()).unwrap();
    let (want, got) = (measure(&src, 0.62), measure(&s, 0.62));
    println!(
        "demo round trip: worst {:.5} mean {:.5} passes {} V {:.4} vs {:.4} ({:+.3} %)",
        r.worst_m,
        r.mean_m,
        r.passes,
        got.volume_m3,
        want.volume_m3,
        100.0 * (got.volume_m3 - want.volume_m3) / want.volume_m3
    );
    assert!(r.worst_m < 0.006, "worst {}", r.worst_m);
    assert!(
        rel(got.volume_m3, want.volume_m3) < 0.003,
        "volume {} vs {}",
        got.volume_m3,
        want.volume_m3
    );
}

/// The draft on the drawing is measured from the drawing's keel, which a station left out may
/// hold: the conversion keeps that keel, not the keel of the stations that remain, and a draft
/// whose waterline would fall below the fitted hull is refused.
#[test]
fn a_draft_is_from_the_drawings_keel_when_its_station_is_left_out() {
    let mut table = wigley_table(&steps(0.0, L, 1.0), &steps(0.125, D, 0.125), false);
    table.stations[4].keel_z = -0.3;
    let kept = leave_out(&table, &[LeaveOut::Station { x: 4.0 }]);
    let (s, r) = fit(&kept, &FitOptions::default()).unwrap();
    let net_keel = s.points.iter().map(|p| p.p.z).fold(f64::INFINITY, f64::min);
    assert!(
        (r.keel_below_table_m - (-0.3 - net_keel)).abs() < 1e-12,
        "{r:?}"
    );
    let draft = r.draft_on_net(T).unwrap();
    assert!((draft - (-0.3 + T - net_keel)).abs() < 1e-12, "{draft}");
    assert!(
        r.draft_on_net(0.2).is_err(),
        "the waterline would be below the hull"
    );
}
