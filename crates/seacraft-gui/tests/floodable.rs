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
    // Nothing to export or copy: an empty plot or a table of unjudged rows would pass as a result.
    let mut clock = Clock::after(&ctx, 20.0);
    let out = clock.frame(&ctx, &mut app, Vec::new());
    let mut copied = Vec::new();
    for label in ["Export SVG…", "Copy CSV"] {
        let at = text_at(&out, label).unwrap_or_else(|| panic!("{label}: {:?}", texts(&out)));
        copied.extend(clock.click_commands(&ctx, &mut app, at.center()));
    }
    let out = clock.frame(&ctx, &mut app, Vec::new());
    assert!(
        !drawn(&out, "Save the floodable length plot"),
        "no export dialog"
    );
    assert!(copied.is_empty(), "nothing copied: {copied:?}");
    // Nor when a dialog opened on an earlier plot is accepted now.
    let path = std::env::temp_dir().join(format!("seacraft-fl-empty-{}.svg", std::process::id()));
    assert!(app.write_floodable_svg(&path).is_err());
    assert!(!path.exists(), "no empty plot written");
}

// ---- 4b: the layout's inputs, as undoable project edits -------------------

/// A frame at time `t` seconds.
fn frame_t(
    ctx: &egui::Context,
    app: &mut App,
    events: Vec<egui::Event>,
    t: f64,
) -> egui::FullOutput {
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::pos2(0.0, 0.0),
            egui::vec2(1600.0, 1000.0),
        )),
        time: Some(t),
        events,
        ..Default::default()
    };
    let mut out = ctx.run_ui(input, |ui| app.draw(ui));
    out.textures_delta.clear();
    out
}

fn press(pos: egui::Pos2, pressed: bool) -> egui::Event {
    egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    }
}

/// A clock for one test: every call is a frame 1/60 s later.
struct Clock(f64);

impl Clock {
    /// A clock at `start` s, or later if the context's time already passed it. Untimed frames advance egui's
    /// time by 1/60 s each, so a slow setup (a loaded machine) can pass `start`; a clock behind it would run
    /// time backwards, and egui then fades a closed window (About) in over the view for a few frames, where it
    /// takes the next press.
    fn after(ctx: &egui::Context, start: f64) -> Self {
        Clock(ctx.input(|i| i.time).max(start))
    }

    fn frame(
        &mut self,
        ctx: &egui::Context,
        app: &mut App,
        events: Vec<egui::Event>,
    ) -> egui::FullOutput {
        self.0 += 1.0 / 60.0;
        frame_t(ctx, app, events, self.0)
    }

    /// Click (press and release, no move) at `p`.
    fn click(&mut self, ctx: &egui::Context, app: &mut App, p: egui::Pos2) -> egui::FullOutput {
        self.frame(ctx, app, vec![egui::Event::PointerMoved(p)]);
        self.frame(ctx, app, vec![press(p, true)]);
        self.frame(ctx, app, vec![press(p, false)]);
        self.frame(ctx, app, Vec::new())
    }

    /// Click at `p` as [`Clock::click`] does, returning every command the frames gave the platform.
    fn click_commands(
        &mut self,
        ctx: &egui::Context,
        app: &mut App,
        p: egui::Pos2,
    ) -> Vec<egui::OutputCommand> {
        let mut out = Vec::new();
        for events in [
            vec![egui::Event::PointerMoved(p)],
            vec![press(p, true)],
            vec![press(p, false)],
            Vec::new(),
        ] {
            out.extend(self.frame(ctx, app, events).platform_output.commands);
        }
        out
    }

    /// Click the text `label`, then select all of the field and type `text` and Enter.
    fn type_into(&mut self, ctx: &egui::Context, app: &mut App, label: &str, text: &str) {
        let out = self.frame(ctx, app, Vec::new());
        let field = text_at(&out, label).unwrap_or_else(|| panic!("{label}: {:?}", texts(&out)));
        self.click(ctx, app, field.center());
        self.frame(
            ctx,
            app,
            vec![egui::Event::Key {
                key: egui::Key::A,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::CTRL | egui::Modifiers::COMMAND,
            }],
        );
        self.frame(ctx, app, vec![egui::Event::Text(text.into())]);
        self.frame(ctx, app, vec![key(egui::Key::Enter, true)]);
        self.frame(ctx, app, vec![key(egui::Key::Enter, false)]);
    }
}

/// Where the text `label` is drawn.
fn text_at(out: &egui::FullOutput, label: &str) -> Option<egui::Rect> {
    fn walk(shape: &egui::Shape, label: &str) -> Option<egui::Rect> {
        match shape {
            egui::Shape::Vec(v) => v.iter().find_map(|s| walk(s, label)),
            egui::Shape::Text(t) if t.galley.text() == label => {
                Some(egui::Rect::from_min_size(t.pos, t.galley.size()))
            }
            _ => None,
        }
    }
    out.shapes.iter().find_map(|c| walk(&c.shape, label))
}

