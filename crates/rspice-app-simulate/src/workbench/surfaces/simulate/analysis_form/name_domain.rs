//! The rows that name something in the design: a net, a probe expression, a
//! source, a part or a loop probe, each typed or picked from every name of
//! its kind the design holds, or picked on the schematic.

use super::*;
use crate::workbench::app_state::design_names::DesignNames;
use crate::workbench::surfaces::simulate::name_field::{NameFieldSpec, name_field};
use rspice_app_workbench::workbench::state::schematic_pick::PickKind;
use rspice_simulation_contract::design_names::DesignNameKind;

static NO_NAMES: DesignNames = DesignNames::empty();

/// The two controls of a row that holds a selector and a well side by side.
const NOISE_SWEEP_CONTROL_COUNT: usize = 2;

pub(super) fn noise_sweep_control_widths(available_width: f32) -> (f32, f32) {
    let content_width =
        (available_width - ENVELOPE_INLINE_CONTROL_GAP).max(NOISE_SWEEP_CONTROL_COUNT as f32);
    let selector_width = content_width * 0.44;
    (selector_width, content_width - selector_width)
}

/// What the design offers the form's name rows: its names by kind, and the
/// test's design variables, which a DC sweep may step.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FormNames<'a> {
    pub names: &'a DesignNames,
    pub variables: &'a [String],
}

impl Default for FormNames<'_> {
    fn default() -> Self {
        Self {
            names: &NO_NAMES,
            variables: &[],
        }
    }
}

impl FormNames<'_> {
    /// The stale reason of `value` in a field of `kind`.
    pub(super) fn stale(&self, kind: DesignNameKind, list: bool, value: &str) -> Option<String> {
        self.names.stale(kind, list, value, self.variables)
    }
}

/// What a pick on the schematic names for a field of `kind`.
pub(crate) const fn pick_kind(kind: DesignNameKind) -> PickKind {
    match kind {
        DesignNameKind::Net => PickKind::Net,
        DesignNameKind::Signal => PickKind::Signal,
        DesignNameKind::Source | DesignNameKind::Swept => PickKind::Source,
        DesignNameKind::Instance => PickKind::Instance,
        DesignNameKind::Probe => PickKind::Probe,
    }
}

/// What the list says when the design holds nothing of `kind`.
fn nothing_of(kind: DesignNameKind, names: &DesignNames) -> String {
    if let Some(reason) = names.unavailable_reason() {
        return format!("The design's names are unavailable: {reason}");
    }
    let what = match kind {
        DesignNameKind::Net | DesignNameKind::Signal => "nets",
        DesignNameKind::Source | DesignNameKind::Swept => "sources",
        DesignNameKind::Instance => "parts",
        DesignNameKind::Probe => "loop probes",
    };
    format!("The design has no {what}")
}

/// A field naming something of `kind` in the design, typed or picked, and
/// under it what the design does not hold of what it names.
pub(super) fn design_name_row(
    ui: &mut Ui,
    label: &str,
    kind: DesignNameKind,
    list: bool,
    value: &mut String,
    names: FormNames<'_>,
) -> Response {
    hinted_design_name_row(ui, label, None, kind, list, value, names)
}

/// [`design_name_row`] with the spellings the field takes on its label row.
pub(super) fn hinted_design_name_row(
    ui: &mut Ui,
    label: &str,
    hint: Option<&str>,
    kind: DesignNameKind,
    list: bool,
    value: &mut String,
    names: FormNames<'_>,
) -> Response {
    offered_name_row(
        ui,
        label,
        hint,
        value,
        NameRow {
            offered: names.names.offered(kind),
            list,
            stale: names.stale(kind, list, value),
            pick: Some(pick_kind(kind)),
            repeat: false,
            empty: nothing_of(kind, names.names),
            notes: &[],
        },
        true,
    )
}

/// [`design_name_row`] whose empty well says, faint, what the engine takes
/// where it names nothing; its hover says what the field is.
pub(super) fn defaulted_design_name_row(
    ui: &mut Ui,
    label: &str,
    helper: &str,
    placeholder: &str,
    kind: DesignNameKind,
    value: &mut String,
    names: FormNames<'_>,
) -> Response {
    let stale = names.stale(kind, false, value);
    let empty = nothing_of(kind, names.names);
    let response = field_cell(ui, label, Some(helper), |ui| {
        let width = ui.available_width();
        name_field(
            ui,
            label,
            value,
            &NameFieldSpec {
                offered: names.names.offered(kind),
                list: false,
                stale: stale.as_deref(),
                pick: Some(pick_kind(kind)),
                repeat: false,
                empty: &empty,
                notes: &[],
                placeholder: Some(placeholder),
            },
            width,
        )
    });
    if let Some(reason) = &stale {
        stale_line(ui, reason);
    }
    response
}

