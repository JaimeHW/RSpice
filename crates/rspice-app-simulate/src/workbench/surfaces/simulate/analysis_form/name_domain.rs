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
        DesignNameKind::Resistor => PickKind::Resistor,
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
        DesignNameKind::Resistor => "resistors",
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
    super::refusal_line(ui, reason);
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

/// The row that picks which RF ports placed on the schematic a run reports:
/// their numbers, in the order the run reports them, offered with each
/// port's reference and impedance. The empty well reports every placed port.
pub(super) fn placed_port_row(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    placed: &[crate::simulation::placed_sources::PlacedRfPort],
) -> Response {
    let mut ports = placed.iter().collect::<Vec<_>>();
    ports.sort_by_key(|port| port.port_number);
    ports.dedup_by_key(|port| port.port_number);
    let offered = ports
        .iter()
        .map(|port| port.port_number.to_string())
        .collect::<Vec<_>>();
    let notes = ports
        .iter()
        .map(|port| format!("{} \u{b7} {}", port.reference, port.summary()))
        .collect::<Vec<_>>();
    let stale = unplaced_ports(value, &offered);
    let response = field_cell(
        ui,
        label,
        Some("Port numbers, in the order the run reports them"),
        |ui| {
            let width = ui.available_width();
            name_field(
                ui,
                label,
                value,
                &NameFieldSpec {
                    offered: &offered,
                    list: true,
                    stale: stale.as_deref(),
                    pick: None,
                    repeat: false,
                    empty: "The schematic places no RF ports",
                    notes: &notes,
                    placeholder: Some("Every placed port"),
                },
                width,
            )
        },
    );
    if let Some(reason) = &stale {
        stale_line(ui, reason);
    }
    response
}

/// What a list of port numbers names that the schematic does not place, as
/// the run would refuse it: no port at all, a word that is not a number, a
/// number no placed port carries, or a port listed twice.
fn unplaced_ports(value: &str, placed: &[String]) -> Option<String> {
    if placed.is_empty() {
        return Some("The schematic places no RF ports".to_owned());
    }
    let listed = value
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|token| !token.is_empty())
        .collect::<Vec<_>>();
    if let Some(word) = listed
        .iter()
        .find(|token| token.parse::<u32>().map_or(true, |number| number == 0))
    {
        return Some(format!("{word} is not a port number"));
    }
    let missing = listed
        .iter()
        .filter(|token| !placed.iter().any(|number| number == *token))
        .copied()
        .collect::<Vec<_>>();
    match missing.as_slice() {
        [] => {}
        [one] => return Some(format!("The schematic places no port {one}")),
        [rest @ .., last] => {
            return Some(format!(
                "The schematic places no ports {} and {last}",
                rest.join(", ")
            ));
        }
    }
    listed
        .iter()
        .enumerate()
        .find(|(at, token)| listed[..*at].contains(token))
        .map(|(_, token)| format!("Port {token} is listed twice"))
}

/// The design's periodic sources as its circuit lists them.
#[derive(Debug, Clone, Copy, Default)]
pub(in crate::workbench::surfaces::simulate) struct CircuitSources<'a> {
    /// The list last read.
    pub names: &'a [String],
    /// The design moved on since, or nothing has listed it yet, and it is
    /// being read.
    pub reading: bool,
}

/// The row that names the periodic sources a form modulates or tones on: a
/// list of names from the design's periodic sources.
pub(super) fn named_periodic_source_row(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    sources: CircuitSources<'_>,
    stale: Option<String>,
) -> Response {
    offered_name_row(
        ui,
        label,
        sources.reading.then_some("reading the design\u{2026}"),
        value,
        NameRow {
            offered: sources.names,
            list: true,
            stale,
            pick: Some(PickKind::Source),
            repeat: true,
            empty: if sources.reading {
                "The design is being read".to_owned()
            } else {
                "The design has no periodic sources".to_owned()
            },
            notes: &[],
        },
        true,
    )
}