/// The view computed, its layout set without an undo step, on a clock.
fn interactive(settings: Option<FloodableSettings>) -> (egui::Context, App, Clock) {
    let (ctx, mut app, _) = shown();
    app.project_mut_for_test().floodable = settings;
    // Every job ended, so no result lands between finding a widget and clicking it (it could move). The
    // app debounces its recomputes on the wall clock (up to 300 ms), so idle must last longer than that.
    let mut clock = Clock::after(&ctx, 10.0);
    let mut since: Option<std::time::Instant> = None;
    for _ in 0..3000 {
        clock.frame(&ctx, &mut app, Vec::new());
        if app.jobs_busy() {
            since = None;
        } else if since.get_or_insert_with(std::time::Instant::now).elapsed()
            >= Duration::from_millis(500)
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!app.jobs_busy(), "the jobs never settled");
    (ctx, app, clock)
}

fn report_has_floodable(app: &App) -> bool {
    let opts = seacraft_core::report::ReportOptions::from_surface(app.surface().unwrap());
    seacraft_core::report::report_sections_with_project(&opts, app.project()).contains(&"floodable")
}

#[test]
fn factor_and_bulkheads_never_start_a_job() {
    let (ctx, mut app, _) = shown();
    let rev = app.floodable_result_rev();
    app.project_mut_for_test().floodable = layout(|s| {
        s.options.factor = Some(0.5);
        s.options.bulkheads = vec![5.0];
    });
    std::thread::sleep(Duration::from_millis(160));
    for _ in 0..4 {
        frame(&ctx, &mut app, Vec::new());
    }
    assert!(!app.floodable_busy());
    assert_eq!(app.floodable_result_rev(), rev);
    assert!(app.floodable_current().is_some(), "still current");
    let (shown, stale) = app.floodable_shown().unwrap();
    assert!(!stale);
    assert_eq!(shown.curves[0].checks.len(), 2);
    assert_eq!(shown.factor, Some(0.5));
}

#[test]
fn an_input_edit_is_one_undo_step_and_writes_the_layout() {
    let (ctx, mut app, mut clock) = interactive(None);
    assert!(!report_has_floodable(&app));
    let out = clock.frame(&ctx, &mut app, Vec::new());
    let add = text_at(&out, "+ Add").unwrap_or_else(|| panic!("{:?}", texts(&out)));
    clock.click(&ctx, &mut app, add.center());
    let saved = app
        .project()
        .floodable
        .clone()
        .expect("the first edit saves the layout");
    assert_eq!(saved.options.bulkheads.len(), 1);
    assert!(report_has_floodable(&app));
    app.undo();
    assert_eq!(app.project().floodable, None);
    assert!(!report_has_floodable(&app));
}

#[test]
fn typing_a_factor_is_one_undo_step() {
    let (ctx, mut app, mut clock) = interactive(layout(|s| s.options.factor = Some(0.8)));
    clock.type_into(&ctx, &mut app, "0.80", "0.5");
    let f = app.project().floodable.as_ref().unwrap().options.factor;
    assert_eq!(f, Some(0.5));
    app.undo();
    let f = app.project().floodable.as_ref().unwrap().options.factor;
    assert_eq!(f, Some(0.8), "one undo goes back to before the typing");
}

#[test]
fn remove_clears_the_layout_and_undo_restores_it() {
    let saved = layout(|s| s.options.bulkheads = vec![4.0]);
    let (ctx, mut app, mut clock) = interactive(saved.clone());
    let out = clock.frame(&ctx, &mut app, Vec::new());
    let remove =
        text_at(&out, "Remove from project").unwrap_or_else(|| panic!("{:?}", texts(&out)));
    clock.click(&ctx, &mut app, remove.center());
    assert_eq!(app.project().floodable, None);
    let out = clock.frame(&ctx, &mut app, Vec::new());
    assert!(
        text_at(&out, "Remove from project").is_none(),
        "no layout, no Remove"
    );
    app.undo();
    assert_eq!(app.project().floodable, saved);
}

#[test]
fn a_half_typed_permeability_list_is_not_written() {
    let (ctx, mut app, mut clock) = interactive(layout(|_| {}));
    clock.type_into(&ctx, &mut app, "0.60, 0.85, 0.95", "0.6, 1.5");
    let perms = &app
        .project()
        .floodable
        .as_ref()
        .unwrap()
        .options
        .permeabilities;
    assert_eq!(perms, &vec![0.60, 0.85, 0.95]);
    let out = clock.frame(&ctx, &mut app, Vec::new());
    assert!(drawn(&out, "1.5"), "{:?}", texts(&out));
    assert!(drawn(&out, "outside (0, 1]"), "{:?}", texts(&out));
    clock.type_into(&ctx, &mut app, "0.6, 1.5", "0.6, 0.9");
    let perms = &app
        .project()
        .floodable
        .as_ref()
        .unwrap()
        .options
        .permeabilities;
    assert_eq!(perms, &vec![0.6, 0.9]);
}