/// [`design_name_row`], offered or withheld by the mode that reads it.
pub(super) fn design_name_row_enabled(
    ui: &mut Ui,
    label: &str,
    kind: DesignNameKind,
    value: &mut String,
    names: FormNames<'_>,
    enabled: bool,
) -> Response {
    offered_name_row(
        ui,
        label,
        None,
        value,
        NameRow {
            offered: names.names.offered(kind),
            list: false,
            stale: enabled.then(|| names.stale(kind, false, value)).flatten(),
            pick: Some(pick_kind(kind)),
            repeat: false,
            empty: nothing_of(kind, names.names),
            notes: &[],
        },
        enabled,
    )
}

/// One name row as its caller resolved it.
pub(super) struct NameRow<'a> {
    pub offered: &'a [String],
    pub list: bool,
    pub stale: Option<String>,
    pub pick: Option<PickKind>,
    /// The list is a set of names, gathered by a pick that keeps taking
    /// clicks.
    pub repeat: bool,
    pub empty: String,
    /// What each offered name's row in the list says at its right: one per
    /// name, or none.
    pub notes: &'a [String],
}

/// The field, a name's well wide, and the line under it that says what the
/// design does not hold.
pub(super) fn offered_name_row(
    ui: &mut Ui,
    label: &str,
    hint: Option<&str>,
    value: &mut String,
    row: NameRow<'_>,
    enabled: bool,
) -> Response {
    let response = field_cell(ui, label, hint, |ui| {
        name_row_control(ui, label, value, &row, enabled)
    });
    if let Some(reason) = &row.stale {
        stale_line(ui, reason);
    }
    response
}

/// The field of a name row, as wide as its cell.
pub(super) fn name_row_control(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    row: &NameRow<'_>,
    enabled: bool,
) -> Response {
    let width = ui.available_width();
    ui.add_enabled_ui(enabled, |ui| {
        name_field(
            ui,
            label,
            value,
            &NameFieldSpec {
                offered: row.offered,
                list: row.list,
                stale: row.stale.as_deref(),
                pick: row.pick,
                repeat: row.repeat,
                empty: &row.empty,
                notes: row.notes,
                placeholder: None,
            },
            width,
        )
    })
    .inner
}

/// What the design does not hold, under the field that names it: the error
/// mark, then the sentence, in the field's column.
pub(super) fn stale_line(ui: &mut Ui, reason: &str) {
    property_row_control(ui, "", |ui| {
        let t = Tokens::get(ui.ctx());
        let side = rspice_ui_kit::widgets::PROBLEM_MARK_SIDE;
        let (rect, response) = ui.allocate_exact_size(
            vec2(ui.available_width(), ui.available_height()),
            egui::Sense::hover(),
        );
        let announced = rspice_ui_kit::widgets::Problem::Failure.announce(reason);
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), &announced)
        });
        rspice_ui_kit::widgets::paint_problem_mark(
            ui.painter(),
            Rect::from_center_size(
                egui::pos2(rect.left() + side * 0.5, rect.center().y),
                vec2(side, side),
            ),
            rspice_ui_kit::widgets::Problem::Failure,
        );
        let font = theme::sans(tokens::FS_0, FontWeight::Regular);
        let left = rect.left() + rspice_ui_kit::widgets::PROBLEM_MARK_ADVANCE;
        let shown =
            rspice_ui_kit::panels::elide_text(ui, reason, &font, (rect.right() - left).max(0.0));
        ui.painter().text(
            egui::pos2(left, rect.center().y),
            egui::Align2::LEFT_CENTER,
            shown,
            font,
            t.color.text_dim,
        );
    });
}

/// A row that names a set of the design's names of `kind`, separated by
/// commas, which a pick on the schematic gathers one click at a time.
pub(super) fn design_name_set_row(
    ui: &mut Ui,
    label: &str,
    kind: DesignNameKind,
    value: &mut String,
    names: FormNames<'_>,
) -> Response {
    offered_name_row(
        ui,
        label,
        None,
        value,
        NameRow {
            offered: names.names.offered(kind),
            list: true,
            stale: names.stale(kind, true, value),
            pick: Some(pick_kind(kind)),
            repeat: true,
            empty: nothing_of(kind, names.names),
            notes: &[],
        },
        true,
    )
}

/// The row that names the periodic sources a form modulates or tones on: a
/// list of names from the design's periodic sources.
pub(super) fn named_periodic_source_row(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    circuit_sources: &[String],
    stale: Option<String>,
) -> Response {
    offered_name_row(
        ui,
        label,
        None,
        value,
        NameRow {
            offered: circuit_sources,
            list: true,
            stale,
            pick: Some(PickKind::Source),
            repeat: true,
            empty: "The design has no periodic sources".to_owned(),
            notes: &[],
        },
        true,
    )
}
