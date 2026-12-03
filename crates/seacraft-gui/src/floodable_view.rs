//! The Floodable length view in the Analysis drawer: the curves of the hull at the layout's loading, and the
//! layout's bulkheads judged against them.
//!
//! The curves take seconds (a trial waterline sweep on the refined hull), so they compute on the App's job
//! and, like the Heel view, can wait for Recalculate (F5) when Auto-recalculate is off. The factor and the
//! bulkheads only re-judge finished curves (`floodable::recheck`), at once and never on a job.
//!
//! The panel never changes the project: it returns what the user asked for as [`FloodableAction`]s, which
//! `App::floodable_view_drawer` applies (each settings edit one undo step). The layout lives in the project
//! file; a project without one shows the defaults, and the first edit saves them.
//!
//! The verdict is in words, within or over the permissible length or not judged and why: never pass or fail.

use crate::analysis_views::{AnalysisView, TableColumn, ViewTable, NO_VALUE};
use crate::panels::{self, ColumnKind, EngCell};
use crate::theme;
use eframe::egui;
use seacraft_core::floodable::{self, FloodableCurve, FloodableResult, FloodableSettings};
use seacraft_core::i18n::{Key, Tr};

/// The view's state between frames, kept by the App for the session (not saved).
#[derive(Debug, Clone, PartialEq)]
pub struct FloodableViewState {
    /// Recompute the curves when what they depend on changes; off, they wait for Recalculate (F5).
    pub auto_recalculate: bool,
    /// The bulkhead selected in the list or on the plot (index into the layout's bulkheads).
    pub selected: Option<usize>,
    /// A bulkhead being dragged along the plot.
    pub drag: Option<BulkheadDrag>,
    /// The permeabilities as typed, comma separated: written to the layout only when they parse.
    pub permeabilities_text: String,
    /// Why the typed permeabilities are not used.
    pub permeabilities_error: Option<String>,
    /// The permeabilities `permeabilities_text` was last written from or parsed to: when the layout's
    /// differ (undo, `project.set`, another model), the text is written again.
    pub permeabilities_seen: Vec<f64>,
}

impl Default for FloodableViewState {
    fn default() -> Self {
        Self {
            auto_recalculate: true,
            selected: None,
            drag: None,
            permeabilities_text: String::new(),
            permeabilities_error: None,
            permeabilities_seen: Vec::new(),
        }
    }
}

/// A bulkhead held on the plot: its index and the whole list as it would be with the bulkhead where the
/// pointer is. Drawn each frame by re-judging a copy of the curves; written on release.
#[derive(Debug, Clone, PartialEq)]
pub struct BulkheadDrag {
    pub index: usize,
    pub preview: Vec<f64>,
    /// The length axis's top when the drag began: kept until the release, so the plot does not rescale
    /// under the pointer.
    pub length_top: f64,
}

/// What the view asked for, applied by the App after the panel.
#[derive(Debug, Clone, PartialEq)]
pub enum FloodableAction {
    None,
    /// New layout settings: written to the project as one undoable edit.
    SetSettings(FloodableSettings),
    /// Take the layout out of the project (undoable).
    Remove,
    /// Compute the curves now (the button or F5).
    Recalculate,
    /// "Export SVG…": the current curves as a plot.
    ExportSvg,
    /// "Copy CSV": the compartments table.
    CopyCsv,
    /// Show another Analysis view in the drawer.
    Open(AnalysisView),
    Close,
}

/// A finished computation: the curves (with no bulkheads judged) and the level they were computed at.
#[derive(Debug, Clone, PartialEq)]
pub struct FloodableOut {
    pub result: FloodableResult,
    pub level: u8,
}

/// What the panel draws.
pub struct FloodablePanel<'a> {
    /// The layout in force: the project's, or the defaults when it has none.
    pub settings: &'a FloodableSettings,
    /// The project has a layout of its own (else the inputs show the defaults).
    pub saved: bool,
    /// The last curves computed, the layout's factor and bulkheads applied.
    pub shown: Option<&'a FloodableResult>,
    /// `shown` is for other inputs than the current ones.
    pub stale: bool,
    pub busy: bool,
    /// The curves are current: export allowed.
    pub current: bool,
    /// Why computing the current inputs failed.
    pub failure: Option<&'a str>,
    /// The project's loading conditions, by name.
    pub conditions: &'a [String],
    /// The hull's ends along x, for adding a bulkhead before any curve exists.
    pub hull_ends: Option<(f64, f64)>,
}

