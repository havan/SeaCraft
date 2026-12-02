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
use seacraft_core::floodable::{self, FloodableResult, FloodableSettings};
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

/// Draw the view. Returns every action the user took this frame, in order.
pub fn show(
    ui: &mut egui::Ui,
    state: &mut FloodableViewState,
    p: FloodablePanel<'_>,
    tr: Tr,
) -> Vec<FloodableAction> {
    let mut actions = Vec::new();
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
        if ui
            .add_enabled(
                p.current,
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
        if ui
            .add_enabled(has_table, egui::Button::new(tr.s(Key::AnalysisBtnCopyCsv)))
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
            let (text, colour) = if p.busy || state.auto_recalculate {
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
        return actions;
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
        results(ui, res, tr);
    });
    actions
}

/// The smallest gap the view leaves between two bulkheads, or a bulkhead and a hull end (m).
pub const MIN_GAP_M: f64 = 0.01;

/// Permeabilities as the field shows them.
fn permeabilities_text(mus: &[f64]) -> String {
    mus.iter()
        .map(|m| format!("{m:.2}"))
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
