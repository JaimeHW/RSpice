//! Where a model card's parameters are described: the engine's table for a
//! card it runs natively, or the generated module's own descriptor.

use crate::config::SpiceDialect;
use crate::device::veriloga_builtins::{
    GeneratedVerilogAModelDescriptor, GeneratedVerilogAParameterDescriptor,
};
use crate::library::{DeviceModelDefaults, card_defaults_in};
use crate::netlist::ModelDef;

/// What a card's parameters are, as the engine runs the card.
#[derive(Debug, Clone, Copy)]
pub enum ModelParameterReference {
    /// A card the engine runs on a native device: its table.
    Native(&'static DeviceModelDefaults),
    /// A card the engine runs on a generated Verilog-A model: the module's
    /// descriptor, which names, bounds, describes and defaults every
    /// parameter, and the defaults the card's route gives the module where
    /// the card is silent, which come first.
    Generated {
        descriptor: &'static GeneratedVerilogAModelDescriptor,
        route_defaults: &'static [(&'static str, f64)],
        /// A card that gives no TNOM runs at the deck's nominal temperature,
        /// not at the module's own default.
        tnom_is_the_decks: bool,
    },
}

impl ModelParameterReference {
    /// The default a card that leaves the model parameter `name` out runs
    /// it at, or `None` when it has none: the parameter has no default, the
    /// module computes it, or the card's type does not read it.
    #[must_use]
    pub fn default_of(&self, name: &str) -> Option<f64> {
        match self {
            Self::Native(defaults) => defaults.parameter(name)?.default,
            Self::Generated {
                route_defaults,
                tnom_is_the_decks,
                ..
            } => {
                if *tnom_is_the_decks && name.eq_ignore_ascii_case("TNOM") {
                    return None;
                }
                route_defaults
                    .iter()
                    .find(|(parameter, _)| parameter.eq_ignore_ascii_case(name))
                    .map(|(_, value)| *value)
                    .or_else(|| self.generated_parameter(name)?.default)
            }
        }
    }

    /// The generated module's parameter `name`, under its own name or an
    /// alias it declares.
    #[must_use]
    pub fn generated_parameter(
        &self,
        name: &str,
    ) -> Option<&'static GeneratedVerilogAParameterDescriptor> {
        let Self::Generated { descriptor, .. } = self else {
            return None;
        };
        descriptor.parameters.iter().find(|parameter| {
            parameter.name.eq_ignore_ascii_case(name)
                || parameter
                    .aliases
                    .iter()
                    .any(|alias| alias.eq_ignore_ascii_case(name))
        })
    }
}

/// The reference for `card` as the engine runs it in `dialect`: its
/// generated module's descriptor when its type or level routes it to one in
/// this build, else its native table. `None` for a card this build does not
/// run, or whose level it reads from an expression.
#[must_use]
pub fn model_parameter_reference(
    card: &ModelDef,
    dialect: SpiceDialect,
) -> Option<ModelParameterReference> {
    #[cfg(feature = "veriloga-builtins-base")]
    if let Some(super::generated_model_routing::GeneratedCardModule {
        module,
        route_defaults,
        tnom_is_the_decks,
    }) = super::generated_model_routing::generated_card_module(card, dialect)
    {
        return crate::device::veriloga_builtins::generated_veriloga_model_descriptor(module).map(
            |descriptor| ModelParameterReference::Generated {
                descriptor,
                route_defaults,
                tnom_is_the_decks,
            },
        );
    }
    if card
        .expr_params
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("LEVEL"))
    {
        return None;
    }
    let level = match card
        .params
        .iter()
        .rev()
        .find(|(name, _)| name.eq_ignore_ascii_case("LEVEL"))
    {
        None => None,
        Some((_, level)) if level.fract() == 0.0 && *level >= 0.0 => Some(*level as u32),
        Some(_) => return None,
    };
    card_defaults_in(&card.model_type, level, dialect).map(ModelParameterReference::Native)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(text: &str) -> ModelDef {
        let deck = format!("reference\n{text}\n.end\n");
        crate::Netlist::parse(&deck)
            .expect("a card")
            .models
            .into_iter()
            .next()
            .expect("one model")
    }

    #[test]
    fn a_native_card_reads_its_types_table_in_every_dialect() {
        for dialect in [
            SpiceDialect::BestAvailable,
            SpiceDialect::Ngspice,
            SpiceDialect::Xyce,
        ] {
            let reference = model_parameter_reference(&card(".model d1 D(IS=1e-15)"), dialect);
            assert!(
                matches!(reference, Some(ModelParameterReference::Native(table)) if table.spice_type == "D"),
                "{dialect:?}: {reference:?}"
            );
            assert_eq!(reference.and_then(|r| r.default_of("N")), Some(1.0));
        }
    }

    #[test]
    fn every_generic_card_has_its_reference_in_every_dialect() {
        for family in crate::library::GenericDeviceFamily::ALL {
            for dialect in [
                SpiceDialect::BestAvailable,
                SpiceDialect::Ngspice,
                SpiceDialect::Xyce,
            ] {
                assert!(
                    model_parameter_reference(&card(&family.card_source()), dialect).is_some(),
                    "{} in {dialect:?}",
                    family.card_source()
                );
            }
        }
    }

    /// A card that runs generated is described by its module, with the
    /// defaults its route gives where those differ from the module's.
    #[cfg(feature = "veriloga-model-ekv3-rf")]
    #[test]
    fn a_level_301_card_is_described_by_ekv3_with_xyces_defaults() {
        let reference =
            model_parameter_reference(&card(".model n1 NMOS (LEVEL=301)"), SpiceDialect::Xyce)
                .expect("EKV3 runs LEVEL=301");
        let ModelParameterReference::Generated { descriptor, .. } = reference else {
            panic!("{reference:?}");
        };
        assert_eq!(descriptor.model_name, "ekv3_rf");
        assert_eq!(
            reference.default_of("FLR"),
            Some(0.0),
            "Xyce's, not 302.00's"
        );
        assert!(reference.generated_parameter("FLR").is_some());
    }
}
