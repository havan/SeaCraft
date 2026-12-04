//! File ▸ New ▸ From a table of offsets…, driven headlessly: the file dialog takes a path, the
//! import dialog fits off the window thread and lists what it would leave out, and *Import*
//! makes the fitted hull the model.

use egui::accesskit::Role;
use seacraft_gui::App;

const BOX_TABLE: &str = "station_x,keel,sheer,sheer_hb,wl:0.25,wl:0.5,wl:0.75
0,0,1,0.5,0.4,0.48,0.5
1,0,1,0.5,0.4,0.48,0.5
2,0,1,0.5,0.4,0.48,0.5
";

fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "seacraft-gui-offsets-import-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

struct Window {
    ctx: egui::Context,
    app: App,
    widgets: Vec<(Role, String, egui::Rect)>,
}

impl Window {
    fn new(app: App) -> Self {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut w = Self {
            ctx,
            app,
            widgets: Vec::new(),
        };
        w.frame(vec![]);
        w.frame(vec![]);
        w
    }

    fn frame(&mut self, events: Vec<egui::Event>) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1600.0, 1000.0),
            )),
            events,
            ..Default::default()
        };
        let app = &mut self.app;
        let mut out = self.ctx.run_ui(input, |ui| app.draw(ui));
        out.textures_delta.clear();
        self.widgets = out
            .platform_output
            .accesskit_update
            .map(|update| {
                update
                    .nodes
                    .iter()
                    .filter_map(|(_, node)| {
                        let b = node.bounds()?;
                        let rect = egui::Rect::from_min_max(
                            egui::pos2(b.x0 as f32, b.y0 as f32),
                            egui::pos2(b.x1 as f32, b.y1 as f32),
                        );
                        Some((node.role(), node.label().unwrap_or("").to_owned(), rect))
                    })
                    .collect()
            })
            .unwrap_or_default();
    }

    fn click(&mut self, label: &str) {
        self.frame(vec![]);
        let rect = self
            .widgets
            .iter()
            .find(|(r, l, _)| *r == Role::Button && l == label)
            .map(|(_, _, rect)| *rect)
            .unwrap_or_else(|| panic!("no `{label}` button"));
        let pos = rect.center();
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        };
        self.frame(vec![egui::Event::PointerMoved(pos), button(true)]);
        self.frame(vec![button(false)]);
    }

    /// Open the dialog, type `path` and accept it.
    fn import(&mut self, path: &std::path::Path) {
        self.app.request_import_offsets();
        // The dialog's first frame is an invisible sizing pass.
        self.frame(vec![]);
        self.frame(vec![]);
        assert!(self.app.dialog_open(), "the import asks for a file");
        self.app.set_dialog_path(&path.to_string_lossy());
        self.click("OK");
    }

    /// Frames until the import dialog's fit for its current choices has finished.
    fn wait_for_fit(&mut self) {
        for _ in 0..1000 {
            let dialog = self.app.import_dialog().expect("the import dialog is open");
            if dialog.current().is_some() {
                self.frame(vec![]);
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
            self.frame(vec![]);
        }
        panic!("the fit did not finish: {}", self.app.status());
    }

    /// Wait for the fit and press *Import*.
    fn wait_for_model(&mut self) {
        self.wait_for_fit();
        self.click("Import");
        assert!(
            self.app.import_dialog().is_none(),
            "Import closes the dialog"
        );
    }
}

#[test]
fn importing_a_table_of_offsets_installs_the_fitted_hull() {
    let path = scratch("box.csv");
    std::fs::write(&path, BOX_TABLE).unwrap();
    let mut w = Window::new(App::headless_empty());
    w.import(&path);
    assert!(
        !w.app.dialog_open(),
        "the file dialog closes once the table is read"
    );
    assert!(w.app.import_dialog().is_some(), "the import dialog opens");
    w.wait_for_model();
    let s = w.app.surface().expect("a model");
    assert!(s.points.len() > 20, "a fitted net");
    assert!(
        w.app.status().contains("mm"),
        "the status says how close the hull is: {}",
        w.app.status()
    );
}