/// Draw the view. Returns every action the user took this frame, in order, and where the plot was drawn.
pub fn show(
    ui: &mut egui::Ui,
    state: &mut FloodableViewState,
    p: FloodablePanel<'_>,
    tr: Tr,
) -> (Vec<FloodableAction>, Option<PlotResponse>) {
    let mut actions = Vec::new();
    let mut plot = None;
    ui.horizontal_wrapped(|ui| {
        for other in AnalysisView::ALL {
            let shown = other == AnalysisView::Floodable;
            if ui
                .selectable_label(shown, other.tab_label_tr(shown, tr))
                .clicked()
                && !shown
            {
                actions.push(FloodableAction::Open(other));
            }
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .button("✕")
                .on_hover_text(tr.s(Key::FloodableViewCloseTip))
                .clicked()
            {
                actions.push(FloodableAction::Close);
            }
        });
    });
    let mut settings = p.settings.clone();
    let mut edited = inputs(ui, state, &mut settings, p.conditions, tr);
    edited |= bulkhead_list(ui, state, &mut settings, p.hull_ends, tr);
    if edited {
        actions.push(FloodableAction::SetSettings(settings));
    }
    ui.horizontal_wrapped(|ui| {
        ui.checkbox(&mut state.auto_recalculate, tr.s(Key::FloodableViewAuto))
            .on_hover_text(tr.s(Key::FloodableViewAutoTip));
        let wanted = !state.auto_recalculate && (p.stale || p.shown.is_none()) && !p.busy;
        let label = tr.s(Key::FloodableViewRecalculate);
        let button = if wanted {
            theme::primary_button(label)
        } else {
            egui::Button::new(label)
        };
        if ui
            .add_enabled(!p.busy, button)
            .on_hover_text(tr.s(Key::FloodableViewRecalculateTip))
            .clicked()
        {
            actions.push(FloodableAction::Recalculate);
        }
        // Curves with no point are no plot and judge nothing: neither is exported nor copied as a result.
        let has_curves = p
            .shown
            .is_some_and(|r| r.curves.iter().any(|c| !c.points.is_empty()));
        if ui
            .add_enabled(
                p.current && has_curves,
                egui::Button::new(tr.s(Key::FloodableViewExportSvg)),
            )
            .on_hover_text(tr.s(Key::FloodableViewExportSvgTip))
            .clicked()
        {
            actions.push(FloodableAction::ExportSvg);
        }
        let has_table = p
            .shown
            .and_then(|r| r.curves.first())
            .is_some_and(|c| !c.checks.is_empty());
        // Out-of-date verdicts are not copied: the pasted table would carry no mark of it.
        if ui
            .add_enabled(
                p.current && has_curves && has_table,
                egui::Button::new(tr.s(Key::AnalysisBtnCopyCsv)),
            )
            .clicked()
        {
            actions.push(FloodableAction::CopyCsv);
        }
        if p.saved
            && ui
                .button(tr.s(Key::FloodableViewRemove))
                .on_hover_text(tr.s(Key::FloodableViewRemoveTip))
                .clicked()
        {
            actions.push(FloodableAction::Remove);
        }
        if p.busy {
            ui.spinner();
        }
        if p.stale && p.shown.is_some() {
            let (text, colour) = if p.failure.is_some() && !p.busy {
                // Nothing runs: the current inputs failed (the message is under this row).
                (tr.s(Key::FloodableViewStaleFailed), theme::WARN)
            } else if p.busy || state.auto_recalculate {
                (tr.s(Key::FloodableViewStaleRecomputing), theme::STALE)
            } else {
                (tr.s(Key::FloodableViewStaleManual), theme::WARN)
            };
            ui.label(
                egui::RichText::new(text)
                    .size(theme::SMALL_SIZE)
                    .color(colour),
            );
        }
    });
    if let Some(msg) = p.failure {
        ui.colored_label(theme::FAIL, format!("⚠ {msg}"));
    }
    let Some(res) = p.shown else {
        return (actions, plot);
    };
    ui.scope(|ui| {
        if p.stale {
            ui.multiply_opacity(theme::STALE_OPACITY);
        }
        for w in &res.warnings {
            ui.colored_label(theme::WARN, w.render(tr));
        }
        if res.curves.iter().all(|c| c.points.is_empty()) {
            return;
        }
        // The layout as this frame's inputs left it, so a plot edit keeps them.
        let latest = actions
            .iter()
            .rev()
            .find_map(|a| match a {
                FloodableAction::SetSettings(s) => Some(s.clone()),
                _ => None,
            })
            .unwrap_or_else(|| p.settings.clone());
        let (response, edit) = draw_plot(ui, res, &latest, state, p.current, tr);
        if let Some(bulkheads) = edit {
            let mut s = latest;
            s.options.bulkheads = bulkheads;
            actions.push(FloodableAction::SetSettings(s));
        }
        plot = Some(response);
        results(ui, res, tr);
        ui.label(egui::RichText::new(tr.s(Key::ReportFlChecked)).color(theme::TEXT_SECONDARY));
    });
    (actions, plot)
}

/// Model x and lengths to the plot's screen, and back.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlotTransform {
    /// Model x at the left and right of the plot area.
    pub x_min: f64,
    pub x_max: f64,
    pub left: f32,
    pub right: f32,
    /// The length axis: 0 at `base`, `length_top` at `top`.
    pub length_top: f64,
    pub top: f32,
    pub base: f32,
}

impl PlotTransform {
    pub fn x_to_screen(&self, x: f64) -> f32 {
        self.left + ((x - self.x_min) / (self.x_max - self.x_min)) as f32 * (self.right - self.left)
    }

    pub fn screen_to_x(&self, sx: f32) -> f64 {
        self.x_min
            + f64::from((sx - self.left) / (self.right - self.left)) * (self.x_max - self.x_min)
    }

