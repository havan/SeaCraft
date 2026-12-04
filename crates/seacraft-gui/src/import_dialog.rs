//! File ▸ New ▸ From a table of offsets…, once the file is picked: what the fit cannot read and
//! would leave out, the options, the fit's report and a preview of the fitted hull, refitted off
//! the window thread whenever they change. *Import* installs the fit the preview shows; a preview
//! fitted for other choices is drawn dimmed as out of date and cannot be imported.
//!
//! An import is a start to fair from, and the dialog says so: the fit passes a smooth net through
//! the readings, so hard chines come through only when the table gives them, and a keel, skeg or
//! bulb below the canoe body is smoothed over.

use seacraft_core::i18n::{Key, Tr};
use seacraft_core::offsets_fit::{self, FitIssue, FitOptions, FitReport, LeaveOut};
use seacraft_core::offsets_import::OffsetsTable;
use seacraft_core::{SubdivisionOptions, Surface};

use crate::jobs::{Job, Poll};
use crate::new_design::DialogRects;
use crate::theme;

/// The choices a fit was made for.
#[derive(Debug, Clone, PartialEq)]
struct FitKey {
    leave: Vec<bool>,
    rows: usize,
}

/// A finished fit.
pub struct Fitted {
    pub surface: Surface,
    pub report: FitReport,
    /// The table it was fitted to: the file's, less what was left out.
    pub table: OffsetsTable,
    /// The refined hull's section at each of the table's stations, `(y, z)` polylines: what the
    /// body plan draws against the readings.
    pub sections: Vec<Vec<Vec<(f64, f64)>>>,
}

/// The dialog's state, from the picked file to *Import*.
pub struct ImportDialogState {
    /// The file, for the log.
    pub source: String,
    /// The model's name: the file's stem.
    pub name: Option<String>,
    table: OffsetsTable,
    subdivision: SubdivisionOptions,
    /// What the fit cannot read, each with what leaving out gets past it; an error is the table
    /// refused as a whole.
    problems: Result<Vec<FitIssue>, String>,
    /// Per problem: leave it out.
    pub leave: Vec<bool>,
    /// Control points per station.
    pub rows: usize,
    /// The design draft on the drawing, metres from the table's keel; empty for none.
    pub draft: String,
    /// What the import would replace, when the dialog opened: a model or project changed
    /// meanwhile is not replaced without asking again.
    pub opened_at: crate::app::ReplaceStamp,
    job: Option<(FitKey, Job<Fitted>)>,
    last: Option<(FitKey, Result<Fitted, String>)>,
    /// *Import* (`create`) and *Cancel*, from the last frame (test hook).
    pub rects: DialogRects,
}

/// What the dialog asked for.
pub enum ImportDialogAction {
    None,
    Cancel,
    Import(Box<ImportRequest>),
}

/// A confirmed *Import*: the previewed fit and what it was asked for.
pub struct ImportRequest {
    pub surface: Surface,
    pub report: FitReport,
    pub left_out: Vec<FitIssue>,
    /// The design draft on the drawing, from the table's keel.
    pub draft: Option<f64>,
    pub name: Option<String>,
    pub source: String,
}

impl ImportDialogState {
    /// Open on a parsed table. Finding what the fit cannot read reads the sections only (no
    /// fit), so it runs here; the fit itself runs in [`Self::update`]'s job.
    pub fn new(
        source: String,
        name: Option<String>,
        table: OffsetsTable,
        subdivision: SubdivisionOptions,
        opened_at: crate::app::ReplaceStamp,
    ) -> Self {
        let rows = FitOptions::default().rows;
        let opts = FitOptions {
            rows,
            subdivision,
            ..FitOptions::default()
        };
        let problems = offsets_fit::resolve(&table, &opts).map(|(_, applied)| applied);
        let leave = vec![true; problems.as_ref().map_or(0, Vec::len)];
        Self {
            source,
            name,
            table,
            subdivision,
            problems,
            leave,
            rows,
            draft: String::new(),
            opened_at,
            job: None,
            last: None,
            rects: DialogRects::default(),
        }
    }