#[test]
fn export_is_disabled_while_stale() {
    let (ctx, mut app, mut clock) = interactive(None);
    let p = app.surface().unwrap().points[10].p;
    let mut state = app.floodable_state().clone();
    state.auto_recalculate = false;
    app.set_floodable_state(state);
    app.move_point(10, p + Vec3::new(0.0, 0.0, 0.05)).unwrap();
    let out = clock.frame(&ctx, &mut app, Vec::new());
    let export = text_at(&out, "Export SVG…").unwrap_or_else(|| panic!("{:?}", texts(&out)));
    let out = clock.click(&ctx, &mut app, export.center());
    assert!(
        !drawn(&out, "Save the floodable length plot"),
        "no dialog for a stale plot"
    );
    clock.frame(&ctx, &mut app, f5());
    let mut out = clock.frame(&ctx, &mut app, Vec::new());
    for _ in 0..1500 {
        if app.floodable_current().is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
        out = clock.frame(&ctx, &mut app, Vec::new());
    }
    assert!(app.floodable_current().is_some());
    let export = text_at(&out, "Export SVG…").unwrap();
    let out = clock.click(&ctx, &mut app, export.center());
    assert!(
        drawn(&out, "Save the floodable length plot"),
        "{:?}",
        texts(&out)
    );
}

// ---- 5: the plot -------------------------------------------------------------

/// Every filled path's colour and points, with the alpha of every stroked path or segment inside `rect`.
struct Painted {
    fills: Vec<(egui::Color32, Vec<egui::Pos2>)>,
    stroke_alpha: u32,
}

fn painted(out: &egui::FullOutput, rect: egui::Rect) -> Painted {
    fn walk(shape: &egui::Shape, rect: egui::Rect, p: &mut Painted) {
        match shape {
            egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, rect, p)),
            egui::Shape::Path(path) => {
                if path.points.iter().all(|q| rect.expand(2.0).contains(*q)) {
                    if path.fill != egui::Color32::TRANSPARENT {
                        p.fills.push((path.fill, path.points.clone()));
                    }
                    if let egui::epaint::ColorMode::Solid(c) = path.stroke.color {
                        p.stroke_alpha += c.a() as u32;
                    }
                }
            }
            egui::Shape::LineSegment { points, stroke }
                if points.iter().all(|q| rect.expand(2.0).contains(*q)) =>
            {
                p.stroke_alpha += stroke.color.a() as u32;
            }
            _ => {}
        }
    }
    let mut p = Painted {
        fills: Vec::new(),
        stroke_alpha: 0,
    };
    for clipped in &out.shapes {
        walk(&clipped.shape, rect, &mut p);
    }
    p
}

#[test]
fn the_plot_draws_curves_and_legend() {
    let (_ctx, app, out) = shown();
    assert!(app.floodable_drawn().is_some(), "the plot was drawn");
    for label in [
        "μ = 0.60",
        "μ = 0.85",
        "μ = 0.95",
        "Floodable length (m)",
        "x (m)",
        "Margin line",
    ] {
        assert!(drawn(&out, label), "{label}: {:?}", texts(&out));
    }
}

#[test]
fn a_stale_plot_is_dimmed() {
    let (ctx, mut app, _) = shown();
    let out = frame(&ctx, &mut app, Vec::new());
    let rect = app.floodable_drawn().unwrap().rect;
    let current = painted(&out, rect).stroke_alpha;
    let mut state = app.floodable_state().clone();
    state.auto_recalculate = false;
    app.set_floodable_state(state);
    let p = app.surface().unwrap().points[10].p;
    app.move_point(10, p + Vec3::new(0.0, 0.0, 0.05)).unwrap();
    let out = frame(&ctx, &mut app, Vec::new());
    let stale = painted(&out, app.floodable_drawn().unwrap().rect).stroke_alpha;
    assert!(current > 0);
    assert!(stale < current, "{stale} not below {current}");
}

#[test]
fn triangles_follow_the_verdict() {
    let (ctx, mut app, _) = shown();
    app.project_mut_for_test().floodable = layout(|s| {
        s.options.permeabilities = vec![0.85];
        s.options.factor = Some(0.5);
        s.options.bulkheads = vec![5.5, 6.5];
    });
    let out = wait_current(&ctx, &mut app);
    let (res, _) = app.floodable_shown().unwrap();
    let verdicts: Vec<_> = res.curves[0].checks.iter().map(|c| c.passed).collect();
    assert!(
        verdicts.contains(&Some(true)) && verdicts.contains(&Some(false)),
        "{verdicts:?}"
    );
    let fills = painted(&out, app.floodable_drawn().unwrap().rect).fills;
    let has = |c: egui::Color32| fills.iter().any(|(f, _)| *f == c);
    assert!(has(seacraft_gui::theme::FLOOD_WITHIN_FILL));
    assert!(has(seacraft_gui::theme::FLOOD_OVER_FILL));
}

#[test]
fn an_over_length_triangle_fits_the_plot() {
    let (ctx, mut app, _) = shown();
    app.project_mut_for_test().floodable = layout(|s| s.options.bulkheads = vec![6.0]);
    let out = frame(&ctx, &mut app, Vec::new());
    let (res, _) = app.floodable_shown().unwrap();
    assert!(res.curves[0].checks.iter().any(|c| c.passed == Some(false)));
    let rect = app.floodable_drawn().unwrap().rect;
    let fills = painted(&out, egui::Rect::EVERYTHING).fills;
    let over: Vec<_> = fills
        .iter()
        .filter(|(f, _)| *f == seacraft_gui::theme::FLOOD_OVER_FILL)
        .collect();
    assert!(!over.is_empty());
    for (_, pts) in over {
        for q in pts {
            assert!(rect.expand(0.5).contains(*q), "{q:?} outside {rect:?}");
        }
    }
}

