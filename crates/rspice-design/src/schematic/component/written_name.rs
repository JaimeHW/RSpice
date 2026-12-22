//! The name the deck writes a component's element under, and the name the
//! engine knows that element by.
//!
//! The netlister writes each card it heads from
//! [`Component::written_element_name`], and the duplicate judgement reads the
//! same answer. Every probe, output request and result lookup built from a
//! component asks [`Component::engine_element_name`], which differs only for an
//! element the engine files under its card's keyword.

use super::{Component, ComponentType};
use rspice_vocabulary::hierarchy_path::{InstancePath, ProbeTarget};

/// What makes the deck write a controlled source as a behavioural `B` card: a
/// polynomial or an output limit, neither of which a linear E/G/F/H card can
/// carry.
///
/// The netlister builds the behavioural expression from exactly these values,
/// so whether a source is lowered and what the lowered card says are one
/// decision.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BehavioralLowering {
    /// The `poly` coefficients, as authored.
    pub polynomial: Option<String>,
    /// The lower output limit: `vmin` for a voltage output, `imin` for a
    /// current one.
    pub lower: Option<String>,
    /// The upper output limit: `vmax` or `imax`.
    pub upper: Option<String>,
}

impl Component {
    /// How the deck lowers this component to a behavioural source, or `None`
    /// when it writes the component's own card.
    ///
    /// A VCVS, VCCS, CCVS or CCCS is lowered by a polynomial or by either
    /// output limit, a VCVS or VCCS only in its Gain mode. An op-amp is
    /// written as a VCVS and is lowered by either rail; it has no polynomial.
    /// A blank limit or rail is none.
    pub fn behavioral_lowering(&self) -> Option<BehavioralLowering> {
        let (upper_key, lower_key) = match self.kind {
            ComponentType::OpAmp | ComponentType::Vcvs | ComponentType::Ccvs => ("vmax", "vmin"),
            ComponentType::Vccs | ComponentType::Cccs => ("imax", "imin"),
            _ => return None,
        };
        // A Laplace or frequency-table source is written as its own card; the
        // gain mode's polynomial and limits do not apply to it.
        if matches!(self.kind, ComponentType::Vcvs | ComponentType::Vccs)
            && crate::schematic::transfer::mode(&self.params) != crate::schematic::transfer::GAIN
        {
            return None;
        }
        let params = crate::parameters::parse_params_string(&self.params);
        let authored = |key: &str| {
            params
                .get(key)
                .filter(|value| !value.trim().is_empty())
                .cloned()
        };
        let lowering = if self.kind == ComponentType::OpAmp {
            BehavioralLowering {
                polynomial: None,
                lower: authored(lower_key),
                upper: authored(upper_key),
            }
        } else {
            BehavioralLowering {
                polynomial: params
                    .get("poly")
                    .map(|value| value.trim())
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned),
                lower: authored(lower_key),
                upper: authored(upper_key),
            }
        };
        (lowering.polynomial.is_some() || lowering.lower.is_some() || lowering.upper.is_some())
            .then_some(lowering)
    }

    /// The name the deck writes this component's element under.
    ///
    /// That is [`Component::emitted_instance_name`] — the drawn name under its
    /// device prefix — unless the deck writes the component as another
    /// element: a controlled source with a polynomial or an output limit is
    /// the behavioural source named for it, `B` in place of its own prefix, so
    /// a limited `E1` is `B1`. The prefix is matched as the reference spells
    /// it, which is how every deck already written spells the lowered card.
    pub fn written_element_name(&self) -> String {
        let emitted = self.emitted_instance_name();
        if self.behavioral_lowering().is_none() {
            return emitted;
        }
        let suffix = emitted
            .strip_prefix(self.kind.spice_prefix())
            .unwrap_or(&emitted);
        format!("{}{suffix}", ComponentType::BehavioralSource.spice_prefix())
    }

    /// The name the engine knows this component's element by, which is what a
    /// probe, an operating-point device request or a result lookup has to ask
    /// for.
    ///
    /// That is [`Component::written_element_name`], unless the card is headed
    /// by an element keyword: the engine files such an element under the
    /// keyword, so a memristor written `YMEMRISTOR MR1` is `YMEMRISTOR!MR1`,
    /// and `MR1` alone would name a MOSFET. The name is not a path segment, so
    /// rename paths keep using the written name.
    pub fn engine_element_name(&self) -> String {
        let written = self.written_element_name();
        // An S-parameter block with a return per port is a `YLIN` line; one
        // whose ports share theirs is an `S` line.
        let pairs = self
            .library_cell
            .as_ref()
            .and_then(|binding| binding.builtin_nport.as_ref())
            .is_some_and(|block| block.shape.separate_returns);
        let keyword = if pairs {
            Some(super::super::nport_catalog::PAIRS_KEYWORD)
        } else {
            self.kind.element_keyword()
        };
        match keyword {
            Some(keyword) => format!("{keyword}!{written}"),
            None => written,
        }
    }

    /// Whether the engine reads one current through this part as
    /// `I(<element>)`: an emitted SPICE device, including a multi-terminal
    /// one whose dialect defines that accessor (a MOS device's drain lead).
    /// Ports, ground, couplings, transformers, blocks and code models own no
    /// one current; each of their pins carries its own.
    pub fn carries_one_current(&self) -> bool {
        !self.kind.spice_prefix().is_empty()
            && !matches!(
                self.kind,
                ComponentType::Ground
                    | ComponentType::Port
                    | ComponentType::Transformer
                    | ComponentType::CoupledInductor
                    | ComponentType::CellInstance
            )
    }
}

