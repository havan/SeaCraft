//! The Floodable length view, headless: it computes while open, goes stale (never shown as current) when
//! what the curves depend on moves on, waits for Recalculate when Auto-recalculate is off, and says why when
//! there is nothing to draw. Factor and bulkhead edits re-judge the curves at once without a job.

use eframe::egui;
use seacraft_core::floodable::FloodableSettings;
use seacraft_core::loading::{LoadingCondition, WeightItem};
use seacraft_core::math::Vec3;
use seacraft_gui::analysis_views::AnalysisView;
use seacraft_gui::App;
use std::time::Duration;

fn frame(ctx: &egui::Context, app: &mut App, events: Vec<egui::Event>) -> egui::FullOutput {
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::pos2(0.0, 0.0),
            egui::vec2(1600.0, 1000.0),
        )),
        events,
        ..Default::default()
    };
    let mut out = ctx.run_ui(input, |ui| app.draw(ui));
    out.textures_delta.clear();
    out
}

/// The demo at a cheap level, settled.
fn demo() -> (egui::Context, App) {
    let mut app = App::headless_for_test(None);
    app.set_subdivision_level(2);
    let ctx = egui::Context::default();
    frame(&ctx, &mut app, Vec::new());
    frame(&ctx, &mut app, Vec::new());
    (ctx, app)
}

/// Draw frames until the view's result is current, or panic after a while.
fn wait_current(ctx: &egui::Context, app: &mut App) -> egui::FullOutput {
    for _ in 0..1500 {
        frame(ctx, app, Vec::new());
        if app.floodable_current().is_some() {
            return frame(ctx, app, Vec::new());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("the floodable length never became current");
}

/// The view open on the demo and computed.
fn shown() -> (egui::Context, App, egui::FullOutput) {
    let (ctx, mut app) = demo();
    app.set_floodable_view_open(true);
    let out = wait_current(&ctx, &mut app);
    (ctx, app, out)
}

/// Every text drawn.
fn texts(out: &egui::FullOutput) -> Vec<String> {
    fn walk(shape: &egui::Shape, out: &mut Vec<String>) {
        match shape {
            egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, out)),
            egui::Shape::Text(t) => out.push(t.galley.text().to_string()),
            _ => {}
        }
    }
    let mut found = Vec::new();
    for clipped in &out.shapes {
        walk(&clipped.shape, &mut found);
    }
    found
}

fn drawn(out: &egui::FullOutput, part: &str) -> bool {
    texts(out).iter().any(|t| t.contains(part))
}

fn key(key: egui::Key, pressed: bool) -> egui::Event {
    egui::Event::Key {
        key,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    }
}

/// F5 pressed and released: egui takes a second press without a release for a key repeat.
fn f5() -> Vec<egui::Event> {
    vec![key(egui::Key::F5, true), key(egui::Key::F5, false)]
}

/// Draw frames until a text containing `part` is drawn, or panic after a while.
fn wait_drawn(ctx: &egui::Context, app: &mut App, part: &str) -> egui::FullOutput {
    let mut out = frame(ctx, app, Vec::new());
    for _ in 0..1500 {
        if drawn(&out, part) {
            return out;
        }
        std::thread::sleep(Duration::from_millis(20));
        out = frame(ctx, app, Vec::new());
    }
    panic!("never drawn: {part}: {:?}", texts(&out));
}

fn condition(name: &str, mass_t: f64) -> LoadingCondition {
    LoadingCondition {
        name: name.into(),
        lightship: WeightItem {
            name: "Lightship".into(),
            mass_t,
            x: 4.2,
            y: 0.0,
            z: 1.0,
        },
        items: Vec::new(),
        tanks: Vec::new(),
        windage_extra: Vec::new(),
        bilge: Default::default(),
        downflooding_deg: None,
    }
}

fn layout(edit: impl FnOnce(&mut FloodableSettings)) -> Option<FloodableSettings> {
    let mut s = FloodableSettings::default();
    edit(&mut s);
    Some(s)
}

// ---- 4a: the view, its job and its staleness ------------------------------

#[test]
fn opening_the_view_computes() {
    let (_ctx, app, out) = shown();
    let res = &app.floodable_current().unwrap().result;
    assert_eq!(res.curves.len(), 3);
    assert!(res.curves.iter().all(|c| c.points.len() > 10));
    let (shown, stale) = app.floodable_shown().unwrap();
    assert!(!stale);
    assert_eq!(shown.curves.len(), 3);
    assert!(drawn(&out, "Floodable length"), "{:?}", texts(&out));
}

#[test]
fn set_floodable_view_open_opens_it() {
    let (_ctx, mut app) = demo();
    app.set_floodable_view_open(true);
    assert_eq!(app.analysis_view(), Some(AnalysisView::Floodable));
    app.set_floodable_view_open(false);
    assert_eq!(app.analysis_view(), None);
}