    pub fn length_to_screen(&self, l: f64) -> f32 {
        self.base - (l / self.length_top) as f32 * (self.base - self.top)
    }

    /// Metres of model x per screen point.
    pub fn m_per_point(&self) -> f64 {
        (self.x_max - self.x_min) / f64::from(self.right - self.left)
    }
}

/// Where the plot was drawn this frame: its area, its mapping and the bulkhead under the pointer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlotResponse {
    pub rect: egui::Rect,
    pub to_screen: PlotTransform,
    pub hovered_bulkhead: Option<usize>,
}

/// A grid step of 1, 2 or 5 times a power of ten near `raw`.
fn nice_step(raw: f64) -> f64 {
    let mag = 10f64.powf(raw.max(1e-9).log10().floor());
    let r = raw / mag;
    mag * if r <= 1.0 {
        1.0
    } else if r <= 2.0 {
        2.0
    } else if r <= 5.0 {
        5.0
    } else {
        10.0
    }
}

/// An axis tick's label: as many decimals as the step needs to tell neighbours apart, no trailing zeros,
/// no "-0".
pub fn tick_label(v: f64, step: f64) -> String {
    let decimals = if step > 0.0 && step.is_finite() {
        (-(step.log10()) - 1e-9).ceil().clamp(0.0, 9.0) as usize
    } else {
        2
    };
    let s = format!("{v:.decimals$}");
    let s = if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.')
    } else {
        s.as_str()
    };
    if s == "-0" {
        "0".to_owned()
    } else {
        s.to_owned()
    }
}

/// The permissible length curve: the factor and the curve it scales (the first permeability's).
pub fn permissible_curve(res: &FloodableResult) -> Option<(f64, &FloodableCurve)> {
    let first = res.curves.first().filter(|c| !c.points.is_empty())?;
    Some((res.factor?, first))
}

/// The ticks from `lo` to `hi` at `step`, a bounded number of them.
fn ticks(lo: f64, hi: f64, step: f64) -> impl Iterator<Item = f64> {
    let first = (lo / step).ceil();
    (0..200)
        .map(move |i| (first + f64::from(i)) * step)
        .take_while(move |v| *v <= hi + 1e-9)
}

/// The top of the length axis: every curve point and every compartment fits under it.
pub fn length_top(res: &FloodableResult) -> f64 {
    let checks = res.curves.first().map_or(&[][..], |c| &c.checks[..]);
    let longest = res
        .curves
        .iter()
        .flat_map(|c| c.points.iter().map(|p| p.length))
        .chain(checks.iter().map(|c| c.length))
        .fold(0.0, f64::max)
        .max(1e-3);
    1.08 * longest
}

/// Where bulkhead `i` of `list` may go: the minimum gap from its neighbours and from the hull's ends.
/// `None` when it is outside the hull or already closer than the gap to a neighbour or an end, so it does
/// not move (it would jump on the first frame of the drag).
pub fn drag_bounds(list: &[f64], i: usize, hull_ends: (f64, f64)) -> Option<(f64, f64)> {
    let (aft, fwd) = hull_ends;
    let x = *list.get(i)?;
    if !(x > aft && x < fwd) {
        return None;
    }
    let mut lo = aft + MIN_GAP_M;
    let mut hi = fwd - MIN_GAP_M;
    if i > 0 {
        lo = lo.max(list[i - 1] + MIN_GAP_M);
    }
    if let Some(next) = list.get(i + 1) {
        hi = hi.min(next - MIN_GAP_M);
    }
    (lo <= x && x <= hi).then_some((lo, hi))
}

/// The bulkheads with one more at `x`, when it is inside the hull and the minimum gap from the others.
pub fn with_bulkhead_at(list: &[f64], x: f64, hull_ends: (f64, f64)) -> Option<(Vec<f64>, usize)> {
    let (aft, fwd) = hull_ends;
    let room = x >= aft + MIN_GAP_M
        && x <= fwd - MIN_GAP_M
        && list.iter().all(|b| (b - x).abs() >= MIN_GAP_M);
    room.then(|| {
        let mut out = list.to_vec();
        let at = insert_bulkhead(&mut out, x);
        (out, at)
    })
}

/// The legend's entries in order, each in its curve's colour: the permeabilities, the permissible curve when
/// there is one, the margin line.
fn legend_entries(res: &FloodableResult, tr: Tr) -> Vec<(String, egui::Color32)> {
    let mut out = Vec::new();
    for (i, c) in res.curves.iter().enumerate() {
        let colour = theme::FLOOD_CURVES[i % theme::FLOOD_CURVES.len()];
        let mu = format!("{:.2}", c.permeability);
        let key = if i == 0 && !c.checks.is_empty() {
            Key::FloodablePlotMuJudged
        } else {
            Key::FloodablePlotMu
        };
        out.push((tr.fmt(key, &[("mu", &mu)]), colour));
    }
    if let Some((f, first)) = permissible_curve(res) {
        out.push((
            tr.fmt(
                Key::FloodableSvgPermissible,
                &[
                    ("factor", &format!("{f:.2}")),
                    ("mu", &format!("{:.2}", first.permeability)),
                ],
            ),
            theme::FLOOD_PERMISSIBLE,
        ));
    }
    out.push((
        tr.s(Key::FloodableSvgMarginLine).to_owned(),
        theme::FLOOD_MARGIN,
    ));
    out
}