// ---- 6: dragging bulkheads -------------------------------------------------

fn press_with(pos: egui::Pos2, pressed: bool, modifiers: egui::Modifiers) -> egui::Event {
    egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers,
    }
}

/// The hull's ends as the view has them.
fn hull_ends(app: &App) -> (f64, f64) {
    let (res, _) = app.floodable_shown().unwrap();
    (res.hull_x_aft, res.hull_x_fwd)
}

/// The view with two bulkheads at a third and two thirds of the hull, settled.
fn two_bulkheads() -> (egui::Context, App, Clock, [f64; 2]) {
    let (_, app0, _) = shown();
    let (aft, fwd) = hull_ends(&app0);
    drop(app0);
    let xs = [aft + (fwd - aft) / 3.0, aft + 2.0 * (fwd - aft) / 3.0];
    let (ctx, app, clock) = interactive(layout(|s| s.options.bulkheads = xs.to_vec()));
    (ctx, app, clock, xs)
}

/// Where bulkhead `x` crosses the middle of the curves' band.
fn on_bulkhead(app: &App, x: f64) -> egui::Pos2 {
    let t = app.floodable_drawn().expect("plot drawn").to_screen;
    egui::pos2(t.x_to_screen(x), 0.5 * (t.top + t.base))
}

fn bulkheads(app: &App) -> Vec<f64> {
    app.project()
        .floodable
        .as_ref()
        .map_or_else(Vec::new, |s| s.options.bulkheads.clone())
}

impl Clock {
    /// Press at `from`, move by `dx` in steps (the frame after each move returned), without releasing.
    fn drag_to(
        &mut self,
        ctx: &egui::Context,
        app: &mut App,
        from: egui::Pos2,
        dx: f32,
    ) -> egui::FullOutput {
        self.frame(ctx, app, vec![egui::Event::PointerMoved(from)]);
        self.frame(ctx, app, vec![press(from, true)]);
        let mut out = self.frame(ctx, app, Vec::new());
        for k in 1..=12 {
            let p = from + egui::vec2(dx * k as f32 / 12.0, 0.0);
            out = self.frame(ctx, app, vec![egui::Event::PointerMoved(p)]);
        }
        out
    }

    fn drag(&mut self, ctx: &egui::Context, app: &mut App, from: egui::Pos2, dx: f32) {
        self.drag_to(ctx, app, from, dx);
        self.frame(ctx, app, vec![press(from + egui::vec2(dx, 0.0), false)]);
        self.frame(ctx, app, Vec::new());
    }
}

#[test]
fn dragging_moves_a_bulkhead_in_one_undo_step() {
    let (ctx, mut app, mut clock, xs) = two_bulkheads();
    let rev = app.floodable_result_rev();
    let m_per_pt = app.floodable_drawn().unwrap().to_screen.m_per_point();
    let from = on_bulkhead(&app, xs[0]);
    clock.drag(&ctx, &mut app, from, 40.0);
    let now = bulkheads(&app);
    assert_eq!(now.len(), 2);
    assert!(
        (now[0] - (xs[0] + 40.0 * m_per_pt)).abs() <= m_per_pt,
        "{} not {} + 40 pt",
        now[0],
        xs[0]
    );
    assert_eq!(now[1], xs[1]);
    assert_eq!(app.floodable_result_rev(), rev, "a drag starts no job");
    assert!(!app.floodable_busy());
    app.undo();
    assert_eq!(bulkheads(&app), xs.to_vec(), "one undo step");
}

#[test]
fn the_table_follows_during_a_drag() {
    let (ctx, mut app, mut clock, xs) = two_bulkheads();
    let (aft, _) = hull_ends(&app);
    let from = on_bulkhead(&app, xs[0]);
    clock.drag_to(&ctx, &mut app, from, 40.0);
    let (res, _) = app.floodable_shown().unwrap();
    let k = &res.curves[0].checks[0];
    assert!(k.x_fwd > xs[0] + 1e-6, "the preview is judged: {}", k.x_fwd);
    let out = clock.frame(&ctx, &mut app, Vec::new());
    let length = format!("{:.3}", k.x_fwd - aft);
    assert!(drawn(&out, &length), "{length}: {:?}", texts(&out));
    assert_eq!(bulkheads(&app), xs.to_vec(), "nothing written mid-drag");
}

#[test]
fn a_drag_stops_at_its_neighbour() {
    let (ctx, mut app, mut clock, xs) = two_bulkheads();
    let from = on_bulkhead(&app, xs[0]);
    let far = app.floodable_drawn().unwrap().rect.right() - from.x - 2.0;
    clock.drag(&ctx, &mut app, from, far);
    let now = bulkheads(&app);
    assert!((now[0] - (xs[1] - 0.01)).abs() < 1e-9, "{now:?}");
    assert!(now[0] < now[1]);
}