#[test]
fn editing_the_model_makes_it_stale_and_dimmed() {
    let (ctx, mut app, _) = shown();
    let p = app.surface().unwrap().points[10].p;
    app.move_point(10, p + Vec3::new(0.0, 0.0, 0.05)).unwrap();
    let out = frame(&ctx, &mut app, Vec::new());
    assert!(app.floodable_current().is_none(), "never shown as current");
    let (_, stale) = app.floodable_shown().expect("the old result is kept");
    assert!(stale);
    assert!(drawn(&out, "out of date"), "{:?}", texts(&out));
}

#[test]
fn an_edit_during_a_job() {
    let (ctx, mut app) = demo();
    app.set_floodable_view_open(true);
    for _ in 0..200 {
        frame(&ctx, &mut app, Vec::new());
        if app.floodable_busy() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(app.floodable_busy(), "the job started");
    let before = app.floodable_result_rev();
    let p = app.surface().unwrap().points[10].p;
    app.move_point(10, p + Vec3::new(0.0, 0.0, 0.05)).unwrap();
    wait_current(&ctx, &mut app);
    // The job for the old hull ended and was thrown away: only the new hull's result was installed.
    assert_eq!(app.floodable_result_rev(), before + 1);
    assert!(app.floodable_current().is_some());
}

#[test]
fn a_dock_draft_edit_makes_it_stale() {
    let (ctx, mut app, _) = shown();
    app.hydro_options_mut().draft += 0.05;
    frame(&ctx, &mut app, Vec::new());
    assert!(app.floodable_current().is_none());
    assert!(app.floodable_shown().unwrap().1);
}

#[test]
fn auto_off_waits_for_recalculate() {
    let (ctx, mut app, _) = shown();
    let mut state = app.floodable_state().clone();
    state.auto_recalculate = false;
    app.set_floodable_state(state);
    app.project_mut_for_test().floodable = layout(|s| s.options.permeabilities = vec![0.85]);
    std::thread::sleep(Duration::from_millis(160));
    let mut out = frame(&ctx, &mut app, Vec::new());
    for _ in 0..3 {
        out = frame(&ctx, &mut app, Vec::new());
    }
    assert!(!app.floodable_busy(), "no job without Recalculate");
    assert!(app.floodable_current().is_none());
    assert!(drawn(&out, "out of date"), "{:?}", texts(&out));
    frame(&ctx, &mut app, f5());
    wait_current(&ctx, &mut app);
    assert_eq!(app.floodable_current().unwrap().result.curves.len(), 1);
}

#[test]
fn recalculate_while_busy_is_kept() {
    let (ctx, mut app, _) = shown();
    let mut state = app.floodable_state().clone();
    state.auto_recalculate = false;
    app.set_floodable_state(state);
    app.project_mut_for_test().floodable = layout(|s| s.options.permeabilities = vec![0.85]);
    frame(&ctx, &mut app, f5());
    assert!(app.floodable_busy());
    // Another input changes while that job runs, and F5 asks for it too.
    app.project_mut_for_test().floodable = layout(|s| s.options.permeabilities = vec![0.6, 0.9]);
    frame(&ctx, &mut app, f5());
    wait_current(&ctx, &mut app);
    assert_eq!(app.floodable_current().unwrap().result.curves.len(), 2);
}

#[test]
fn a_missing_condition_is_named() {
    let (ctx, mut app) = demo();
    app.project_mut_for_test()
        .loading_conditions
        .push(condition("Departure demo", 10.0));
    app.project_mut_for_test().floodable = layout(|s| s.condition = Some("Departure demo".into()));
    app.project_mut_for_test().loading_conditions[0].name = "Arrival demo".into();
    app.set_floodable_view_open(true);
    wait_drawn(&ctx, &mut app, "Departure demo");
    assert!(app.floodable_current().is_none());
}

#[test]
fn a_heavy_loading_shows_the_message() {
    let (ctx, mut app) = demo();
    app.project_mut_for_test()
        .loading_conditions
        .push(condition("Overloaded", 500.0));
    app.project_mut_for_test().floodable = layout(|s| {
        s.condition = Some("Overloaded".into());
        s.options.bulkheads = vec![3.0, 8.0];
    });
    app.set_floodable_view_open(true);
    let out = wait_drawn(&ctx, &mut app, "sinks the hull");
    assert!(app.floodable_current().is_none());
    assert!(!drawn(&out, "Permissible"), "no table: {:?}", texts(&out));
}

#[test]
fn empty_curves_are_not_a_plot() {
    let (ctx, mut app) = demo();
    app.project_mut_for_test()
        .loading_conditions
        .push(condition("Light", 2.0));
    app.project_mut_for_test().floodable = layout(|s| {
        s.condition = Some("Light".into());
        s.options.permeabilities = vec![0.05];
        s.options.bulkheads = vec![3.0, 8.0];
    });
    app.set_floodable_view_open(true);
    let out = wait_current(&ctx, &mut app);
    assert!(app.floodable_current().unwrap().result.curves[0]
        .points
        .is_empty());
    assert!(
        drawn(&out, "no floodable length curve found"),
        "{:?}",
        texts(&out)
    );
    assert!(!drawn(&out, "Permissible"), "no table: {:?}", texts(&out));
}
