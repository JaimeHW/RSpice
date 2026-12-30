//! A placed functional part as a named device.
//!
//! A device that runs on a functional part is a model card of it, `.model
//! LM317 RSPICE_FN_LINREG(TYPE=1 VREF=1.25)`. A placement that names one
//! holds the card's values below its own: a setting it does not make has the
//! device's value, and the part's own where the card gives none. The
//! placement keeps the card's text as it keeps the part's, so a later RSpice
//! runs the device it was placed as.

use std::collections::HashMap;

use rspice_core_base::builtin_lib::LIBRARY_VERSION;
use rspice_core_base::builtin_lib::parts::{model_in, named_part};
use rspice_core_netlist::netlist::{SourceKind, comment_start};

use super::super::component::{Component, KeptPartText, LibraryCellInstance};
use super::power::{LINEAR_REGULATOR, LINEAR_REGULATOR_DEVICE};
use super::{FunctionalPartDescriptor, conform_functional_inputs, functional_parts, own_name};
use crate::parameters::parse_params_string;

/// A parameter of a part's subcircuit that only a named device's card gives.
/// It is off by its default, and a placement has no field for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceParameter {
    pub name: &'static str,
    pub meaning: &'static str,
    pub unit: &'static str,
    /// The subcircuit's own default.
    pub default: &'static str,
}

pub(super) const fn device_parameter(
    name: &'static str,
    meaning: &'static str,
    unit: &'static str,
    default: &'static str,
) -> DeviceParameter {
    DeviceParameter {
        name,
        meaning,
        unit,
        default,
    }
}

impl FunctionalPartDescriptor {
    /// The parameters of the part that only a named device's card gives.
    #[must_use]
    pub fn device_parameters(&self) -> &'static [DeviceParameter] {
        if self.subcircuit == LINEAR_REGULATOR.subcircuit {
            LINEAR_REGULATOR_DEVICE
        } else {
            &[]
        }
    }
}

/// The words of the model card in `text` before its values: its name and
/// its type; and its values, as parameters are written. Comments are no part
/// of it, where a line holds nothing else and where one ends a line.
fn card_of(text: &str) -> Option<(&str, &str, String)> {
    let mut lines = text
        .lines()
        .map(|line| {
            let comment = comment_start(line, SourceKind::Included);
            line[..comment.unwrap_or(line.len())].trim()
        })
        .filter(|line| !line.is_empty());
    let card = lines.find(|line| {
        (line.get(..6)).is_some_and(|keyword| keyword.eq_ignore_ascii_case(".model"))
    })?;
    let (name, rest) = card[6..].trim_start().split_once(char::is_whitespace)?;
    let rest = rest.trim_start();
    let ends = rest.find(|letter: char| letter == '(' || letter.is_whitespace());
    let (card_type, values) = rest.split_at(ends.unwrap_or(rest.len()));
    let more = lines.map_while(|line| line.strip_prefix('+'));
    let values = std::iter::once(values)
        .chain(more)
        .map(str::trim)
        .collect::<Vec<_>>()
        .join(" ");
    let values = values.trim();
    let values = (values.strip_prefix('('))
        .and_then(|values| values.strip_suffix(')'))
        .unwrap_or(values);
    Some((name, card_type, values.trim().to_owned()))
}

/// The functional part the model card in `text` is one of; None for a card
/// of any other type.
#[must_use]
pub fn part_of_card(text: &str) -> Option<&'static FunctionalPartDescriptor> {
    let (_, card_type, _) = card_of(text)?;
    (functional_parts().iter()).find(|part| part.subcircuit.eq_ignore_ascii_case(card_type))
}

/// The values the model card in `text` gives, by the names of the settings in
/// lower case.
#[must_use]
pub fn card_values(text: &str) -> HashMap<String, String> {
    card_of(text).map_or_else(HashMap::new, |(_, _, values)| parse_params_string(&values))
}

