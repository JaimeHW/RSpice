//! The loop-stability forms' probe field.
//!
//! Loop-gain extraction is defined at one element: a 0 V source standing in
//! the feedback path, which the engine looks up by name in the circuit's
//! voltage-source table. For most of this studio's life the field that named
//! it was free text, so the one input the analysis cannot do without was also
//! the one input nothing checked. A name that matched no element produced a
//! run that failed in the solver, naming a source the schematic had never
//! heard of.
//!
//! The field therefore offers the loop probes the drawing actually holds,
//! picked from the list or on the schematic, and records which of the two
//! kinds of answer it was given. A chosen probe is a reference to an object
//! that can be deleted, and a plan still pointing at a deleted one is refused
//! by name. A typed name is a claim about a deck this application did not
//! draw: the field marks it when the design does not hold it, and keeps it,
//! because hand-written decks are a real workflow and the engine is the one
//! entitled to refuse it.
//!
//! Both loop-stability analyses use it. PSTB breaks the same loop at the same
//! element — a 0 V source in the feedback path, looked up by name — and its
//! field stayed free text long after STB's stopped being one, so two forms
//! answered the same question two different ways. The row takes the name and
//! the reference rather than a dialog state, which is what lets one widget
//! serve two drafts without either growing a copy of the other's fields.

use egui::Ui;

use crate::simulation::dialog::StbProbeReference;
use rspice_app_workbench::workbench::state::schematic_pick::PickKind;
use rspice_simulation_contract::design_names::DesignNameKind;

use super::{FormNames, NameRow, name_row_control, stale_line, stated_field};

/// What the field says about where its name came from, beside the label.
fn hint(placed: &[String], reference: StbProbeReference) -> String {
    if reference == StbProbeReference::Entered {
        "entered by hand".to_owned()
    } else if placed.is_empty() {
        "no loop probe placed".to_owned()
    } else {
        format!("{} placed", placed.len())
    }
}

/// The reference a name just typed or picked makes: a placed probe when the
/// drawing holds it, a name entered by hand otherwise.
fn reference_of(placed: &[String], name: &str) -> StbProbeReference {
    if rspice_design::schematic::component_edit::placed_loop_probe(placed, name).is_some() {
        StbProbeReference::Placed
    } else {
        StbProbeReference::Entered
    }
}

/// Draw the probe row: the field, offering the drawing's loop probes.
pub(super) fn row(
    ui: &mut Ui,
    names: FormNames<'_>,
    name: &mut String,
    reference: &mut StbProbeReference,
) {
    let label = "Probe";
    let placed = names.names.offered(DesignNameKind::Probe);
    let hint = hint(placed, *reference);
    let before = name.clone();
    let row = NameRow {
        offered: placed,
        list: false,
        stale: names.stale(DesignNameKind::Probe, false, &before),
        pick: Some(PickKind::Probe),
        repeat: false,
        empty: "The design has no loop probes".to_owned(),
        notes: &[],
    };
    stated_field(ui, label, &hint, |ui| {
        name_row_control(ui, label, name, &row, true)
    });
    if let Some(reason) = &row.stale {
        stale_line(ui, reason);
    }
    // Only a name that changed is read again: a placed probe since deleted
    // stays a placed reference, which the run refuses by name.
    if *name != before {
        *reference = reference_of(placed, name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hint_distinguishes_an_entered_name_from_an_empty_drawing() {
        assert_eq!(hint(&[], StbProbeReference::Entered), "entered by hand");
        assert_eq!(hint(&[], StbProbeReference::Placed), "no loop probe placed");
        assert_eq!(
            hint(&["VLOOP1".to_owned()], StbProbeReference::Placed),
            "1 placed"
        );
    }

    #[test]
    fn a_name_the_drawing_holds_is_a_placed_reference() {
        let placed = ["VLOOP1".to_owned()];
        assert_eq!(reference_of(&placed, "LOOP1"), StbProbeReference::Placed);
        assert_eq!(reference_of(&placed, "vloop1"), StbProbeReference::Placed);
        assert_eq!(reference_of(&placed, "VPROBE"), StbProbeReference::Entered);
    }
}
