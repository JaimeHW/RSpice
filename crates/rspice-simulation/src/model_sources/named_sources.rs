//! The sources components name for their models: the first step of the
//! lookup order ([`rspice_model_library::lookup`]).

use crate::preparation::{PreparationError, PreparationStage};
use rspice_design::library::LibraryCatalog;
use rspice_model_library::NamedModelSources;
use rspice_model_library::lookup::DefinitionKind;

/// The source each component of the frozen design names for its model or
/// subcircuit: its `model_library`, else the library its model-bound symbol
/// was made from. A run reads one definition of each name, so two parts
/// naming one name from two different sources cannot both be given theirs.
pub fn named_model_sources(
    libraries: &LibraryCatalog,
    projection: &rspice_design::projection::ConfigurationExecutionProjection,
) -> Result<NamedModelSources, PreparationError> {
    model_sources_named_by_parts(libraries, projection).map(|named| named.sources)
}

/// The sources the parts of a design name, as [`named_model_sources`]
/// gathers them, with the first part that names each.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PartNamedSources {
    pub sources: NamedModelSources,
    /// The instance name of the first part naming each source.
    pub parts: std::collections::BTreeMap<(DefinitionKind, String), String>,
}

/// [`named_model_sources`], with the first part that names each source.
pub fn model_sources_named_by_parts(
    libraries: &LibraryCatalog,
    projection: &rspice_design::projection::ConfigurationExecutionProjection,
) -> Result<PartNamedSources, PreparationError> {
    let mut named = NamedModelSources::new();
    let mut parts = std::collections::BTreeMap::<(DefinitionKind, String), String>::new();
    let mut named_by = std::collections::BTreeMap::<(DefinitionKind, String), String>::new();
    for (view, schematic) in projection.schematic_buffers() {
        for component in &schematic.document().components {
            let params = rspice_design::parameters::parse_params_string(&component.params);
            let model_bound_cell = component.library_cell.as_ref().filter(|binding| {
                binding.netlist_template.is_some() && !binding.is_executable_builtin()
            });
            let (kind, definition) = if let Some(binding) = model_bound_cell {
                let Some(definition) = binding
                    .module_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|definition| !definition.is_empty())
                else {
                    continue;
                };
                let is_subcircuit = binding
                    .effective_reference_prefix()
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case("X"))
                    || binding
                        .netlist_template
                        .as_deref()
                        .is_some_and(|template| template.trim_start().starts_with("X{name}"));
                let kind = if is_subcircuit {
                    DefinitionKind::Subcircuit
                } else {
                    DefinitionKind::Model
                };
                (kind, definition.to_owned())
            } else if let Some(definition) = params
                .get("model")
                .map(String::as_str)
                .map(str::trim)
                .filter(|definition| !definition.is_empty())
                .or_else(|| {
                    component_value_is_model_name(component.kind)
                        .then_some(component.value.as_str())
                        .map(str::trim)
                        .filter(|definition| !definition.is_empty())
                })
            {
                (DefinitionKind::Model, definition.to_owned())
            } else {
                continue;
            };
            let symbol_library = model_bound_cell
                .map(|binding| bound_symbol_library(libraries, binding, view, &component.name))
                .transpose()?
                .flatten();
            let Some(source) = params
                .get("model_library")
                .map(String::as_str)
                .map(str::trim)
                .filter(|library| !library.is_empty())
                .map(str::to_owned)
                .or(symbol_library)
            else {
                continue;
            };
            // A built-in transistor names a kit's subcircuit as readily as a
            // card, and is written as an instance of the one its name is.
            let kinds = if kind == DefinitionKind::Model
                && model_bound_cell.is_none()
                && matches!(
                    component.kind,
                    rspice_design::schematic::component_type::ComponentType::Nmos
                        | rspice_design::schematic::component_type::ComponentType::Pmos
                ) {
                &[DefinitionKind::Model, DefinitionKind::Subcircuit][..]
            } else {
                std::slice::from_ref(&kind)
            };
            for &kind in kinds {
                let key = (kind, definition.to_ascii_lowercase());
                let part = format!("{view}:{}", component.name);
                match named.get(&key) {
                    Some(earlier) if !earlier.eq_ignore_ascii_case(&source) => {
                        return Err(PreparationError::new(
                            PreparationStage::ModelBindings,
                            format!(
                                "{} names '{definition}' from '{earlier}' and {part} names it from \
                             '{source}'. A run reads one definition of a name, so give both \
                             parts the same source.",
                                named_by[&key]
                            ),
                        ));
                    }
                    Some(_) => {}
                    None => {
                        named.insert(key.clone(), source.clone());
                        parts.insert(key.clone(), component.name.clone());
                        named_by.insert(key, part);
                    }
                }
            }
        }
    }
    Ok(PartNamedSources {
        sources: named,
        parts,
    })
}

/// The library a model-bound symbol was made from, as its symbol records it.
fn bound_symbol_library(
    libraries: &LibraryCatalog,
    binding: &rspice_design::schematic::component::LibraryCellInstance,
    view: &str,
    instance: &str,
) -> Result<Option<String>, PreparationError> {
    let Some(cell) = libraries
        .get_library(&binding.library)
        .and_then(|library| library.get_cell(&binding.cell))
    else {
        return Ok(None);
    };
    let preferred = cell.get_view(&binding.view).into_iter();
    let remaining = cell
        .views_sorted()
        .into_iter()
        .filter(|candidate| !candidate.name.eq_ignore_ascii_case(&binding.view));
    for candidate in preferred.chain(remaining) {
        let definition = rspice_design::model_bound_symbol::load_model_bound_symbol(candidate)
            .map_err(|error| {
                PreparationError::new(
                    PreparationStage::ModelBindings,
                    format!(
                        "The symbol of {view}:{instance} cannot be read: {error}. Make the symbol \
                         again."
                    ),
                )
            })?;
        if let Some(definition) = definition {
            return Ok(definition
                .netlist
                .model
                .as_ref()
                .map(|model| model.library.clone()));
        }
    }
    Ok(None)
}

fn component_value_is_model_name(
    kind: rspice_design::schematic::component_type::ComponentType,
) -> bool {
    use rspice_design::schematic::component_type::ComponentType;

    matches!(
        kind,
        ComponentType::Diode
            | ComponentType::Nmos
            | ComponentType::Pmos
            | ComponentType::NVdmos
            | ComponentType::PVdmos
            | ComponentType::NmosSoi
            | ComponentType::PmosSoi
            | ComponentType::NpnBjt
            | ComponentType::PnpBjt
            | ComponentType::NpnBjt4
            | ComponentType::PnpBjt4
            | ComponentType::NpnBjt5
            | ComponentType::PnpBjt5
            | ComponentType::Njfet
            | ComponentType::Pjfet
            | ComponentType::Nmesfet
            | ComponentType::Pmesfet
    )
}