#[test]
fn escape_cancels_a_drag() {
    let (ctx, mut app, mut clock, xs) = two_bulkheads();
    let from = on_bulkhead(&app, xs[0]);
    clock.drag_to(&ctx, &mut app, from, 40.0);
    clock.frame(&ctx, &mut app, vec![key(egui::Key::Escape, true)]);
    clock.frame(&ctx, &mut app, vec![key(egui::Key::Escape, false)]);
    clock.frame(
        &ctx,
        &mut app,
        vec![press(from + egui::vec2(40.0, 0.0), false)],
    );
    clock.frame(&ctx, &mut app, Vec::new());
    assert_eq!(bulkheads(&app), xs.to_vec());
    assert!(app.floodable_state().drag.is_none());
    let (res, _) = app.floodable_shown().unwrap();
    assert!((res.curves[0].checks[0].x_fwd - xs[0]).abs() < 1e-9);
}

#[test]
fn ctrl_click_adds_and_delete_removes() {
    let (ctx, mut app, mut clock, xs) = two_bulkheads();
    let t = app.floodable_drawn().unwrap().to_screen;
    let at = egui::pos2(
        0.5 * (t.x_to_screen(xs[0]) + t.x_to_screen(xs[1])),
        0.5 * (t.top + t.base),
    );
    let x = t.screen_to_x(at.x);
    let ctrl = egui::Modifiers::CTRL | egui::Modifiers::COMMAND;
    clock.frame(
        &ctx,
        &mut app,
        vec![
            egui::Event::PointerMoved(at),
            egui::Event::ModifiersChanged(ctrl),
        ],
    );
    clock.frame(&ctx, &mut app, vec![press_with(at, true, ctrl)]);
    clock.frame(&ctx, &mut app, vec![press_with(at, false, ctrl)]);
    clock.frame(
        &ctx,
        &mut app,
        vec![egui::Event::ModifiersChanged(egui::Modifiers::NONE)],
    );
    clock.frame(&ctx, &mut app, Vec::new());
    let now = bulkheads(&app);
    assert_eq!(now.len(), 3, "{now:?}");
    assert!((now[1] - x).abs() < 1e-9, "{now:?} {x}");
    assert_eq!(
        app.floodable_state().selected,
        Some(1),
        "the new one is selected"
    );

    clock.frame(&ctx, &mut app, vec![key(egui::Key::Delete, true)]);
    clock.frame(&ctx, &mut app, vec![key(egui::Key::Delete, false)]);
    assert_eq!(bulkheads(&app), xs.to_vec());
    app.undo();
    assert_eq!(bulkheads(&app).len(), 3, "the delete was one step");
    app.undo();
    assert_eq!(bulkheads(&app), xs.to_vec(), "the add was one step");
}

#[test]
fn clicking_a_bulkhead_selects_it() {
    let (ctx, mut app, mut clock, xs) = two_bulkheads();
    let on = on_bulkhead(&app, xs[1]);
    clock.click(&ctx, &mut app, on);
    assert_eq!(app.floodable_state().selected, Some(1));
    assert_eq!(bulkheads(&app), xs.to_vec(), "a click moves nothing");
}

#[test]
fn delete_while_typing_does_nothing() {
    let (ctx, mut app, mut clock, xs) = two_bulkheads();
    let on = on_bulkhead(&app, xs[0]);
    clock.click(&ctx, &mut app, on);
    assert_eq!(app.floodable_state().selected, Some(0));
    let out = clock.frame(&ctx, &mut app, Vec::new());
    let field = text_at(&out, "0.60, 0.85, 0.95").unwrap();
    clock.click(&ctx, &mut app, field.center());
    clock.frame(&ctx, &mut app, vec![key(egui::Key::Delete, true)]);
    clock.frame(&ctx, &mut app, vec![key(egui::Key::Delete, false)]);
    assert_eq!(bulkheads(&app), xs.to_vec());
}

#[test]
fn too_close_saved_bulkheads_do_not_panic() {
    let (_, app0, _) = shown();
    let (aft, fwd) = hull_ends(&app0);
    drop(app0);
    let x = 0.5 * (aft + fwd);
    let xs = vec![x, x + 0.005];
    let (ctx, mut app, mut clock) = interactive(layout(|s| s.options.bulkheads = xs.clone()));
    for (i, dx) in [(0, 30.0), (1, -30.0), (0, -30.0)] {
        let from = on_bulkhead(&app, xs[i]);
        clock.drag(&ctx, &mut app, from, dx);
        assert_eq!(bulkheads(&app), xs, "drag {i} by {dx}");
    }
}

// ---- final review fixes ------------------------------------------------------

#[test]
fn delete_away_from_the_plot_does_nothing() {
    let (ctx, mut app, mut clock, xs) = two_bulkheads();
    let on = on_bulkhead(&app, xs[0]);
    clock.click(&ctx, &mut app, on);
    assert_eq!(app.floodable_state().selected, Some(0));
    // The pointer over the 3D viewport, far from the drawer.
    clock.frame(
        &ctx,
        &mut app,
        vec![egui::Event::PointerMoved(egui::pos2(500.0, 200.0))],
    );
    clock.frame(&ctx, &mut app, vec![key(egui::Key::Delete, true)]);
    clock.frame(&ctx, &mut app, vec![key(egui::Key::Delete, false)]);
    assert_eq!(bulkheads(&app), xs.to_vec(), "Delete away from the plot");
    // Back over the plot, it removes the selected bulkhead.
    clock.frame(
        &ctx,
        &mut app,
        vec![egui::Event::PointerMoved(on + egui::vec2(30.0, 0.0))],
    );
    clock.frame(&ctx, &mut app, vec![key(egui::Key::Delete, true)]);
    clock.frame(&ctx, &mut app, vec![key(egui::Key::Delete, false)]);
    assert_eq!(bulkheads(&app), vec![xs[1]]);
}

