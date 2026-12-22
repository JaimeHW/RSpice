//! What a behavioral module declares, read from its own source. A compact
//! model has a descriptor generated with its device; a module has only the
//! text the engine compiles.

use std::sync::OnceLock;

use rspice_core::builtin_lib::LIBRARY_MODULES;
use rspice_design::library::metadata::{CellParameter, ParameterRange, RangeBound, RangeValue};
use rspice_veriloga::{VerilogACompiler, VirtualSourceBundle, VirtualSourceFile};

use super::{BuiltinVerilogAModel, interval_in_words, read_builtin_veriloga_model};
use crate::workbench::app_state::model::compiled_parameters;

/// A module's terminals, in connection order, and its public parameters, in
/// its source's order.
#[derive(Debug, Clone)]
pub struct ModuleInterface {
    pub terminals: Vec<String>,
    pub parameters: Vec<CellParameter>,
}

/// What `model` declares, compiled the first time it is asked for. None for
/// a compact model.
#[must_use]
pub fn module_interface(model: &BuiltinVerilogAModel) -> Option<&'static ModuleInterface> {
    static READ: [OnceLock<Option<ModuleInterface>>; LIBRARY_MODULES.len()] =
        [const { OnceLock::new() }; LIBRARY_MODULES.len()];
    let place = LIBRARY_MODULES
        .iter()
        .position(|module| module.name == model.registry_name)?;
    READ[place]
        .get_or_init(|| {
            compiled(model)
                .inspect_err(|error| log::error!("{} does not compile: {error}", model.root))
                .ok()
        })
        .as_ref()
}

fn compiled(model: &BuiltinVerilogAModel) -> Result<ModuleInterface, String> {
    let source = read_builtin_veriloga_model(model);
    let files = source
        .files
        .iter()
        .map(|(path, text)| VirtualSourceFile::new(path.as_str(), text.as_str()));
    let bundle =
        VirtualSourceBundle::new(source.root.as_str(), files).map_err(|error| error.to_string())?;
    let abi = VerilogACompiler::default()
        .compile_virtual_runtime(&bundle, model.module, Default::default())
        .map_err(|error| error.to_string())?
        .runtime
        .abi;
    Ok(ModuleInterface {
        terminals: (abi.analog_ports.iter())
            .map(|port| port.name.to_string())
            .collect(),
        parameters: compiled_parameters(&abi),
    })
}

/// The values `range` accepts, in the words
/// [`builtin_parameter_range`](super::builtin_parameter_range) uses.
#[must_use]
pub fn module_parameter_range(range: &ParameterRange) -> String {
    if !range.intervals.is_empty() || !range.exclude.is_empty() {
        return range.summary();
    }
    let bound = |bound: &RangeBound| {
        let (value, exclusive) = match bound {
            RangeBound::Unbounded => return None,
            RangeBound::Inclusive(value) => (value, false),
            RangeBound::Exclusive(value) => (value, true),
        };
        let text = match value {
            RangeValue::Constant(value) => {
                crate::workbench::app_state::parts_index::card_number(*value)
            }
            RangeValue::Dependent(text) => text.clone(),
        };
        Some((text, exclusive))
    };
    interval_in_words(bound(&range.lower), bound(&range.upper))
}

#[cfg(test)]
mod tests {
    use rspice_core::netlist::lexer::parse_spice_value_complete;

    use super::*;
    use crate::veriloga_library::BUILTIN_VERILOGA_MODELS;

    /// A module's part has its terminals and its parameters, in its order,
    /// and shows the defaults its source declares.
    #[test]
    fn a_modules_part_is_what_its_source_declares() {
        for model in BUILTIN_VERILOGA_MODELS {
            let Some(part) = model.functional_part() else {
                assert!(module_interface(model).is_none(), "{}", model.name);
                continue;
            };
            let declared = module_interface(model).expect("the module compiles");
            let pins = part.pins.iter().map(|pin| pin.name.to_ascii_lowercase());
            assert_eq!(
                pins.collect::<Vec<_>>(),
                declared.terminals,
                "{}",
                model.name
            );
            let offered = part.parameters.iter().map(|parameter| parameter.name);
            let names = declared.parameters.iter().map(|declared| &declared.name);
            assert_eq!(
                offered.collect::<Vec<_>>(),
                names.collect::<Vec<_>>(),
                "{}",
                model.name
            );
            for (offered, declared) in part.parameters.iter().zip(&declared.parameters) {
                let default = declared.default_value.as_deref().expect("a number");
                assert_eq!(
                    parse_spice_value_complete(offered.default).ok(),
                    default.parse::<f64>().ok(),
                    "{}.{}",
                    model.name,
                    offered.name
                );
                let said = declared.declaration.as_ref().expect("a compiled module");
                assert!(
                    said.description.is_some(),
                    "{}.{}",
                    model.name,
                    offered.name
                );
            }
        }
    }
}
