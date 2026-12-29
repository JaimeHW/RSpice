//! The nets a part's pins join by themselves.
//!
//! A library part may join a pin to a net by name instead of by a wire, as
//! KiCad joins the supply pins it hides: every copy of the part is on that
//! net, in every cellview, wherever it stands and whatever else is wired to
//! the pin. The part holds the name, so it moves, copies and goes with the
//! part, and the sheet draws nothing for it.

use super::Component;
use crate::schematic::ground_names::is_ground_reference;

impl Component {
    /// The net `pin` joins by itself: ground, or a global without the `!` that
    /// marks one. A pin name matches whatever its case, as the deck matches it.
    pub fn pin_net(&self, pin: &str) -> Option<&str> {
        self.pin_nets()
            .find(|(own, _)| own.eq_ignore_ascii_case(pin))
            .map(|(_, net)| net)
    }

    /// Each pin that joins a net by itself, by terminal name, and that net.
    pub fn pin_nets(&self) -> impl Iterator<Item = (&str, &str)> {
        self.pin_nets
            .iter()
            .map(|(pin, net)| (pin.as_str(), net.as_str()))
    }

    /// Each global the part's pins declare, `!`-suffixed, as a supply symbol
    /// declares its rail.
    pub fn pin_net_declarations(&self) -> impl Iterator<Item = String> {
        let nets = self.pin_nets().map(|(_, net)| net);
        nets.filter(|net| !is_ground_reference(net))
            .map(|net| format!("{net}!"))
    }

    /// Join `pin` to `net`, ground or a global.
    pub fn set_pin_net(&mut self, pin: &str, net: &str) {
        let net = net.trim().trim_end_matches('!');
        self.pin_nets
            .retain(|own, _| !own.eq_ignore_ascii_case(pin));
        if !net.is_empty() {
            self.pin_nets.insert(pin.to_owned(), net.to_owned());
        }
    }

    /// Call the net `from` `to` on every pin that joins it by itself.
    pub fn rename_pin_net(&mut self, from: &str, to: &str) {
        let (from, to) = (from.trim_end_matches('!'), to.trim_end_matches('!'));
        for net in self.pin_nets.values_mut() {
            if net.eq_ignore_ascii_case(from) {
                to.clone_into(net);
            }
        }
    }

    /// Carry every net onto the pin `pin_for` names for its own, and drop the
    /// net of a pin it names none for.
    pub fn carry_pin_nets(&mut self, mut pin_for: impl FnMut(&str) -> Option<String>) {
        for (pin, net) in std::mem::take(&mut self.pin_nets) {
            if let Some(pin) = pin_for(&pin) {
                self.pin_nets.insert(pin, net);
            }
        }
    }
}