#[test]
fn closing_the_view_clears_the_selection() {
    let (ctx, mut app, mut clock, xs) = two_bulkheads();
    let on = on_bulkhead(&app, xs[1]);
    clock.click(&ctx, &mut app, on);
    assert_eq!(app.floodable_state().selected, Some(1));
    app.set_floodable_view_open(false);
    assert_eq!(app.floodable_state().selected, None);
}

#[test]
fn a_failed_recompute_does_not_say_recomputing() {
    let (ctx, mut app, _) = shown();
    app.project_mut_for_test().floodable = layout(|s| s.condition = Some("Gone".into()));
    // The recompute fails at once (no such condition); its message is drawn under the status row.
    let out = wait_drawn(&ctx, &mut app, "no loading condition `Gone`");
    assert!(
        app.floodable_shown().is_some(),
        "the old curves stay, dimmed"
    );
    assert!(!app.floodable_busy());
    assert!(
        !drawn(&out, "recomputing"),
        "nothing runs: {:?}",
        texts(&out)
    );
    assert!(drawn(&out, "out of date"), "{:?}", texts(&out));
}

// ---- second review (Gemini) ------------------------------------------------

#[test]
fn tick_labels_keep_their_fraction() {
    use seacraft_gui::floodable_view::tick_label;
    // A 4 m hull steps its x axis by 0.5 m: rounding to whole metres would print 0, 0, 1, 2, 2, 2.
    for (v, step, s) in [
        (0.5, 0.5, "0.5"),
        (1.5, 0.5, "1.5"),
        (2.5, 0.5, "2.5"),
        (0.2, 0.2, "0.2"),
        (0.3, 0.1, "0.3"),
        (10.0, 2.0, "10"),
        (20.0, 10.0, "20"),
        (-2.0, 1.0, "-2"),
        (-0.0, 0.5, "0"),
        (-1e-12, 0.5, "0"),
        // As many decimals as the step needs: neighbours 5 mm apart stay apart.
        (0.005, 0.005, "0.005"),
        (0.01, 0.005, "0.01"),
        (0.015, 0.005, "0.015"),
    ] {
        assert_eq!(tick_label(v, step), s, "{v} at {step}");
    }
}

#[test]
fn delete_during_a_drag_does_nothing() {
    let (ctx, mut app, mut clock, xs) = two_bulkheads();
    let from = on_bulkhead(&app, xs[0]);
    clock.drag_to(&ctx, &mut app, from, 20.0);
    assert_eq!(app.floodable_state().selected, Some(0));
    clock.frame(&ctx, &mut app, vec![key(egui::Key::Delete, true)]);
    clock.frame(&ctx, &mut app, vec![key(egui::Key::Delete, false)]);
    assert_eq!(bulkheads(&app), xs.to_vec(), "the drag's bulkhead stays");
    clock.frame(
        &ctx,
        &mut app,
        vec![press(from + egui::vec2(20.0, 0.0), false)],
    );
    clock.frame(&ctx, &mut app, Vec::new());
    assert_eq!(bulkheads(&app).len(), 2);
    app.undo();
    assert_eq!(bulkheads(&app), xs.to_vec(), "the drag was the only step");
}

#[test]
fn the_view_says_what_the_curves_are_checked_against() {
    let (_ctx, _app, out) = shown();
    assert!(
        drawn(&out, "not against a published floodable length table"),
        "{:?}",
        texts(&out)
    );
}

#[test]
fn remove_writes_the_permeabilities_again() {
    let (ctx, mut app, mut clock) = interactive(layout(|_| {}));
    clock.type_into(&ctx, &mut app, "0.60, 0.85, 0.95", "0.6, 1.5");
    let out = clock.frame(&ctx, &mut app, Vec::new());
    assert!(drawn(&out, "outside (0, 1]"), "{:?}", texts(&out));
    let remove =
        text_at(&out, "Remove from project").unwrap_or_else(|| panic!("{:?}", texts(&out)));
    clock.click(&ctx, &mut app, remove.center());
    assert_eq!(app.project().floodable, None);
    let out = clock.frame(&ctx, &mut app, Vec::new());
    assert!(
        text_at(&out, "0.60, 0.85, 0.95").is_some(),
        "{:?}",
        texts(&out)
    );
    assert!(!drawn(&out, "outside (0, 1]"), "{:?}", texts(&out));
}

#[test]
fn no_permissible_curve_without_points() {
    use seacraft_gui::floodable_view::permissible_curve;
    let (_ctx, app, _) = shown();
    let (mut res, _) = app.floodable_shown().unwrap();
    res.factor = Some(0.5);
    assert!(permissible_curve(&res).is_some());
    res.curves[0].points.clear();
    assert!(
        permissible_curve(&res).is_none(),
        "no points, no curve and no legend entry"
    );
    res.factor = None;
    res.curves[0].points = app.floodable_shown().unwrap().0.curves[0].points.clone();
    assert!(permissible_curve(&res).is_none(), "no factor");
}

