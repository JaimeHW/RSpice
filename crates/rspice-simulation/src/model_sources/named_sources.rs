//! The sources components name for their models: the first step of the
//! lookup order ([`rspice_model_library::lookup`]).

use crate::preparation::{PreparationError, PreparationStage};
use rspice_design::library::LibraryCatalog;
use rspice_model_library::NamedModelSources;
use rspice_model_library::lookup::DefinitionKind;

/// What the parts of a design name for their models, as
/// [`named_model_sources`] gathers it. Empty for a run with no drawing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PartNamedSources {
    /// The source each part that names one names, by the definition it names.
    pub sources: NamedModelSources,
    /// Every model card a part names, from a source or from none, in lower
    /// case.
    pub cards: std::collections::BTreeSet<String>,
    /// The instance name of the first part naming each source.
    pub parts: std::collections::BTreeMap<(DefinitionKind, String), String>,
}

/// The source each component of the frozen design names for its model or
/// subcircuit: its `model_library`, else the library its model-bound symbol
/// was made from, or the one it was placed from. The projection holds every
/// drawing of the project; only those the run places are read, so a part of
/// another design decides nothing here. A run reads one definition of each
/// name, so two parts naming one name from two different sources cannot both
/// be given theirs.
pub fn named_model_sources(
    libraries: &LibraryCatalog,
    projection: &rspice_design::projection::ConfigurationExecutionProjection,
) -> Result<PartNamedSources, PreparationError> {
    let mut named = NamedModelSources::new();
    let mut cards = std::collections::BTreeSet::new();
    let mut parts = std::collections::BTreeMap::<(DefinitionKind, String), String>::new();
    let mut named_by = std::collections::BTreeMap::<(DefinitionKind, String), String>::new();
    let placed = std::iter::once(projection.root())
        .chain(
            projection
                .plan()
                .distinct_bindings()
                .map(|binding| binding.resolved_reference()),
        )
        .map(|reference| reference.key().to_ascii_lowercase())
        .collect::<std::collections::BTreeSet<_>>();
    for (view, schematic) in projection
        .schematic_buffers()
        .iter()
        .filter(|(view, _)| placed.contains(&view.to_ascii_lowercase()))
    {
        for component in &schematic.document().components {
            let params = rspice_design::parameters::parse_params_string(&component.params);
            let model_bound_cell = component.library_cell.as_ref().filter(|binding| {
                binding.netlist_template.is_some() && !binding.is_executable_builtin()
            });
            let model_file_part = component.library_cell.as_ref().filter(|binding| {
                rspice_design::hierarchy::placed_from_a_model_file(libraries, binding)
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
                let kind = if binding.template_names_subcircuit() {
                    DefinitionKind::Subcircuit
                } else {
                    DefinitionKind::Model
                };
                (kind, definition.to_owned())
            } else if let Some(definition) = model_file_part
                .and_then(|binding| binding.module_name.as_deref())
                .map(str::trim)
                .filter(|definition| !definition.is_empty())
            {
                (DefinitionKind::Subcircuit, definition.to_owned())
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
            if kind == DefinitionKind::Model {
                cards.insert(definition.to_ascii_lowercase());
            }
            let symbol_library = model_bound_cell
                .map(|binding| {
                    symbol_model_library(libraries, binding).map_err(|error| {
                        PreparationError::new(
                            PreparationStage::ModelBindings,
                            format!(
                                "The symbol of {view}:{} cannot be read: {error}. Make the \
                                 symbol again.",
                                component.name
                            ),
                        )
                    })
                })
                .transpose()?
                .flatten();
            let Some(source) = params
                .get("model_library")
                .map(String::as_str)
                .map(str::trim)
                .filter(|library| !library.is_empty())
                .map(str::to_owned)
                .or(symbol_library)
                .or_else(|| model_file_part.map(|binding| binding.library.clone()))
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
        cards,
        parts,
    })
}

/// The library a model-bound symbol was made from, as its symbol records
/// it, or why the symbol cannot be read.
pub fn symbol_model_library(
    libraries: &LibraryCatalog,
    binding: &rspice_design::schematic::component::LibraryCellInstance,
) -> Result<Option<String>, String> {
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
            .map_err(|error| error.to_string())?;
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