/// The component drawn on the sheet of `occurrence` that the engine names
/// `device`, a device name read off a result.
///
/// The engine's name carries the written names on both sides of the drawing:
/// `xamp.rc4` is, on the sheet of `/amp`, the resistor drawn `C4`. So the scope
/// is matched by written instance names and the device by its engine element
/// name. `None` when the device is read in another occurrence, or when no
/// component on the sheet writes it.
pub fn component_for_engine_device<'a>(
    components: &'a [Component],
    occurrence: &InstancePath,
    device: &str,
) -> Option<&'a Component> {
    let device = device.trim();
    let (scope, leaf) = match ProbeTarget::parse(device) {
        Ok(target) => (target.scope, target.leaf),
        Err(_) => (InstancePath::root(), device.to_owned()),
    };
    if !scope.same_engine_scope(occurrence) {
        return None;
    }
    components
        .iter()
        .filter(|component| !component.kind.spice_prefix().is_empty())
        .find(|component| component.engine_element_name().eq_ignore_ascii_case(&leaf))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_design_model::Point;

    #[test]
    fn a_device_read_off_a_result_finds_the_component_that_writes_it() {
        let mut limited = drawn(ComponentType::Vcvs, "E1", "vmax=1");
        limited.id = 8;
        let components = [drawn(ComponentType::Resistor, "C4", ""), limited];
        let amp = InstancePath::parse("/amp").expect("drawn occurrence");
        let root = InstancePath::root();

        let found = |occurrence: &InstancePath, device: &str| {
            component_for_engine_device(&components, occurrence, device).map(|found| found.id)
        };
        assert_eq!(found(&amp, "xamp.rc4"), Some(7));
        assert_eq!(found(&amp, "XAMP.B1"), Some(8));
        assert_eq!(found(&root, "RC4"), Some(7));
        assert_eq!(
            found(&root, "C4"),
            None,
            "the drawn name is not the element"
        );
        assert_eq!(found(&root, "E1"), None, "a lowered source is its B card");
        assert_eq!(
            found(&amp, "rc4"),
            None,
            "a root device is not on this sheet"
        );
        assert_eq!(found(&root, "xamp.rc4"), None);
    }

    #[test]
    fn a_keyword_element_is_known_to_the_engine_under_its_keyword() {
        let memristor = drawn(ComponentType::Memristor, "MR1", "");
        assert_eq!(memristor.written_element_name(), "MR1");
        assert_eq!(memristor.engine_element_name(), "YMEMRISTOR!MR1");
        assert_eq!(
            drawn(ComponentType::Memristor, "state", "").engine_element_name(),
            "YMEMRISTOR!MRstate"
        );
        assert_eq!(
            drawn(ComponentType::Vcvs, "E1", "vmax=1").engine_element_name(),
            "B1",
            "an element with no keyword is known by its written name"
        );

        let components = [memristor];
        let amp = InstancePath::parse("/amp").expect("drawn occurrence");
        let found = |occurrence: &InstancePath, device: &str| {
            component_for_engine_device(&components, occurrence, device).map(|found| found.id)
        };
        assert_eq!(found(&InstancePath::root(), "YMEMRISTOR!MR1"), Some(7));
        assert_eq!(found(&amp, "xamp.ymemristor!mr1"), Some(7));
        assert_eq!(
            found(&InstancePath::root(), "MR1"),
            None,
            "MR1 alone names a MOSFET"
        );
    }

    fn drawn(kind: ComponentType, name: &str, params: &str) -> Component {
        let mut component = Component::new(7, kind, Point::new(0, 0)).with_name_value(name, "1");
        component.params = params.to_owned();
        component
    }

    #[test]
    fn a_component_is_written_under_its_prefixed_name_unless_it_is_lowered() {
        for (kind, name, params, written) in [
            (ComponentType::Resistor, "C4", "", "RC4"),
            (ComponentType::Resistor, "", "", "R7"),
            (ComponentType::Vcvs, "E1", "", "E1"),
            (ComponentType::Vcvs, "E1", "vmax=1", "B1"),
            (ComponentType::Vcvs, "E1", "vmin=-1", "B1"),
            (ComponentType::Vcvs, "E1", "poly=\"0,1,0.1\"", "B1"),
            (ComponentType::Vcvs, "amp", "vmax=1", "Bamp"),
            (ComponentType::Vcvs, "e1", "vmax=1", "Be1"),
            (ComponentType::Vccs, "G2", "imax=1m", "B2"),
            (ComponentType::Vccs, "G2", "vmax=1", "G2"),
            (ComponentType::Ccvs, "H3", "poly=\"0,2\"", "B3"),
            (ComponentType::Cccs, "F4", "imin=-1m", "B4"),
            (ComponentType::OpAmp, "E5", "vmax=12 vmin=-12", "B5"),
            (ComponentType::OpAmp, "E5", "", "E5"),
            (ComponentType::OpAmp, "E5", "poly=\"0,1\"", "E5"),
            (ComponentType::BehavioralSource, "B1", "vmax=1", "B1"),
            (ComponentType::CellInstance, "amp", "", "Xamp"),
        ] {
            assert_eq!(
                drawn(kind, name, params).written_element_name(),
                written,
                "{kind:?} drawn {name:?} with {params:?}"
            );
        }
    }

    #[test]
    fn the_lowering_carries_the_values_the_card_is_written_from() {
        let lowering = drawn(
            ComponentType::Ccvs,
            "H1",
            "vmax=10 poly=\"0,2\" vref=Vsense",
        )
        .behavioral_lowering()
        .expect("a limit lowers the source");
        assert_eq!(lowering.polynomial.as_deref(), Some("0,2"));
        assert_eq!(lowering.upper.as_deref(), Some("10"));
        assert_eq!(lowering.lower, None);
        assert_eq!(
            drawn(ComponentType::OpAmp, "E1", "vmax=").behavioral_lowering(),
            None,
            "a blank rail is no rail"
        );
    }
}
