//! Why an edit that would change what is connected to what was not made.

use rspice_design::connectivity::summary::DesignNet;
use rspice_design::schematic::kept_nets::NetChange;
use rspice_schematic_editor::view::symbol_context::SchematicSymbolContext;

use super::Model;
use crate::state::{Point, SheetId, SheetMembership};

impl Model {
    /// Why nothing was changed, for an edit of the sheet in view that joined
    /// two nets or parted one and has been taken back: the model holds the
    /// drawing as it was.
    #[must_use]
    pub fn net_change_refusal(
        &self,
        symbols: &SchematicSymbolContext,
        change: NetChange,
    ) -> String {
        let key = self.workspace.content.active_schematic_reference().key();
        let sheets = self.sheet_membership(&key);
        let reason = self.net_change_reason(symbols, &sheets, sheets.in_view(), change);
        format!("Nothing was changed, because {reason}.")
    }

    /// What `change`, made on the sheet `sheet` of the drawing as the model
    /// holds it, would do to its nets, by their names.
    pub(crate) fn net_change_reason(
        &self,
        symbols: &SchematicSymbolContext,
        sheets: &SheetMembership,
        sheet: Option<SheetId>,
        change: NetChange,
    ) -> String {
        let nets = self.active_design_nets();
        let here = |id: u64| sheets.sheet(id) == sheet;
        let on_net = |place| self.net_at(symbols, &nets, here, place);
        let on_pin = |place| {
            self.pin_at(symbols, here, place)
                .unwrap_or_else(|| on_net(place))
        };
        match change {
            NetChange::Joined(a, b) if a == b => {
                format!("{} would be connected to another net", on_net(a))
            }
            NetChange::Joined(a, b) => {
                format!("{} would be connected to {}", on_net(a), on_net(b))
            }
            NetChange::Parted(a, b) => format!(
                "{} would no longer be connected to {}",
                on_pin(a),
                on_pin(b),
            ),
        }
    }

    /// The net at `place` by the name the drawing gives it, or by a pin on
    /// it.
    fn net_at(
        &self,
        symbols: &SchematicSymbolContext,
        nets: &[DesignNet],
        here: impl Fn(u64) -> bool,
        place: Point,
    ) -> String {
        let document = self.schematic.document();
        let label = document
            .net_labels
            .iter()
            .find(|label| label.pos == place && here(label.id));
        if let Some(label) = label {
            return format!("net {}", label.name);
        }
        let wires = document
            .wires
            .iter()
            .filter(|wire| wire.contains_point(place) && here(wire.id))
            .map(|wire| wire.id)
            .collect::<Vec<_>>();
        let named = nets
            .iter()
            .filter(|net| net.authored_name)
            .find(|net| wires.iter().any(|wire| net.wire_ids.contains(wire)));
        match (named, self.pin_at(symbols, here, place)) {
            (Some(net), _) => format!("net {}", net.name),
            (None, Some(pin)) => pin,
            (None, None) => "a wire".to_owned(),
        }
    }

    /// The pin at `place` of a part `here` accepts, by its part.
    fn pin_at(
        &self,
        symbols: &SchematicSymbolContext,
        here: impl Fn(u64) -> bool,
        place: Point,
    ) -> Option<String> {
        self.schematic
            .document()
            .components
            .iter()
            .filter(|part| here(part.id))
            .find_map(|part| {
                let pins = part.named_terminal_positions(symbols.resolved_symbol(part));
                let (pin, _) = pins.into_iter().find(|(_, point)| *point == place)?;
                Some(format!("pin {pin} of {}", part.name))
            })
    }
}