// ---- CodeRabbit review -------------------------------------------------------

/// The view with Auto-recalculate off and the hull edited since its curves: a stale plot.
fn stale(settings: Option<FloodableSettings>) -> (egui::Context, App, Clock) {
    let (ctx, mut app, mut clock) = interactive(settings);
    let mut state = app.floodable_state().clone();
    state.auto_recalculate = false;
    app.set_floodable_state(state);
    let n = app.surface().unwrap().points.len();
    let all: Vec<usize> = (0..n).collect();
    app.move_points(&all, Vec3::new(20.0, 0.0, 0.0)).unwrap();
    clock.frame(&ctx, &mut app, Vec::new());
    assert!(app.floodable_shown().unwrap().1, "the plot is stale");
    (ctx, app, clock)
}

#[test]
fn copy_csv_is_disabled_while_stale() {
    let (_, app0, _) = shown();
    let (aft, fwd) = hull_ends(&app0);
    drop(app0);
    let (ctx, mut app, mut clock) =
        stale(layout(|s| s.options.bulkheads = vec![0.5 * (aft + fwd)]));
    let out = clock.frame(&ctx, &mut app, Vec::new());
    let copy = text_at(&out, "Copy CSV").unwrap_or_else(|| panic!("{:?}", texts(&out)));
    let copied = clock.click_commands(&ctx, &mut app, copy.center());
    assert!(
        copied.is_empty(),
        "stale verdicts are not copied: {copied:?}"
    );
}

#[test]
fn a_stale_open_view_is_counted() {
    let (_ctx, app, _clock) = stale(None);
    assert!(
        app.stale_results().contains(&"analysis view"),
        "{:?}",
        app.stale_results()
    );
}

#[test]
fn a_stale_plot_places_no_bulkhead() {
    let (ctx, mut app, mut clock, xs) = two_bulkheads();
    let mut state = app.floodable_state().clone();
    state.auto_recalculate = false;
    app.set_floodable_state(state);
    let n = app.surface().unwrap().points.len();
    let all: Vec<usize> = (0..n).collect();
    app.move_points(&all, Vec3::new(20.0, 0.0, 0.0)).unwrap();
    clock.frame(&ctx, &mut app, Vec::new());
    assert!(app.floodable_shown().unwrap().1, "the plot is stale");
    // Dragging on the old hull's plot moves nothing.
    let from = on_bulkhead(&app, xs[0]);
    clock.drag(&ctx, &mut app, from, 40.0);
    assert_eq!(bulkheads(&app), xs.to_vec(), "no drag on a stale plot");
    // Nor does Ctrl+click add one there.
    let t = app.floodable_drawn().unwrap().to_screen;
    let at = egui::pos2(
        0.5 * (t.x_to_screen(xs[0]) + t.x_to_screen(xs[1])),
        0.5 * (t.top + t.base),
    );
    let ctrl = egui::Modifiers::CTRL | egui::Modifiers::COMMAND;
    clock.frame(
        &ctx,
        &mut app,
        vec![
            egui::Event::PointerMoved(at),
            egui::Event::ModifiersChanged(ctrl),
        ],
    );
    clock.frame(&ctx, &mut app, vec![press_with(at, true, ctrl)]);
    clock.frame(&ctx, &mut app, vec![press_with(at, false, ctrl)]);
    clock.frame(
        &ctx,
        &mut app,
        vec![egui::Event::ModifiersChanged(egui::Modifiers::NONE)],
    );
    assert_eq!(
        bulkheads(&app),
        xs.to_vec(),
        "no Ctrl+click on a stale plot"
    );
}

#[test]
fn a_drag_is_cancelled_when_the_hull_moves_under_it() {
    let (ctx, mut app, mut clock, xs) = two_bulkheads();
    let mut state = app.floodable_state().clone();
    state.auto_recalculate = false;
    app.set_floodable_state(state);
    let from = on_bulkhead(&app, xs[0]);
    clock.drag_to(&ctx, &mut app, from, 40.0);
    assert!(
        app.floodable_state().drag.is_some(),
        "the drag is under way"
    );
    // The control channel moves the hull mid-drag: the plot's bounds are now the old hull's.
    let n = app.surface().unwrap().points.len();
    let all: Vec<usize> = (0..n).collect();
    app.move_points(&all, Vec3::new(20.0, 0.0, 0.0)).unwrap();
    clock.frame(&ctx, &mut app, Vec::new());
    assert!(app.floodable_shown().unwrap().1, "the plot is stale");
    assert!(
        app.floodable_state().drag.is_none(),
        "the drag is cancelled"
    );
    clock.frame(
        &ctx,
        &mut app,
        vec![press(from + egui::vec2(40.0, 0.0), false)],
    );
    clock.frame(&ctx, &mut app, Vec::new());
    assert_eq!(bulkheads(&app), xs.to_vec(), "the release writes nothing");
}

