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