    fn key(&self) -> FitKey {
        FitKey {
            leave: self.leave.clone(),
            rows: self.rows,
        }
    }

    fn opts(&self) -> FitOptions {
        FitOptions {
            rows: self.rows,
            subdivision: self.subdivision,
            ..FitOptions::default()
        }
    }

    /// What the fit cannot read, each with its remedy; an error is the table refused as a whole.
    pub fn problems(&self) -> Result<&[FitIssue], &str> {
        self.problems.as_deref().map_err(String::as_str)
    }

    /// The problems ticked to leave out.
    pub fn left_out(&self) -> Vec<FitIssue> {
        match &self.problems {
            Ok(p) => p
                .iter()
                .zip(&self.leave)
                .filter(|(_, l)| **l)
                .map(|(p, _)| p.clone())
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    /// The draft field: `Ok(None)` when empty, an error when it is not a positive length.
    pub fn draft_value(&self) -> Result<Option<f64>, &'static str> {
        let t = self.draft.trim();
        if t.is_empty() {
            return Ok(None);
        }
        match t.replace(',', ".").parse::<f64>() {
            Ok(d) if d.is_finite() && d > 0.0 => Ok(Some(d)),
            _ => Err("not a positive length"),
        }
    }

    /// The fit for the current choices, once it has finished.
    pub fn current(&self) -> Option<&Result<Fitted, String>> {
        let key = self.key();
        self.last
            .as_ref()
            .filter(|(k, _)| *k == key)
            .map(|(_, r)| r)
    }

    /// A fit is running.
    pub fn busy(&self) -> bool {
        self.job.is_some()
    }

    /// Collect a finished fit, and start one for the current choices when the last is for
    /// others. One fit runs at a time; edits made meanwhile are fitted when it ends.
    pub fn update(&mut self) {
        if let Some((key, job)) = &self.job {
            let done = match job.poll() {
                Poll::Running => return,
                Poll::Done(f) => Ok(f),
                Poll::Failed(e) => Err(e),
            };
            self.last = Some((key.clone(), done));
            self.job = None;
        }
        if self.problems.is_err() || self.current().is_some() {
            return;
        }
        let key = self.key();
        let leave: Vec<LeaveOut> = self.left_out().into_iter().map(|i| i.leave_out).collect();
        let table = offsets_fit::leave_out(&self.table, &leave);
        let opts = self.opts();
        let job = Job::spawn(0, move || {
            let (surface, report) = offsets_fit::fit(&table, &opts)?;
            let hull = seacraft_core::hydro::Hull::new(&surface, opts.subdivision);
            let sections = table
                .stations
                .iter()
                .map(|st| {
                    seacraft_core::curves::station_polygons(&hull, st.x)
                        .1
                        .into_iter()
                        .map(|poly| poly.into_iter().map(|p| (p.y, p.z)).collect())
                        .collect()
                })
                .collect();
            Ok(Fitted {
                surface,
                report,
                table,
                sections,
            })
        });
        self.job = Some((key, job));
    }

    /// Why *Import* is unavailable, if it is.
    fn problem(&self, tr: Tr) -> Option<String> {
        if let Err(e) = &self.problems {
            return Some(tr.fmt(Key::ImportOffsetsTableRefused, &[("error", e)]));
        }
        if self.draft_value().is_err() {
            return Some(tr.s(Key::ImportOffsetsDraftBad).to_owned());
        }
        match self.current() {
            None => Some(tr.s(Key::ImportOffsetsFitting).to_owned()),
            Some(Err(e)) => Some(tr.fmt(Key::ImportOffsetsNotFitted, &[("error", e)])),
            Some(Ok(f)) => self.below_hull(f).map(|by| {
                tr.fmt(
                    Key::ImportOffsetsDraftBelowHull,
                    &[("mm", &format!("{:.0}", by * 1000.0))],
                )
            }),
        }
    }

    /// How far below the fitted hull the draft field's waterline lies, metres, when it does: the
    /// draft is measured from the table's keel, which may be on a station left out.
    fn below_hull(&self, f: &Fitted) -> Option<f64> {
        let d = self.draft_value().ok().flatten()?;
        let on_net = f.report.draft_from_table(d);
        (on_net <= 0.0).then_some(-on_net)
    }

    /// *Import*, when the current fit has finished (tests drive it through the button).
    fn request(&mut self) -> Option<ImportRequest> {
        let draft = self.draft_value().ok()?;
        let left_out = self.left_out();
        let key = self.key();
        let (k, done) = self.last.take()?;
        if k != key {
            self.last = Some((k, done));
            return None;
        }
        match done {
            Ok(f) if self.below_hull(&f).is_some() => {
                self.last = Some((k, Ok(f)));
                None
            }
            Ok(f) => Some(ImportRequest {
                surface: f.surface,
                report: f.report,
                left_out,
                draft,
                name: self.name.clone(),
                source: self.source.clone(),
            }),
            Err(e) => {
                self.last = Some((k, Err(e)));
                None
            }
        }
    }
}

/// Draw the dialog.
pub fn import_dialog(
    ctx: &egui::Context,
    state: &mut ImportDialogState,
    tr: Tr,
) -> ImportDialogAction {
    state.update();
    if state.busy() {
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
    }
    let mut action = ImportDialogAction::None;
    let modal = egui::Modal::new(egui::Id::unique("import_offsets_dialog")).show(ctx, |ui| {
        ui.set_width(900.0);
        ui.label(
            egui::RichText::new(tr.s(Key::ImportOffsetsTitle))
                .heading()
                .color(theme::TEXT_PRIMARY),
        );
        ui.label(
            egui::RichText::new(&state.source)
                .small()
                .color(theme::TEXT_MUTED),
        );
        ui.add_space(4.0);
        ui.label(egui::RichText::new(tr.s(Key::ImportOffsetsNote)).color(theme::TEXT_SECONDARY));
        ui.separator();
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(440.0);
                egui::ScrollArea::vertical()
                    .max_height(420.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| left_column(ui, state, tr));
            });
            ui.add_space(8.0);
            ui.vertical(|ui| preview(ui, state, tr));
        });
        ui.separator();
        ui.horizontal(|ui| {
            let problem = state.problem(tr);
            if let Some(p) = &problem {
                let colour = if state.busy() && state.current().is_none() {
                    theme::TEXT_MUTED
                } else {
                    theme::FAIL
                };
                ui.colored_label(colour, p);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let import = ui.add_enabled(
                    problem.is_none(),
                    theme::primary_button(tr.s(Key::ImportOffsetsImport)),
                );
                state.rects.create = import.rect;
                if import.clicked() {
                    if let Some(r) = state.request() {
                        action = ImportDialogAction::Import(Box::new(r));
                    }
                }
                let cancel = ui.button(tr.s(Key::CommonCancel));
                state.rects.cancel = cancel.rect;
                if cancel.clicked() {
                    action = ImportDialogAction::Cancel;
                }
            });
        });
    });
    if modal.should_close() && matches!(action, ImportDialogAction::None) {
        action = ImportDialogAction::Cancel;
    }
    action
}