/// A file the reader refuses keeps the dialog open, with the line it could not read.
#[test]
fn a_bad_table_keeps_the_dialog_open_with_its_line() {
    let path = scratch("bad.csv");
    std::fs::write(&path, "kind,station_x,ordinate,value\nfoo,1,,2\n").unwrap();
    let mut w = Window::new(App::headless_empty());
    w.import(&path);
    w.frame(vec![]);
    assert!(w.app.dialog_open(), "the dialog stays open");
    assert!(
        w.app.status().contains("line 2"),
        "the error, also logged, names the line: {}",
        w.app.status()
    );
    assert!(w.app.surface().is_none());
}

/// A fit that finishes after the model changed replaces nothing: the newer model stays, and the
/// log says why.
#[test]
fn a_fit_overtaken_by_another_model_is_dropped() {
    let path = scratch("box-stale.csv");
    std::fs::write(&path, BOX_TABLE).unwrap();
    let mut w = Window::new(App::headless_empty());
    w.import(&path);
    w.wait_for_fit();
    // Another model arrives while the dialog is open (as the control channel can load one).
    w.app.load_demo();
    w.click("Import");
    assert_eq!(w.app.surface().unwrap().settings.name, "SeaCraft 12");
    assert!(
        w.app.status().contains("not installed"),
        "{}",
        w.app.status()
    );
}

/// A hull whose net keel the fit pulls below the table's keel (the kayık example's table, 87 mm):
/// the status that ends the import says to add that to the drawing's draft, since the dialog
/// takes no draft and SeaCraft measures drafts from the lowest control point.
#[test]
fn the_status_names_the_draft_correction() {
    use seacraft_core::examples::{build, Example};
    use seacraft_core::hydro::Hull;
    use seacraft_core::offsets;
    let (src, _) = build(Example::Kayik9m).unwrap();
    let hull = Hull::new(
        &src,
        seacraft_core::offsets_fit::FitOptions::default().subdivision,
    );
    let wls = offsets::default_waterlines(&hull, 12);
    let bts = offsets::default_buttocks(&hull, 6);
    let table = offsets::table_of_offsets(&hull, 24, &wls, &bts);
    let ends = offsets::end_stations(&hull, &wls, &bts);
    let path = scratch("kayik.csv");
    std::fs::write(&path, offsets::csv_long(&table, &ends)).unwrap();
    let mut w = Window::new(App::headless_empty());
    w.import(&path);
    w.wait_for_model();
    let status = w.app.status().to_owned();
    assert!(status.contains("87."), "{status}");
    assert!(status.contains("draft"), "{status}");
}

/// The Offsets view's *Copy CSV*, saved to a file, is a table the import takes: the round trip a
/// person makes from the window, which once failed on the view's display headers.
#[test]
fn the_offsets_views_copy_imports() {
    use seacraft_gui::analysis_views::AnalysisView;
    let mut demo = App::headless_for_test(None);
    demo.open_analysis_view(AnalysisView::Offsets);
    demo.wait_analysis_view(AnalysisView::Offsets);
    let csv = demo.analysis_view_csv(AnalysisView::Offsets).unwrap();
    let path = scratch("copied.csv");
    std::fs::write(&path, &csv).unwrap();
    let mut w = Window::new(App::headless_empty());
    w.import(&path);
    assert!(!w.app.dialog_open(), "the copy is read: {}", w.app.status());
    w.wait_for_model();
    assert!(
        w.app.status().contains("Hull fitted to"),
        "{}",
        w.app.status()
    );
}

