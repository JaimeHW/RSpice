//! Why an edit that would change what is connected to what was not made.

use rspice_design::connectivity::summary::DesignNet;
use rspice_design::schematic::kept_nets::NetChange;
use rspice_schematic_editor::view::symbol_context::SchematicSymbolContext;

use super::Model;
use crate::state::Point;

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
        let nets = self.active_design_nets();
        let on_net = |place| self.net_at(symbols, &nets, place);
        let on_pin = |place| self.pin_at(symbols, place).unwrap_or_else(|| on_net(place));
        match change {
            NetChange::Joined(a, b) if a == b => format!(
                "Nothing was changed, because {} would be connected to another net.",
                on_net(a),
            ),
            NetChange::Joined(a, b) => format!(
                "Nothing was changed, because {} would be connected to {}.",
                on_net(a),
                on_net(b),
            ),
            NetChange::Parted(a, b) => format!(
                "Nothing was changed, because {} would no longer be connected to {}.",
                on_pin(a),
                on_pin(b),
            ),
        }
    }

    /// The net at `place` by the name the drawing gives it, or by a pin on
    /// it.
    fn net_at(&self, symbols: &SchematicSymbolContext, nets: &[DesignNet], place: Point) -> String {
        let document = self.schematic.document();
        let label = document
            .net_labels
            .iter()
            .find(|label| label.pos == place && self.on_active_sheet(label.id));
        if let Some(label) = label {
            return format!("net {}", label.name);
        }
        let wires = document
            .wires
            .iter()
            .filter(|wire| wire.contains_point(place) && self.on_active_sheet(wire.id))
            .map(|wire| wire.id)
            .collect::<Vec<_>>();
        let named = nets
            .iter()
            .filter(|net| net.authored_name)
            .find(|net| wires.iter().any(|wire| net.wire_ids.contains(wire)));
        match (named, self.pin_at(symbols, place)) {
            (Some(net), _) => format!("net {}", net.name),
            (None, Some(pin)) => pin,
            (None, None) => "a wire".to_owned(),
        }
    }

    /// The pin at `place` on the sheet in view, by its part.
    fn pin_at(&self, symbols: &SchematicSymbolContext, place: Point) -> Option<String> {
        self.schematic
            .document()
            .components
            .iter()
            .find_map(|part| {
                let pins = part.terminal_positions_resolved(symbols.resolved_symbol(part));
                let (pin, _) = pins.into_iter().find(|(_, point)| *point == place)?;
                self.on_active_sheet(part.id)
                    .then(|| format!("pin {pin} of {}", part.name))
            })
    }

    fn on_active_sheet(&self, id: u64) -> bool {
        let content = &self.workspace.content;
        let key = content.active_schematic_reference().key();
        let catalog = content.design_management.sheet_catalog(&key);
        catalog.is_none_or(|catalog| {
            catalog
                .sheet_for_object(id)
                .is_none_or(|sheet| Some(sheet) == catalog.active_sheet_id())
        })
    }
}
