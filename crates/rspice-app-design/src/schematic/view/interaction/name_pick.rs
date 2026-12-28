//! A pick on the schematic that a field in another workspace asked for.
//!
//! While a pick is armed the canvas's next click names what is under it, in
//! the address the engine knows it by (`out` at the top, `x1.out` inside an
//! instance), and hands the name back to the field that asked. Escape gives
//! the pick up. Either way the reader is taken back to the field's workspace.
//! A click on nothing the field can take says what to click and keeps the
//! pick armed.

use egui::{PointerButton, Response, Ui};
use rspice_app_workbench::workbench::state::schematic_pick::PickKind;

use super::{
    CanvasParts, ComponentProbe, ComponentType, Point, ProbeSubject, SchematicSymbolContext,
    Viewport,
};

/// Take the frame's canvas input for the armed pick, if one is armed. True
/// when a pick is armed: it owns the canvas's clicks until it ends.
pub(super) fn handle_armed_pick(
    ui: &Ui,
    response: &Response,
    state: &mut CanvasParts<'_>,
    viewport: &Viewport,
    symbol_context: &SchematicSymbolContext,
) -> bool {
    let Some(request) = state.workbench.schematic_pick.armed().cloned() else {
        return false;
    };
    if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
        state.workbench.schematic_pick.cancel();
        state.workbench.activate(request.return_to);
        return true;
    }
    if !response.clicked_by(PointerButton::Primary) {
        return true;
    }
    let picked = ui
        .input(|input| input.pointer.interact_pos())
        .and_then(|screen| super::probe_point(state, viewport, symbol_context, screen))
        .ok_or_else(|| nothing_there(request.kind))
        .and_then(|at| picked_name(state, at, request.kind, symbol_context));
    match picked {
        Ok(name) => {
            if let Some(back) = state.workbench.schematic_pick.answer(name) {
                state.workbench.activate(back);
            }
        }
        Err(reason) => state.prompt_warning(reason),
    }
    true
}

fn nothing_there(kind: PickKind) -> String {
    format!(
        "Nothing picked: click {} on the schematic, or press Escape to cancel.",
        kind.what()
    )
}

/// What a pick of `kind` at `at` names, in the active occurrence's address,
/// or what to click instead.
pub(super) fn picked_name(
    state: &CanvasParts<'_>,
    at: Point,
    kind: PickKind,
    symbol_context: &SchematicSymbolContext,
) -> Result<String, String> {
    let subject =
        super::probe_subject_at(state, at, symbol_context).ok_or_else(|| nothing_there(kind))?;
    // A cell open on its own names nothing the run of the plan holds.
    if let Some(reason) = super::outside_the_simulated_design(state.model) {
        return Err(format!("Nothing picked: {reason}."));
    }
    let occurrence = state.model.workspace.content.occurrence_path();
    let address = |leaf: &str| {
        if occurrence.is_root() {
            Ok(leaf.to_owned())
        } else {
            occurrence
                .engine_name_for(leaf)
                .map_err(|_| super::unspellable_occurrence(&occurrence))
        }
    };
    let wire_net = |wire: u64| {
        super::live_wire_probe_net_name(state, wire)
            .or_else(|| super::retained_probe_net_name(state, at))
            .ok_or_else(|| "Nothing picked: this wire does not resolve to one net.".to_owned())
    };
    // A pick names a pin's net, as it always has; the Probe tool's click on
    // a pin is the current into it, which a pick does not name.
    let part_signal = |part: u64| {
        super::pin_voltage(state, part, at, symbol_context)
            .map(ComponentProbe::Voltage)
            .or_else(|| super::component_probe_expression(state, part, at, symbol_context))
    };
    match (kind, subject) {
        (PickKind::Net, ProbeSubject::Wire(wire)) => address(&wire_net(wire)?),
        (PickKind::Net, ProbeSubject::Part(part)) => match part_signal(part) {
            Some(ComponentProbe::Voltage(net)) => address(&net),
            _ => Err("Nothing picked: click a wire or a pin, not the body of a part.".to_owned()),
        },
        (PickKind::Signal, ProbeSubject::Wire(wire)) => {
            Ok(format!("V({})", address(&wire_net(wire)?)?))
        }
        (PickKind::Signal, ProbeSubject::Part(part)) => match part_signal(part) {
            Some(ComponentProbe::Voltage(net)) => Ok(format!("V({})", address(&net)?)),
            Some(ComponentProbe::Current { engine, .. }) => Ok(format!("I({})", address(&engine)?)),
            Some(ComponentProbe::PinCurrent { .. }) | None => Err(
                "Nothing picked: this part has no single current. Click a wire or a pin."
                    .to_owned(),
            ),
        },
        (_, ProbeSubject::Wire(_)) => Err(nothing_there(kind)),
        (_, ProbeSubject::Part(part)) => {
            let component = state
                .model
                .schematic
                .document()
                .components
                .iter()
                .find(|component| component.id == part)
                .ok_or_else(|| nothing_there(kind))?;
            let drawn = component.spice_instance_name();
            let written = component.engine_element_name();
            let first = written
                .chars()
                .next()
                .map(|first| first.to_ascii_uppercase());
            match kind {
                PickKind::Source if matches!(first, Some('V' | 'I')) => address(&written),
                PickKind::Source => Err(format!(
                    "Nothing picked: {drawn} is not a voltage or current source."
                )),
                PickKind::Resistor if first == Some('R') => address(&written),
                PickKind::Resistor => Err(format!("Nothing picked: {drawn} is not a resistor.")),
                PickKind::Instance if component.carries_one_current() => address(&written),
                PickKind::Instance => Err(format!(
                    "Nothing picked: {drawn} has no single current to name it by."
                )),
                PickKind::Probe
                    if matches!(
                        component.kind,
                        ComponentType::LoopProbe | ComponentType::DiffLoopProbe
                    ) =>
                {
                    address(&component.written_element_name())
                }
                PickKind::Probe if first == Some('V') => address(&written),
                _ => Err(format!(
                    "Nothing picked: {drawn} is not a loop probe or a voltage source."
                )),
            }
        }
        (_, ProbeSubject::PinVoltage(_)) => Err(nothing_there(kind)),
    }
}