impl LibraryCellInstance {
    /// The named device a functional placement is; None for the part itself,
    /// and for a placement of anything else.
    #[must_use]
    pub fn functional_device(&self) -> Option<&str> {
        self.builtin_functional.as_ref()?;
        self.model_card.as_deref()
    }

    /// The card of the named device a functional placement is, as the
    /// placement keeps it.
    #[must_use]
    pub fn device_card(&self) -> Option<&KeptPartText> {
        self.functional_device()?;
        self.builtin_functional.as_ref()?.card.as_ref()
    }
}

/// The settings a placement of `binding` has in force where its own
/// parameters are `parsed`: those, and its device's for the others.
pub(super) fn held_settings(
    binding: &LibraryCellInstance,
    parsed: &HashMap<String, String>,
) -> HashMap<String, String> {
    let mut held = binding
        .device_card()
        .map_or_else(HashMap::new, |card| card_values(&card.text));
    let own = parsed.iter();
    held.extend(own.map(|(name, value)| (name.to_ascii_lowercase(), value.clone())));
    held
}

/// The card this build ships of the device `name`, as a placement of
/// `descriptor` keeps it; None for a device that runs on another part.
#[must_use]
pub fn shipped_card(descriptor: &FunctionalPartDescriptor, name: &str) -> Option<KeptPartText> {
    let part = named_part(name).filter(|part| {
        part_of_card(part.text).is_some_and(|of| of.stable_id == descriptor.stable_id)
    })?;
    Some(KeptPartText {
        text: part.model().to_owned(),
        version: LIBRARY_VERSION.to_owned(),
    })
}

/// The card `text` of the project's own, as a placement holds it: a run reads
/// the card where the project has it, so no RSpice wrote it.
#[must_use]
pub fn project_card(text: &str) -> KeptPartText {
    KeptPartText {
        text: text.to_owned(),
        version: String::new(),
    }
}

/// The card a placement keeps of its device, when this build ships another
/// one or ships the device no more.
#[must_use]
pub fn older_card(binding: &LibraryCellInstance) -> Option<&KeptPartText> {
    let name = binding.functional_device()?;
    let kept = binding
        .device_card()
        .filter(|card| !card.version.is_empty())?;
    named_part(name)
        .is_none_or(|part| part.model() != model_in(&kept.text))
        .then_some(kept)
}

/// Make a functional placement the device called `name`, whose model card is
/// `card`, or the part itself again. The values the placement had were set for
/// what it was, so a change drops them; the drawing follows, and the name
/// under it where that was the part's or the last device's.
pub fn set_functional_device(
    component: &mut Component,
    name: Option<&str>,
    card: Option<KeptPartText>,
) -> Result<(), String> {
    let Some(binding) =
        (component.library_cell.as_mut()).filter(|binding| binding.is_builtin_functional())
    else {
        return Err(format!("{} is not a functional part.", component.name));
    };
    let named = (name.map(str::trim)).filter(|name| !name.is_empty());
    let shows_its_name = component.value == super::placement_value(binding);
    let changed = binding.functional_device() != named;
    binding.model_card = named.map(str::to_owned);
    if let Some(contract) = binding.builtin_functional.as_mut() {
        contract.card = card.filter(|_| named.is_some());
    }
    if shows_its_name {
        component.value = super::placement_value(binding);
    }
    if changed {
        component.params.clear();
    }
    conform_functional_inputs(component)
}

/// The binding of a new placement of `descriptor` as the device `name`, whose
/// model card is `card`.
pub fn placed_device(
    descriptor: &FunctionalPartDescriptor,
    name: &str,
    card: KeptPartText,
) -> Result<LibraryCellInstance, String> {
    let mut placed = Component::new(
        0,
        super::super::component_type::ComponentType::CellInstance,
        rspice_design_model::Point::origin(),
    )
    .with_library_cell(super::functional_library_binding(descriptor));
    set_functional_device(&mut placed, Some(name), Some(card))?;
    (placed.library_cell).ok_or_else(|| format!("{name} has no part to run on."))
}