#[test]
fn add_places_a_bulkhead_on_the_hull_as_it_is_now() {
    let (ctx, mut app, mut clock) = stale(layout(|_| {}));
    let (min, max) = app.surface().unwrap().extents();
    let out = clock.frame(&ctx, &mut app, Vec::new());
    let add = text_at(&out, "+ Add").unwrap_or_else(|| panic!("{:?}", texts(&out)));
    clock.click(&ctx, &mut app, add.center());
    let now = bulkheads(&app);
    assert_eq!(now.len(), 1, "{now:?}");
    assert!(
        now[0] > min.x && now[0] < max.x,
        "{} not in {}..{}",
        now[0],
        min.x,
        max.x
    );
}

#[test]
fn undo_does_not_move_the_selection_to_another_bulkhead() {
    let (ctx, mut app, mut clock, xs) = two_bulkheads();
    let on = on_bulkhead(&app, xs[1]);
    clock.click(&ctx, &mut app, on);
    assert_eq!(app.floodable_state().selected, Some(1));
    // The list's × on the first bulkhead: the selection follows the second to index 0.
    let out = clock.frame(&ctx, &mut app, Vec::new());
    let remove = text_at(&out, "×").unwrap_or_else(|| panic!("{:?}", texts(&out)));
    clock.click(&ctx, &mut app, remove.center());
    assert_eq!(bulkheads(&app), vec![xs[1]]);
    assert_eq!(app.floodable_state().selected, Some(0));
    app.undo();
    assert_eq!(bulkheads(&app), xs.to_vec());
    let selected = app.floodable_state().selected;
    assert!(
        selected.is_none_or(|i| bulkheads(&app)[i] == xs[1]),
        "the selection names the bulkhead it named: {selected:?}"
    );
}

#[test]
fn opening_another_model_writes_the_permeabilities_again() {
    let (ctx, mut app, mut clock) = interactive(layout(|_| {}));
    clock.type_into(&ctx, &mut app, "0.60, 0.85, 0.95", "0.6, 1.5");
    let out = clock.frame(&ctx, &mut app, Vec::new());
    assert!(drawn(&out, "outside (0, 1]"), "{:?}", texts(&out));
    app.load_demo();
    app.set_floodable_view_open(true);
    let out = clock.frame(&ctx, &mut app, Vec::new());
    assert!(
        text_at(&out, "0.60, 0.85, 0.95").is_some(),
        "{:?}",
        texts(&out)
    );
    assert!(!drawn(&out, "outside (0, 1]"), "{:?}", texts(&out));
}

#[test]
fn saved_permeabilities_keep_their_digits() {
    let (ctx, mut app, mut clock) =
        interactive(layout(|s| s.options.permeabilities = vec![0.854, 0.95]));
    let out = clock.frame(&ctx, &mut app, Vec::new());
    assert!(text_at(&out, "0.854, 0.95").is_some(), "{:?}", texts(&out));
}

#[test]
fn the_legend_wraps_inside_the_plot() {
    let mus: Vec<f64> = (1..=20).map(|i| 0.05 * i as f64).collect();
    let (ctx, mut app, _) = interactive(layout(|s| {
        s.options.permeabilities = mus.clone();
        s.options.factor = Some(0.5);
    }));
    let out = wait_current(&ctx, &mut app);
    let t = app.floodable_drawn().unwrap().to_screen;
    for mu in &mus {
        let label = format!("μ = {mu:.2}");
        let at = text_at(&out, &label).unwrap_or_else(|| panic!("{label}: {:?}", texts(&out)));
        assert!(
            at.right() <= t.right + 14.5,
            "{label} at {at:?}, plot right {}",
            t.right
        );
        assert!(
            at.bottom() <= t.top,
            "{label} above the curves: {at:?}, top {}",
            t.top
        );
    }
}

#[test]
fn a_long_legend_leaves_the_curves_their_room() {
    let mus: Vec<f64> = (1..=60).map(|i| 0.01 * i as f64).collect();
    let (ctx, mut app, _) = interactive(layout(|s| s.options.permeabilities = mus));
    let out = wait_current(&ctx, &mut app);
    let t = app.floodable_drawn().unwrap().to_screen;
    let last = text_at(&out, "μ = 0.60").unwrap_or_else(|| panic!("{:?}", texts(&out)));
    assert!(
        last.bottom() <= t.top,
        "{last:?} above the curves at {}",
        t.top
    );
    // The smallest plot, 180 pt, under a one-row legend: 16 + 6 above the curves' band, 30 below the
    // plot, and the profile's 30 + 8 under the band.
    let smallest = 180.0 - 16.0 - 6.0 - 30.0 - 30.0 - 8.0;
    assert!(
        t.base - t.top >= smallest - 0.5,
        "the curves' band is {} pt under 60 permeabilities, below the smallest plot's {smallest}",
        t.base - t.top
    );
}

#[test]
fn the_export_errors_are_translated() {
    use seacraft_core::i18n::Key;
    let (_ctx, mut app, _clock) = stale(None);
    let path = std::env::temp_dir().join(format!("seacraft-fl-stale-{}.svg", std::process::id()));
    app.set_locale(seacraft_core::i18n::Locale::Tr);
    let e = app.write_floodable_svg(&path).unwrap_err();
    assert_eq!(e, app.tr().s(Key::FloodableViewExportStale));
}