fn heading(ui: &mut egui::Ui, text: &str) {
    ui.add_space(4.0);
    ui.label(egui::RichText::new(text).color(theme::TEXT_PRIMARY));
}

fn left_column(ui: &mut egui::Ui, state: &mut ImportDialogState, tr: Tr) {
    heading(ui, tr.s(Key::ImportOffsetsProblems));
    match &state.problems {
        Err(e) => {
            ui.colored_label(
                theme::FAIL,
                tr.fmt(Key::ImportOffsetsTableRefused, &[("error", e)]),
            );
        }
        Ok(found) if found.is_empty() => {
            ui.label(
                egui::RichText::new(tr.s(Key::ImportOffsetsNoProblems)).color(theme::TEXT_MUTED),
            );
        }
        Ok(found) => {
            ui.label(
                egui::RichText::new(tr.s(Key::ImportOffsetsProblemsHint))
                    .small()
                    .color(theme::TEXT_MUTED),
            );
            for (issue, leave) in found.iter().zip(state.leave.iter_mut()) {
                ui.checkbox(
                    leave,
                    tr.fmt(
                        Key::ImportOffsetsLeaveOut,
                        &[("what", &issue.leave_out.describe(tr))],
                    ),
                );
                ui.indent(("why", issue.x.to_bits()), |ui| {
                    ui.label(
                        egui::RichText::new(&issue.message)
                            .small()
                            .color(theme::TEXT_MUTED),
                    );
                });
            }
        }
    }

    heading(ui, tr.s(Key::ImportOffsetsOptions));
    egui::Grid::new("import_offsets_options")
        .num_columns(3)
        .spacing(egui::vec2(8.0, 6.0))
        .show(ui, |ui| {
            crate::new_design::field(
                ui,
                tr.s(Key::ImportOffsetsRows),
                theme::num(&mut state.rows)
                    .speed(0.2)
                    .range(3..=offsets_fit::MAX_ROWS),
                "",
            );
            ui.end_row();
            crate::new_design::field(
                ui,
                tr.s(Key::ImportOffsetsDraft),
                egui::TextEdit::singleline(&mut state.draft).desired_width(80.0),
                "m",
            );
            ui.end_row();
        });
    ui.label(
        egui::RichText::new(tr.s(Key::ImportOffsetsDraftHint))
            .small()
            .color(theme::TEXT_MUTED),
    );

    heading(ui, tr.s(Key::ImportOffsetsReport));
    let shown = state.current().or(state.last.as_ref().map(|(_, r)| r));
    match shown {
        None => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(
                    egui::RichText::new(tr.s(Key::ImportOffsetsFitting)).color(theme::TEXT_MUTED),
                );
            });
        }
        Some(Err(e)) => {
            ui.colored_label(
                theme::FAIL,
                tr.fmt(Key::ImportOffsetsNotFitted, &[("error", e)]),
            );
        }
        Some(Ok(f)) => {
            let stale = state.current().is_none();
            ui.scope(|ui| {
                if stale {
                    ui.multiply_opacity(theme::STALE_OPACITY);
                }
                ui.label(
                    egui::RichText::new(tr.fmt(
                        Key::ImportOffsetsReportLine,
                        &[
                            ("stations", &f.table.stations.len().to_string()),
                            ("worst", &format!("{:.1}", f.report.worst_m * 1000.0)),
                            ("mean", &format!("{:.1}", f.report.mean_m * 1000.0)),
                        ],
                    ))
                    .color(theme::TEXT_PRIMARY),
                );
                for w in &f.report.warnings {
                    ui.label(
                        egui::RichText::new(w.message(tr))
                            .small()
                            .color(theme::WARN),
                    );
                }
            });
        }
    }
}

