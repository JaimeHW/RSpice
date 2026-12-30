//! What a placed part names among the project's model files.
//!
//! The inspector, the parts index, the Project page and the run's lookup all
//! ask this one question, so a part cannot name one thing in the panel and
//! another in the deck.

use rspice_model_library::lookup::NamedAs;

use super::{Component, LibraryCellInstance, explicit_component_model};
use crate::schematic::component_type::ComponentType;

/// A definition a placed part names, and what it names it as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedDefinition {
    pub name: String,
    pub named_as: NamedAs,
}

impl Component {
    /// The definition the part gives a run to look up among the project's
    /// model files: a built-in device's model, the card a Verilog-A instance
    /// is bound to, or the subcircuit or card a part placed from a model file
    /// is an instance of, or the card of the device a functional part is.
    /// `None` for a part that names none, a schematic or Verilog-A cell, and
    /// a part that ships with RSpice and is no named device.
    #[must_use]
    pub fn named_definition(&self) -> Option<NamedDefinition> {
        let (name, named_as) = match self.library_cell.as_ref() {
            Some(binding) => binding.named_definition()?,
            None => (
                explicit_component_model(self)?,
                if matches!(self.kind, ComponentType::Nmos | ComponentType::Pmos) {
                    NamedAs::Transistor
                } else {
                    NamedAs::Model
                },
            ),
        };
        let name = name.trim();
        (!name.is_empty()).then(|| NamedDefinition {
            name: name.to_owned(),
            named_as,
        })
    }
}

impl LibraryCellInstance {
    /// Whether the part's symbol writes it as an instance of a subcircuit,
    /// an `X` line.
    #[must_use]
    pub fn template_names_subcircuit(&self) -> bool {
        self.effective_reference_prefix()
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("X"))
            || self
                .netlist_template
                .as_deref()
                .is_some_and(|template| template.trim_start().starts_with("X{name}"))
    }

    /// Whether the part is an instance of a definition written in a SPICE
    /// file, as a part placed from a model file is.
    #[must_use]
    pub fn comes_from_a_spice_file(&self) -> bool {
        self.source_path
            .as_deref()
            .is_some_and(|source| !names_verilog_family_source(source))
    }

    fn named_definition(&self) -> Option<(String, NamedAs)> {
        if let Some(device) = self.functional_device() {
            return Some((device.to_owned(), NamedAs::Model));
        }
        if self.is_executable_builtin() {
            return None;
        }
        if let Some(card) = self.model_card.clone() {
            return Some((card, NamedAs::Model));
        }
        let templated = self.netlist_template.is_some() && self.source_path.is_none();
        if !templated && !self.comes_from_a_spice_file() {
            return None;
        }
        // A part with no template of its own is written as an `X` line.
        let named_as = if self.netlist_template.is_none() || self.template_names_subcircuit() {
            NamedAs::Subcircuit
        } else {
            NamedAs::Model
        };
        let name = self
            .module_name
            .clone()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| self.cell.clone());
        Some((name, named_as))
    }
}

/// Whether a binding's source is Verilog-family code, which the deck loads
/// with `.VERILOGA`: decided by the source it binds, never by what its view
/// is called. A project bundle's key ends in its root file, whose extension
/// the bundle's language fixes, so one rule reads a project source and a
/// file alike.
#[must_use]
pub fn names_verilog_family_source(source: &std::path::Path) -> bool {
    source
        .file_name()
        .and_then(|file| file.to_str())
        .and_then(crate::library::ViewType::of_hdl_root)
        .is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_design_model::Point;

    fn named(component: &Component) -> Option<(String, NamedAs)> {
        component
            .named_definition()
            .map(|definition| (definition.name, definition.named_as))
    }

    fn cell(binding: LibraryCellInstance) -> Component {
        Component::new(1, ComponentType::CellInstance, Point::origin()).with_library_cell(binding)
    }

    #[test]
    fn a_built_in_mosfet_names_a_card_or_a_subcircuit_and_a_diode_a_card() {
        let placed = |kind, value: &str| {
            Component::new(1, kind, Point::origin()).with_name_value("X1", value)
        };
        assert_eq!(
            named(&placed(ComponentType::Nmos, " nfet_01v8 ")),
            Some(("nfet_01v8".to_owned(), NamedAs::Transistor))
        );
        assert_eq!(
            named(&placed(ComponentType::Diode, "BAS16")),
            Some(("BAS16".to_owned(), NamedAs::Model))
        );
        assert_eq!(named(&placed(ComponentType::Pmos, "")), None);
        assert_eq!(named(&placed(ComponentType::Resistor, "1k")), None);
    }

    #[test]
    fn a_part_from_a_model_file_names_the_subcircuit_or_card_its_line_does() {
        let mut binding = LibraryCellInstance::new("kit", "nfet_cell", "spice");
        assert_eq!(named(&cell(binding.clone())), None, "a schematic cell");

        binding.module_name = Some("nfet_01v8".to_owned());
        binding.source_path = Some("kit/kit.lib".into());
        assert_eq!(
            named(&cell(binding.clone())),
            Some(("nfet_01v8".to_owned(), NamedAs::Subcircuit)),
            "placed from the file, with no symbol of its own"
        );

        binding.netlist_template = Some("X{name} {nodes} {model} {params}".to_owned());
        assert_eq!(
            named(&cell(binding.clone())),
            Some(("nfet_01v8".to_owned(), NamedAs::Subcircuit))
        );

        binding.netlist_template = Some("M{name} {nodes} {model} {params}".to_owned());
        assert_eq!(
            named(&cell(binding.clone())),
            Some(("nfet_01v8".to_owned(), NamedAs::Model))
        );

        binding.source_path = Some("cells/amp.va".into());
        assert_eq!(named(&cell(binding.clone())), None, "a Verilog-A module");

        binding.model_card = Some("amp_typ".to_owned());
        assert_eq!(
            named(&cell(binding)),
            Some(("amp_typ".to_owned(), NamedAs::Model)),
            "the card a Verilog-A instance is bound to"
        );
    }
}