/// The plot: the curves, the permissible curve and the compartments' triangles over the hull's profile and
/// margin line, all against model x, with the bulkheads as verticals across both.
///
/// A bulkhead drags along it (one edit on release, Escape cancels), a click selects one, Ctrl+click adds one
/// and Delete removes the selected one; on a stale plot (`current` false) nothing is dragged or added, and a
/// drag under way is cancelled. Returns where it was drawn, and the new bulkheads when they changed.
fn draw_plot(
    ui: &mut egui::Ui,
    res: &FloodableResult,
    settings: &FloodableSettings,
    state: &mut FloodableViewState,
    current: bool,
    tr: Tr,
) -> (PlotResponse, Option<Vec<f64>>) {
    let width = ui.available_width().max(200.0);
    let font = egui::FontId::proportional(theme::SMALL_SIZE);
    // The legend above the curves, wrapped onto as many rows as it needs within the plot's width. Laid out
    // before the plot is sized: the plot grows by the rows past the first, so the curves keep their room.
    let galleys: Vec<_> = legend_entries(res, tr)
        .into_iter()
        .map(|(text, colour)| ui.painter().layout_no_wrap(text, font.clone(), colour))
        .collect();
    let sizes: Vec<egui::Vec2> = galleys.iter().map(|g| g.size()).collect();
    let legend_at = egui::vec2(150.0, 3.0);
    let rows = panels::legend_layout(
        egui::Pos2::ZERO,
        (width - 14.0 - legend_at.x).max(1.0),
        &sizes,
    );
    // The curves start 16 points down, or under the legend's last row.
    let legend_bottom = rows
        .iter()
        .map(|r| legend_at.y + r.bottom())
        .fold(16.0, f32::max);
    let height = (ui.available_height() * 0.62).clamp(180.0, 380.0) + (legend_bottom - 16.0);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
    // A fixed id, so the drag survives the plot moving or resizing under it.
    let response = ui.interact(
        rect,
        egui::Id::unique("floodable_plot"),
        egui::Sense::click_and_drag(),
    );
    let painter = ui.painter_at(rect);
    let legend: Vec<egui::Shape> = galleys
        .into_iter()
        .zip(rows)
        .map(|(g, r)| {
            egui::Shape::galley(
                rect.left_top() + legend_at + r.min.to_vec2(),
                g,
                theme::PLOT_TEXT,
            )
        })
        .collect();
    let plot = egui::Rect::from_min_max(
        egui::pos2(rect.left() + 52.0, rect.top() + legend_bottom + 6.0),
        rect.max - egui::vec2(14.0, 30.0),
    );
    // The upper band holds the curves; the lower fifth the hull's profile and the margin line.
    let profile_h = (plot.height() * 0.2).max(30.0);
    let base = plot.bottom() - profile_h - 8.0;
    let span = (res.hull_x_fwd - res.hull_x_aft).max(1e-6);
    let pad = 0.02 * span;
    let length_top = match &state.drag {
        Some(d) if d.length_top > 0.0 => d.length_top,
        _ => length_top(res),
    };
    let t = PlotTransform {
        x_min: res.hull_x_aft - pad,
        x_max: res.hull_x_fwd + pad,
        left: plot.left(),
        right: plot.right(),
        length_top,
        top: plot.top(),
        base,
    };

    // Grid and axes.
    let grid = egui::Stroke::new(1.0, theme::PLOT_GRID);
    let x_step = nice_step(span / 10.0);
    for x in ticks(t.x_min, t.x_max, x_step) {
        let sx = t.x_to_screen(x);
        painter.line_segment(
            [egui::pos2(sx, plot.top()), egui::pos2(sx, plot.bottom())],
            grid,
        );
        painter.text(
            egui::pos2(sx, plot.bottom() + 3.0),
            egui::Align2::CENTER_TOP,
            tick_label(x, x_step),
            font.clone(),
            theme::PLOT_TEXT,
        );
    }
    let l_step = nice_step(length_top / 5.0);
    for l in ticks(0.0, length_top, l_step) {
        let sy = t.length_to_screen(l);
        painter.line_segment(
            [egui::pos2(plot.left(), sy), egui::pos2(plot.right(), sy)],
            grid,
        );
        painter.text(
            egui::pos2(plot.left() - 4.0, sy),
            egui::Align2::RIGHT_CENTER,
            tick_label(l, l_step),
            font.clone(),
            theme::PLOT_TEXT,
        );
    }
    let axis = egui::Stroke::new(1.0, theme::PLOT_AXIS);
    painter.line_segment(
        [
            egui::pos2(plot.left(), base),
            egui::pos2(plot.right(), base),
        ],
        axis,
    );
    painter.line_segment(
        [
            egui::pos2(plot.left(), plot.top()),
            egui::pos2(plot.left(), base),
        ],
        axis,
    );
    painter.text(
        egui::pos2(plot.right(), plot.bottom() + 15.0),
        egui::Align2::RIGHT_TOP,
        tr.s(Key::FloodablePlotXAxis),
        font.clone(),
        theme::PLOT_TEXT,
    );
    painter.text(
        egui::pos2(rect.left() + 4.0, rect.top() + 3.0),
        egui::Align2::LEFT_TOP,
        tr.s(Key::FloodableSvgLengthAxis),
        font.clone(),
        theme::PLOT_TEXT,
    );

    // The profile band: hull and margin line, z scaled to fit.
    let margin = floodable::margin_profile(&res.margin_line);
    let zs = res.profile.iter().flatten().chain(&margin).map(|p| p[1]);
    let (z_lo, z_hi) = zs.fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), z| {
        (lo.min(z), hi.max(z))
    });
    if z_lo < z_hi {
        let band_top = base + 8.0;
        let band_bottom = plot.bottom();
        let sz =
            |z: f64| band_bottom - ((z - z_lo) / (z_hi - z_lo)) as f32 * (band_bottom - band_top);
        let to = |p: &[f64; 2]| egui::pos2(t.x_to_screen(p[0]), sz(p[1]));
        for line in &res.profile {
            let pts: Vec<egui::Pos2> = line.iter().map(to).collect();
            painter.add(egui::Shape::line(
                pts,
                egui::Stroke::new(1.0, theme::FLOOD_PROFILE),
            ));
        }
        let pts: Vec<egui::Pos2> = margin.iter().map(to).collect();
        painter.add(egui::Shape::dashed_line(
            &pts,
            egui::Stroke::new(1.0, theme::FLOOD_MARGIN),
            5.0,
            3.0,
        ));
    }

    // The compartments' triangles, under the curves.
    if let Some(curve) = res.curves.first() {
        for k in &curve.checks {
            let fill = match k.passed {
                Some(true) => theme::FLOOD_WITHIN_FILL,
                Some(false) => theme::FLOOD_OVER_FILL,
                None => theme::FLOOD_NOT_JUDGED_FILL,
            };
            let edge = match k.passed {
                Some(true) => theme::OK,
                Some(false) => theme::FAIL,
                None => theme::WARN,
            };
            let pts = vec![
                egui::pos2(t.x_to_screen(k.x_aft), base),
                egui::pos2(
                    t.x_to_screen(0.5 * (k.x_aft + k.x_fwd)),
                    t.length_to_screen(k.length),
                ),
                egui::pos2(t.x_to_screen(k.x_fwd), base),
            ];
            painter.add(egui::Shape::convex_polygon(
                pts,
                fill,
                egui::Stroke::new(1.0, edge.gamma_multiply(0.7)),
            ));
        }
    }

    // The curves, the permissible curve and the legend.
    let to_curve = |x: f64, l: f64| egui::pos2(t.x_to_screen(x), t.length_to_screen(l));
    painter.extend(legend);
    for (i, c) in res.curves.iter().enumerate() {
        let colour = theme::FLOOD_CURVES[i % theme::FLOOD_CURVES.len()];
        let pts: Vec<egui::Pos2> = c
            .points
            .iter()
            .map(|p| to_curve(p.x_mid, p.length))
            .collect();
        painter.add(egui::Shape::line(pts, egui::Stroke::new(1.6, colour)));
    }
    if let Some((f, first)) = permissible_curve(res) {
        let pts: Vec<egui::Pos2> = first
            .points
            .iter()
            .map(|p| to_curve(p.x_mid, f * p.length))
            .collect();
        painter.add(egui::Shape::dashed_line(
            &pts,
            egui::Stroke::new(1.2, theme::FLOOD_PERMISSIBLE),
            6.0,
            4.0,
        ));
    }

    // The bulkheads, across both bands: the saved ones, or a drag's preview.
    let hull_ends = (res.hull_x_aft, res.hull_x_fwd);
    let saved = &settings.options.bulkheads;
    let near = |list: &[f64], sx: f32| {
        list.iter()
            .enumerate()
            .filter(|(_, &x)| x > res.hull_x_aft && x < res.hull_x_fwd)
            .map(|(i, &x)| (i, (t.x_to_screen(x) - sx).abs()))
            .filter(|(_, d)| *d <= BULKHEAD_GRAB_POINTS)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(i, _)| i)
    };
    let mut edit = None;
    // A stale plot may show a hull that has since moved: it selects, but places nothing.
    if response.drag_started() {
        let origin = ui.input(|i| i.pointer.press_origin());
        if let Some(i) = origin.and_then(|o| near(saved, o.x)) {
            state.selected = Some(i);
            if current && drag_bounds(saved, i, hull_ends).is_some() {
                state.drag = Some(BulkheadDrag {
                    index: i,
                    preview: saved.clone(),
                    length_top,
                });
            }
        }
    }
    // Escape cancels a drag; so does the plot going stale under it (the hull moved, so its bounds are old).
    if state.drag.is_some() && (!current || ui.input(|i| i.key_pressed(egui::Key::Escape))) {
        state.drag = None;
    }
    if let Some(d) = state.drag.as_mut() {
        if let (Some(p), Some((lo, hi))) = (
            response.interact_pointer_pos(),
            drag_bounds(saved, d.index, hull_ends),
        ) {
            d.preview[d.index] = t.screen_to_x(p.x).clamp(lo, hi);
        }
        if response.drag_stopped() {
            if d.preview != *saved {
                edit = Some(d.preview.clone());
            }
            state.drag = None;
        } else if !response.dragged() {
            // The drag ended without a release here (egui dropped it): nothing is written.
            state.drag = None;
        }
    }
    if response.clicked() {
        let p = response.interact_pointer_pos();
        let ctrl = ui.input(|i| i.modifiers.command || i.modifiers.ctrl);
        match p.and_then(|p| near(saved, p.x)) {
            Some(i) => state.selected = Some(i),
            None if ctrl && current => {
                let added = p
                    .filter(|p| plot.contains(*p))
                    .and_then(|p| with_bulkhead_at(saved, t.screen_to_x(p.x), hull_ends));
                if let Some((list, at)) = added {
                    state.selected = Some(at);
                    edit = Some(list);
                }
            }
            None => state.selected = None,
        }
    }
    // Delete removes the selected bulkhead with the pointer over the plot (as the Heel view's keys need the
    // pointer over its drawings), unless a field has the keyboard or a drag holds a bulkhead.
    let over_plot = ui
        .ctx()
        .pointer_hover_pos()
        .is_some_and(|p| rect.contains(p));
    if let Some(i) = state.selected.filter(|&i| i < saved.len()) {
        let delete = over_plot
            && state.drag.is_none()
            && !ui.ctx().egui_wants_keyboard_input()
            && ui.input_mut(|inp| {
                inp.consume_key(egui::Modifiers::NONE, egui::Key::Delete)
                    || inp.consume_key(egui::Modifiers::NONE, egui::Key::Backspace)
            });
        if delete && edit.is_none() {
            let mut list = saved.clone();
            list.remove(i);
            state.selected = None;
            edit = Some(list);
        }
    }
    let bulkheads = state.drag.as_ref().map_or(saved, |d| &d.preview);
    let pointer = response.hover_pos();
    let hovered_bulkhead = if state.drag.is_some() {
        None
    } else {
        pointer.and_then(|p| near(saved, p.x))
    };
    if (current && hovered_bulkhead.is_some()) || state.drag.is_some() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
    }
    for (i, &x) in bulkheads.iter().enumerate() {
        if !(x > res.hull_x_aft && x < res.hull_x_fwd) {
            continue;
        }
        let active = state.selected == Some(i)
            || state.drag.as_ref().is_some_and(|d| d.index == i)
            || hovered_bulkhead == Some(i);
        let (colour, width) = if active {
            (theme::FLOOD_BULKHEAD_ACTIVE, 2.0)
        } else {
            (theme::FLOOD_BULKHEAD, 1.2)
        };
        let sx = t.x_to_screen(x);
        painter.line_segment(
            [egui::pos2(sx, plot.top()), egui::pos2(sx, plot.bottom())],
            egui::Stroke::new(width, colour),
        );
    }

    // A curve's value under the pointer.
    if let Some(p) = pointer.filter(|p| plot.contains(*p) && hovered_bulkhead.is_none()) {
        let x = t.screen_to_x(p.x);
        let near = res.curves.iter().filter_map(|c| {
            let l = floodable::floodable_at(c, x)?;
            let d = (t.length_to_screen(l) - p.y).abs();
            (d <= 6.0).then_some((c.permeability, l, d))
        });
        if let Some((mu, l, _)) = near.min_by(|a, b| a.2.total_cmp(&b.2)) {
            painter.text(
                p + egui::vec2(10.0, -14.0),
                egui::Align2::LEFT_BOTTOM,
                tr.fmt(
                    Key::FloodablePlotHover,
                    &[
                        ("x", &format!("{x:.2}")),
                        ("length", &format!("{l:.2}")),
                        ("mu", &format!("{mu:.2}")),
                    ],
                ),
                font.clone(),
                theme::TEXT_PRIMARY,
            );
        }
    }

    (
        PlotResponse {
            rect,
            to_screen: t,
            hovered_bulkhead,
        },
        edit,
    )
}