/// The container ship's table: the bulb's tip at the forward end station is a problem the dialog
/// lists, ticked to leave out; imported, the log names it. Unticked, the fit refuses the table and
/// *Import* waits.
#[test]
fn a_problem_is_left_out_unless_unticked() {
    use seacraft_core::examples::{build, Example};
    use seacraft_core::hydro::Hull;
    use seacraft_core::offsets;
    let (src, _) = build(Example::Container230m).unwrap();
    let hull = Hull::new(
        &src,
        seacraft_core::offsets_fit::FitOptions::default().subdivision,
    );
    let wls = offsets::default_waterlines(&hull, 6);
    let bts = offsets::default_buttocks(&hull, 4);
    let table = offsets::table_of_offsets(&hull, 21, &wls, &bts);
    let ends = offsets::end_stations(&hull, &wls, &bts);
    let path = scratch("container.csv");
    std::fs::write(&path, offsets::csv_wide(&table, &ends)).unwrap();
    let mut w = Window::new(App::headless_empty());
    w.import(&path);
    let problems = w.app.import_dialog().unwrap().problems().unwrap().len();
    assert_eq!(problems, 1);

    w.app.import_dialog_mut().unwrap().leave[0] = false;
    w.wait_for_fit();
    let d = w.app.import_dialog().unwrap();
    assert!(
        matches!(d.current(), Some(Err(_))),
        "unticked, the fit refuses"
    );
    w.click("Import");
    assert!(w.app.surface().is_none(), "nothing to import");

    w.app.import_dialog_mut().unwrap().leave[0] = true;
    w.app.import_dialog_mut().unwrap().draft = "10.8".into();
    w.wait_for_model();
    let log = w
        .app
        .messages()
        .entries()
        .map(|m| m.text.clone())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(log.contains("Left out the reading"), "{log}");
    let s = w.app.surface().expect("imported");
    assert!(
        s.settings.draft > 10.8,
        "the drawing's draft, converted: {}",
        s.settings.draft
    );
}

/// A project edit made while the dialog is open (as the control channel can make one) is not
/// replaced by *Import*.
#[test]
fn a_project_edit_while_the_dialog_is_open_is_kept() {
    let path = scratch("edit.csv");
    std::fs::write(&path, BOX_TABLE).unwrap();
    let mut w = Window::new(App::headless_empty());
    w.import(&path);
    w.wait_for_fit();
    w.app.set_kg(3.0);
    w.click("Import");
    assert!(w.app.surface().is_none(), "nothing installed over the edit");
    assert_eq!(w.app.project().kg, Some(3.0));
}

/// The draft on the drawing is from the table's keel. When that keel is on a station left out,
/// a draft whose waterline falls below the fitted hull is refused; a deeper one imports,
/// converted from the table's keel.
#[test]
fn a_draft_below_the_fitted_hull_is_refused() {
    let csv = "station_x,keel,sheer,sheer_hb,wl:0.25,wl:0.5,wl:0.75
0,0,1,0.5,0.4,0.48,0.5
1,0,1,0.5,0.4,0.48,0.5
2,-0.5,1,0.5,,,
3,0,1,0.5,0.4,0.48,0.5
4,0,1,0.5,0.4,0.48,0.5
";
    let path = scratch("deep-keel.csv");
    std::fs::write(&path, csv).unwrap();
    let mut w = Window::new(App::headless_empty());
    w.import(&path);
    assert_eq!(w.app.import_dialog().unwrap().problems().unwrap().len(), 1);
    w.app.import_dialog_mut().unwrap().draft = "0.3".into();
    w.wait_for_fit();
    w.click("Import");
    assert!(
        w.app.surface().is_none(),
        "the waterline would be below the hull"
    );
    w.app.import_dialog_mut().unwrap().draft = "0.8".into();
    w.wait_for_model();
    let s = w.app.surface().expect("imported");
    let net_keel = s.points.iter().map(|p| p.p.z).fold(f64::INFINITY, f64::min);
    assert!(
        (s.settings.draft - (-0.5 + 0.8 - net_keel)).abs() < 1e-9,
        "{} {net_keel}",
        s.settings.draft
    );
}

/// The import dialog owns the keyboard: Ctrl+N does not open New design behind it.
#[test]
fn shortcuts_wait_while_the_import_dialog_is_open() {
    let path = scratch("keys.csv");
    std::fs::write(&path, BOX_TABLE).unwrap();
    let mut w = Window::new(App::headless_empty());
    w.import(&path);
    assert!(w.app.import_dialog().is_some());
    let ev = |pressed| egui::Event::Key {
        key: egui::Key::N,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers: egui::Modifiers::CTRL | egui::Modifiers::COMMAND,
    };
    w.frame(vec![ev(true), ev(false)]);
    w.frame(vec![]);
    assert!(
        !w.app.new_design_open(),
        "Ctrl+N waits for the import dialog"
    );
    assert!(w.app.import_dialog().is_some());
}