/// The fitted net in profile, and in the body plan the fitted hull's sections at the table's
/// stations with the table's readings on them (left-out readings and stations in the failure
/// colour); dimmed while out of date.
fn preview(ui: &mut egui::Ui, state: &ImportDialogState, tr: Tr) {
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(tr.s(Key::NewDesignPreview)).color(theme::TEXT_PRIMARY));
        if state.busy() {
            ui.spinner();
        }
        if state.current().is_none() && state.last.is_some() {
            ui.label(egui::RichText::new(tr.s(Key::NewDesignOutOfDate)).color(theme::STALE));
        }
    });
    let (rect, _) = ui.allocate_exact_size(egui::vec2(430.0, 400.0), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 4.0, theme::CANVAS);
    painter.rect_stroke(
        rect,
        4.0,
        egui::Stroke::new(1.0, theme::FRAME),
        egui::StrokeKind::Inside,
    );
    let shown = state.current().or(state.last.as_ref().map(|(_, r)| r));
    let Some(Ok(f)) = shown else { return };
    let mut painter = painter;
    if state.current().is_none() {
        painter.multiply_opacity(theme::STALE_OPACITY);
    }
    let s = &f.surface;
    if s.points.is_empty() {
        return;
    }
    let (min, max) = s.extents();
    let net = egui::Stroke::new(1.0, theme::CONTROL_NET);
    let dropped = egui::Stroke::new(1.0, theme::FAIL);
    let caption = |r: egui::Rect, text: &str| {
        painter.text(
            r.left_top() + egui::vec2(4.0, 2.0),
            egui::Align2::LEFT_TOP,
            text,
            theme::caption_font(),
            theme::TEXT_SECONDARY,
        );
    };
    let inner = rect.shrink(6.0);
    let (top, bottom) = inner.split_top_bottom_at_fraction(0.4);
    let draft = state.draft_value().ok().flatten();
    // The draft is from the table's keel, kept when its station is left out.
    let keel = state.table.keel_z();
    let left_out = state.left_out();

    // Profile: the net, the waterline at the given draft, stations left out.
    let map = crate::new_design::fit(top.shrink(12.0), (min.x, min.z), (max.x, max.z));
    caption(top, tr.s(Key::NewDesignProfileCaption));
    for e in &s.edges {
        let (a, b) = (s.points[e.a].p, s.points[e.b].p);
        painter.line_segment([map(a.x, a.z), map(b.x, b.z)], net);
    }
    if let Some(d) = draft {
        let dwl = egui::Stroke::new(1.0, theme::DWL);
        painter.line_segment([map(min.x, keel + d), map(max.x, keel + d)], dwl);
    }
    for issue in &left_out {
        if let LeaveOut::Station { x } = issue.leave_out {
            painter.line_segment([map(x, min.z), map(x, max.z)], dropped);
        }
    }

    // Body plan, starboard half as a table draws it: the fitted sections, the readings on them.
    let half = max.y.abs().max(min.y.abs()).max(1e-6);
    let map = crate::new_design::fit(
        bottom.shrink2(egui::vec2(12.0, 16.0)),
        (0.0, min.z),
        (half, max.z),
    );
    caption(bottom, tr.s(Key::NewDesignBodyPlanCaption));
    let section = egui::Stroke::new(1.0, theme::CONTROL_NET);
    for polys in &f.sections {
        for poly in polys {
            // The cut runs round both sides; a table draws the starboard half, so only spans
            // with both ends to starboard.
            for w in poly.windows(2) {
                if w[0].0 >= -1e-9 && w[1].0 >= -1e-9 {
                    painter.line_segment([map(w[0].0, w[0].1), map(w[1].0, w[1].1)], section);
                }
            }
        }
    }
    painter.line_segment(
        [map(0.0, min.z), map(0.0, max.z)],
        egui::Stroke::new(1.0, theme::FRAME),
    );
    let dot = |y: f64, z: f64, colour| painter.circle_filled(map(y, z), 1.8, colour);
    for st in &f.table.stations {
        for &(z, y) in &st.half_breadths {
            dot(y, z, theme::TEXT_PRIMARY);
        }
        for &(y, z) in &st.buttocks {
            dot(y, z, theme::TEXT_PRIMARY);
        }
        for &(y, z) in &st.chines {
            dot(y, z, theme::TEXT_PRIMARY);
        }
        if let Some(y) = st.sheer_half_breadth {
            dot(y, st.sheer_z, theme::TEXT_PRIMARY);
        }
    }
    for issue in &left_out {
        if let LeaveOut::Reading { y, z, .. } = issue.leave_out {
            painter.circle_stroke(map(y, z), 4.0, dropped);
        }
    }
    if let Some(d) = draft {
        let dwl = egui::Stroke::new(1.0, theme::DWL);
        painter.line_segment([map(0.0, keel + d), map(half, keel + d)], dwl);
    }
}