/// How near (points) the pointer must be to a bulkhead's line to take hold of it.
pub const BULKHEAD_GRAB_POINTS: f32 = 6.0;

/// The smallest gap the view leaves between two bulkheads, or a bulkhead and a hull end (m).
pub const MIN_GAP_M: f64 = 0.01;

/// Permeabilities as the field shows them: two decimals, or every digit a saved value has beyond them, so
/// editing the text never rounds a value the user did not touch.
fn permeabilities_text(mus: &[f64]) -> String {
    mus.iter()
        .map(|&m| {
            let two = format!("{m:.2}");
            if two.parse::<f64>() == Ok(m) {
                two
            } else {
                m.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// The typed permeabilities, or why they cannot be used.
fn parse_permeabilities(text: &str, tr: Tr) -> Result<Vec<f64>, String> {
    let mut out = Vec::new();
    for part in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let mu: f64 = part
            .parse()
            .map_err(|_| tr.fmt(Key::FloodableViewPermNotNumber, &[("value", part)]))?;
        if !(mu > 0.0 && mu <= 1.0) {
            return Err(tr.fmt(Key::FloodableViewPermOutside, &[("value", part)]));
        }
        out.push(mu);
    }
    if out.is_empty() {
        return Err(tr.s(Key::FloodableViewPermNone).to_owned());
    }
    Ok(out)
}

/// The loading, permeabilities, margin line and factor. Returns whether `settings` was edited.
fn inputs(
    ui: &mut egui::Ui,
    state: &mut FloodableViewState,
    settings: &mut FloodableSettings,
    conditions: &[String],
    tr: Tr,
) -> bool {
    // The text follows the layout when it changes from outside (undo, another project).
    if state.permeabilities_seen != settings.options.permeabilities {
        state.permeabilities_text = permeabilities_text(&settings.options.permeabilities);
        state.permeabilities_seen = settings.options.permeabilities.clone();
        state.permeabilities_error = None;
    }
    let mut edited = false;
    ui.horizontal_wrapped(|ui| {
        ui.label(tr.s(Key::FloodableViewLoading));
        let design = tr.s(Key::FloodableViewDesignDraft);
        let selected = settings
            .condition
            .clone()
            .unwrap_or_else(|| design.to_owned());
        egui::ComboBox::from_id_salt("floodable_loading")
            .selected_text(selected)
            .show_ui(ui, |ui| {
                let mut pick = |ui: &mut egui::Ui, value: Option<String>, label: &str| {
                    if ui
                        .selectable_label(settings.condition == value, label)
                        .clicked()
                        && settings.condition != value
                    {
                        settings.condition = value;
                        edited = true;
                    }
                };
                pick(ui, None, design);
                for name in conditions {
                    pick(ui, Some(name.clone()), name);
                }
            });
        ui.separator();
        ui.label(tr.s(Key::FloodableViewPermeabilities))
            .on_hover_text(tr.s(Key::FloodableViewPermeabilitiesTip));
        let field = ui.add(
            egui::TextEdit::singleline(&mut state.permeabilities_text)
                .id_salt("floodable_permeabilities")
                .desired_width(140.0),
        );
        if field.changed() {
            match parse_permeabilities(&state.permeabilities_text, tr) {
                Ok(mus) => {
                    state.permeabilities_error = None;
                    if mus != settings.options.permeabilities {
                        state.permeabilities_seen = mus.clone();
                        settings.options.permeabilities = mus;
                        edited = true;
                    }
                }
                Err(e) => state.permeabilities_error = Some(e),
            }
        }
        ui.separator();
        ui.label(tr.s(Key::FloodableSvgMarginLine))
            .on_hover_text(tr.s(Key::FloodableViewMarginTip));
        edited |= ui
            .add(
                theme::num(&mut settings.options.margin_m)
                    .range(0.0..=2.0)
                    .speed(0.001)
                    .fixed_decimals(3)
                    .suffix(" m")
                    .clamp_existing_to_range(false),
            )
            .changed();
        ui.separator();
        let mut has_factor = settings.options.factor.is_some();
        if ui
            .checkbox(&mut has_factor, tr.s(Key::FloodableViewFactor))
            .on_hover_text(tr.s(Key::FloodableViewFactorTip))
            .changed()
        {
            settings.options.factor = has_factor.then_some(1.0);
            edited = true;
        }
        if let Some(f) = settings.options.factor.as_mut() {
            edited |= ui
                .add(
                    theme::num(f)
                        .range(0.01..=1.0)
                        .speed(0.01)
                        .fixed_decimals(2)
                        .clamp_existing_to_range(false),
                )
                .changed();
        }
    });
    if let Some(e) = &state.permeabilities_error {
        ui.colored_label(theme::FAIL, e);
    }
    edited
}

/// Where a new bulkhead goes: the middle of the longest compartment inside the hull, when it leaves the
/// minimum gap on both sides.
pub fn new_bulkhead(bulkheads: &[f64], hull_ends: (f64, f64)) -> Option<f64> {
    let (aft, fwd) = hull_ends;
    let mut bounds = vec![aft];
    bounds.extend(bulkheads.iter().copied().filter(|&x| x > aft && x < fwd));
    bounds.push(fwd);
    let (a, b) = bounds
        .windows(2)
        .map(|w| (w[0], w[1]))
        .max_by(|p, q| (p.1 - p.0).total_cmp(&(q.1 - q.0)))?;
    (b - a > 2.0 * MIN_GAP_M).then_some(0.5 * (a + b))
}

/// Insert `x` in order.
pub fn insert_bulkhead(bulkheads: &mut Vec<f64>, x: f64) -> usize {
    let at = bulkheads.partition_point(|&b| b < x);
    bulkheads.insert(at, x);
    at
}

/// The bulkheads, each a position you can drag or type, ×, and + Add. A typed position stays between its
/// neighbours, the minimum gap away. Returns whether `settings` was edited.
fn bulkhead_list(
    ui: &mut egui::Ui,
    state: &mut FloodableViewState,
    settings: &mut FloodableSettings,
    hull_ends: Option<(f64, f64)>,
    tr: Tr,
) -> bool {
    let mut edited = false;
    let list = &mut settings.options.bulkheads;
    ui.horizontal_wrapped(|ui| {
        ui.label(tr.s(Key::FloodableViewBulkheads))
            .on_hover_text(tr.s(Key::FloodableViewBulkheadsTip));
        let mut remove = None;
        for i in 0..list.len() {
            let mut x = list[i];
            let selected = state.selected == Some(i);
            let r = ui.add(
                theme::num(&mut x)
                    .speed(0.01)
                    .fixed_decimals(3)
                    .suffix(" m")
                    .clamp_existing_to_range(false),
            );
            if selected {
                ui.painter().rect_stroke(
                    r.rect.expand(1.0),
                    3.0,
                    egui::Stroke::new(1.0, theme::FLOOD_BULKHEAD_ACTIVE),
                    egui::StrokeKind::Outside,
                );
            }
            if r.gained_focus() || r.drag_started() || r.clicked() {
                state.selected = Some(i);
            }
            if r.changed() && x.is_finite() {
                let lo = if i > 0 {
                    list[i - 1] + MIN_GAP_M
                } else {
                    f64::NEG_INFINITY
                };
                let hi = list.get(i + 1).map_or(f64::INFINITY, |n| n - MIN_GAP_M);
                // Saved bulkheads closer than the gap cannot move without passing a neighbour.
                if lo <= hi {
                    let x = x.clamp(lo, hi);
                    if x != list[i] {
                        list[i] = x;
                        edited = true;
                    }
                }
            }
            if ui
                .small_button("×")
                .on_hover_text(tr.s(Key::FloodableViewRemoveBulkheadTip))
                .clicked()
            {
                remove = Some(i);
            }
        }
        if let Some(i) = remove {
            list.remove(i);
            state.selected = match state.selected {
                Some(s) if s == i => None,
                Some(s) if s > i => Some(s - 1),
                other => other,
            };
            edited = true;
        }
        let at = hull_ends.and_then(|ends| new_bulkhead(list, ends));
        if ui
            .add_enabled(at.is_some(), egui::Button::new(tr.s(Key::FloodableViewAdd)))
            .on_hover_text(tr.s(Key::FloodableViewAddTip))
            .clicked()
        {
            if let Some(x) = at {
                state.selected = Some(insert_bulkhead(list, x));
                edited = true;
            }
        }
    });
    edited
}

/// The compartments table under the plot, or a line saying there are no bulkheads.
fn results(ui: &mut egui::Ui, res: &FloodableResult, tr: Tr) {
    let Some(curve) = res.curves.first() else {
        return;
    };
    if curve.checks.is_empty() {
        ui.label(
            egui::RichText::new(tr.s(Key::FloodableViewNoBulkheads)).color(theme::TEXT_SECONDARY),
        );
        return;
    }
    ui.label(
        egui::RichText::new(tr.fmt(
            Key::FloodableViewCaption,
            &[
                ("mu", &format!("{:.2}", curve.permeability)),
                ("factor", &format!("{:.2}", res.factor.unwrap_or(1.0))),
            ],
        ))
        .color(theme::TEXT_SECONDARY),
    );
    let t = table(res, tr);
    egui::ScrollArea::vertical()
        .id_salt("floodable_table")
        .show(ui, |ui| {
            panels::eng_table_tr(ui, &t.eng_columns(), &t.rows, tr);
        });
}

/// The compartments of the judged permeability (the first) as the view's table: aft and forward ends,
/// length, floodable and permissible length at the centre, and the verdict in words.
pub fn table(res: &FloodableResult, tr: Tr) -> ViewTable {
    let number = |key: Key| TableColumn {
        title: tr.s(key).to_owned(),
        unit: "m".to_owned(),
        kind: ColumnKind::Number,
    };
    let columns = vec![
        number(Key::FloodableColAft),
        number(Key::FloodableColFwd),
        number(Key::FloodableColLength),
        number(Key::FloodableColFloodable),
        number(Key::FloodableColPermissible),
        TableColumn {
            title: tr.s(Key::FloodableColVerdict).to_owned(),
            unit: String::new(),
            kind: ColumnKind::Text,
        },
    ];
    let m = |v: f64| EngCell::Text(format!("{v:.3}"));
    let opt = |v: Option<f64>| {
        EngCell::Text(v.map_or_else(|| NO_VALUE.to_owned(), |v| format!("{v:.3}")))
    };
    let rows = res
        .curves
        .first()
        .map(|c| {
            c.checks
                .iter()
                .map(|k| {
                    let verdict = floodable::verdict(k).render(tr);
                    vec![
                        m(k.x_aft),
                        m(k.x_fwd),
                        m(k.length),
                        opt(k.floodable),
                        opt(k.permissible),
                        if k.passed.is_some() {
                            EngCell::Text(verdict)
                        } else {
                            EngCell::Muted(verdict)
                        },
                    ]
                })
                .collect()
        })
        .unwrap_or_default();
    ViewTable { columns, rows }
}

/// The table as CSV, for Copy CSV.
pub fn to_csv(res: &FloodableResult, tr: Tr) -> String {
    crate::analysis_views::to_csv_tr(&table(res, tr), tr)
}