/// The name an `X` line places the device of `binding` by, where the deck
/// has the part's circuit as `part`, and the card the deck must define it
/// with. This build's library answers for a device that keeps this build's
/// card and circuit, and a project's own card for one that it defines, so
/// neither needs a card written. Any other, and one whose name the deck gives
/// to something else (`taken`), gets a card with a name of its own. None for
/// a placement that is no named device.
#[must_use]
pub fn deck_device(
    binding: &LibraryCellInstance,
    part: &str,
    taken: bool,
) -> Option<(String, Option<String>)> {
    let name = binding.functional_device()?;
    let Some(card) = binding.device_card() else {
        return Some((name.to_owned(), None));
    };
    let library = binding.builtin_functional.as_ref()?.subcircuit.as_str();
    if !taken && part == library && older_card(binding).is_none() {
        return Some((name.to_owned(), None));
    }
    let (_, _, values) = card_of(&card.text)?;
    let own = own_name(name, &format!("{part}\n{}", card.text));
    let written = format!(".model {own} {part}({values})");
    Some((own, Some(written)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schematic::component_type::ComponentType;
    use crate::schematic::functional_catalog::{
        FunctionalPartDescriptor, functional_card_parameters, functional_library_binding,
        functional_part, placement_parameters, updated_to_library,
        validate_builtin_functional_binding,
    };

    const CARD: &str = "* A regulator.\n.model REG1 RSPICE_FN_LINREG(TYPE=1 VREF=1.25\n\
                        + IOUT=1.5 VDO=2.25 KADJ={1u*2})\n";

    fn regulator() -> &'static FunctionalPartDescriptor {
        functional_part("rspice.functional.linear_regulator").expect("the part")
    }

    fn placed() -> Component {
        let binding = functional_library_binding(regulator());
        let value = super::super::placement_value(&binding);
        Component::new(
            1,
            ComponentType::CellInstance,
            rspice_design_model::Point::origin(),
        )
        .with_library_cell(binding)
        .with_name_value("X1", &value)
    }

    fn card(text: &str, version: &str) -> Option<KeptPartText> {
        Some(KeptPartText {
            text: text.to_owned(),
            version: version.to_owned(),
        })
    }

    fn binding(component: &Component) -> &LibraryCellInstance {
        component.library_cell.as_ref().expect("a placed part")
    }

    #[test]
    fn a_cards_values_are_read_over_its_lines() {
        assert_eq!(
            part_of_card(CARD).map(|part| part.stable_id),
            Some(regulator().stable_id)
        );
        let values = card_values(CARD);
        assert_eq!(values["type"], "1");
        assert_eq!(values["vdo"], "2.25");
        assert_eq!(values["kadj"], "{1u*2}");
        assert_eq!(values.len(), 5);
        let commented = card_values(
            ".model REG1 RSPICE_FN_LINREG(TYPE=1 ; my regulator\n* VDO=9\n\n\
             + VREF=2.5 $ a comment\n+ VDO=2) ; (IOUT=9)\nR1 a b 1\n",
        );
        assert_eq!(commented["type"], "1");
        assert_eq!(commented["vref"], "2.5");
        assert_eq!(commented["vdo"], "2");
        assert_eq!(commented.len(), 3);
        assert!(part_of_card(".model Q1 NPN(BF=100)").is_none());
        assert!(card_values("* Nothing.").is_empty());
    }

    /// A part's circuit declares no parameter that neither the part's settings
    /// nor its device's parameters name, and those have the circuit's default.
    #[test]
    fn a_part_describes_every_parameter_its_circuit_reads() {
        for part in functional_parts() {
            let Some(text) = rspice_core_netlist::netlist::functional_part_text(part.subcircuit)
            else {
                continue;
            };
            let mut lines = text.lines();
            let first = lines.find(|line| line.starts_with(".subckt"));
            let more = lines.map_while(|line| line.strip_prefix('+'));
            let declared = (first.into_iter().chain(more))
                .flat_map(str::split_whitespace)
                .filter_map(|word| word.split_once('='))
                .collect::<Vec<_>>();
            for (name, default) in &declared {
                let setting = (part.parameters.iter()).any(|setting| setting.name == *name);
                let device = (part.device_parameters().iter())
                    .any(|given| given.name == *name && given.default == *default);
                assert!(setting || device, "{} {name}={default}", part.subcircuit);
            }
            for given in part.device_parameters() {
                assert!(
                    declared.iter().any(|(name, _)| *name == given.name),
                    "{} has no {}",
                    part.subcircuit,
                    given.name
                );
            }
        }
    }

    /// A placement that is a device shows its name and its values, draws the
    /// form they ask for, and drops the values it had; its own edits stand
    /// above the device's; and without one it is the part again.
    #[test]
    fn a_placement_becomes_a_device_and_the_part_again() {
        let mut part = placed();
        part.params = "VOUT=3.3".to_owned();
        let generic = part.clone();
        set_functional_device(&mut part, Some("REG1"), card(CARD, "0.1.0")).expect("a device");
        assert_eq!((part.value.as_str(), part.params.as_str()), ("REG1", ""));
        assert_eq!(binding(&part).terminal_order, ["IN", "ADJ", "OUT"]);
        validate_builtin_functional_binding(binding(&part)).expect("it binds");
        let shown = |part: &Component, name: &str| {
            placement_parameters(regulator(), binding(part))
                .into_iter()
                .find(|parameter| parameter.name == name)
                .map(|parameter| parameter.default)
        };
        assert_eq!(shown(&part, "TYPE").as_deref(), Some("Adjustable"));
        assert_eq!(shown(&part, "VREF").as_deref(), Some("1.25"));
        assert_eq!(shown(&part, "BW").as_deref(), Some("160k"));

        // The device is adjustable, so a value only that form reads is written.
        let own = functional_card_parameters(regulator(), binding(&part), "VREF=1.2 VOUT=5");
        assert_eq!(own.as_deref(), Ok(" VREF=1.2"));

        set_functional_device(&mut part, None, None).expect("the part");
        assert_eq!(part.library_cell, generic.library_cell);
        assert_eq!(part.value, generic.value);
    }

    /// The deck calls a device by its name where it finds it by that name,
    /// and writes its card under a name of its own where it would not.
    #[test]
    fn the_deck_names_a_device_or_writes_its_card() {
        let mut part = placed();
        assert_eq!(deck_device(binding(&part), "RSPICE_FN_LINREG", false), None);
        // A name with no card is the project's to define.
        set_functional_device(&mut part, Some("MINE"), None).expect("a name");
        let project = deck_device(binding(&part), "RSPICE_FN_LINREG", false);
        assert_eq!(project, Some(("MINE".to_owned(), None)));
        // This build ships no REG1, so the deck has its card.
        set_functional_device(&mut part, Some("REG1"), card(CARD, "0.0.9")).expect("a device");
        let (name, written) =
            deck_device(binding(&part), "RSPICE_FN_LINREG", false).expect("a device");
        assert!(name.starts_with("REG1_"), "{name}");
        assert_eq!(
            written.as_deref(),
            Some(
                format!(
                    ".model {name} RSPICE_FN_LINREG(TYPE=1 VREF=1.25 IOUT=1.5 VDO=2.25 KADJ={{1u*2}})"
                )
                .as_str()
            )
        );
        assert!(older_card(binding(&part)).is_some());
        let updated = updated_to_library(&part).expect("nothing newer ships");
        assert_eq!(updated.library_cell, part.library_cell);
    }
}
