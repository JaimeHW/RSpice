//! The model an instance runs, as the component inspector states it.

use crate::diagnostics::display_source_path;
use rspice_app_state::workbench::app_state::parts_index::{Catalog, PartRow, SourceKey};
use rspice_ui_kit::panels::Problem;

use crate::state::model_library::DefinitionKind;
use crate::state::{CellViewRef, Component, LibraryCellInstance};
use crate::workbench::app_state::Model;
use crate::workbench::app_state::model::PartDefinition;

/// The model an instance runs, and what is wrong with that binding when
/// something is. A binding that resolves says nothing beyond the model's name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComponentModelEvidence {
    /// The model card or module the deck gives the instance. `None` for a
    /// device that takes no model, or whose model the netlister writes itself.
    pub model: Option<String>,
    /// The binding's problem, worded as the problem.
    pub problem: Option<(Problem, String)>,
}

impl ComponentModelEvidence {
    pub(super) fn resolved(model: impl Into<String>) -> Self {
        Self {
            model: Some(model.into()),
            problem: None,
        }
    }

    fn failed(model: impl Into<String>, problem: Problem, text: String) -> Self {
        Self {
            model: Some(model.into()),
            problem: Some((problem, text)),
        }
    }
}

/// What an instance of a project-owned Verilog-A view runs: the module its
/// view names, and whether its source has a compile that is still current.
/// No model catalog is involved, so none is reported as unverified.
fn project_module_evidence(
    model: &Model,
    binding: &crate::state::LibraryCellInstance,
) -> Option<ComponentModelEvidence> {
    let reference = CellViewRef::new(&binding.library, &binding.cell, &binding.view);
    let view = model
        .library_manager
        .get_library(&reference.library)?
        .get_cell(&reference.cell)?
        .get_view(&reference.view)?;
    if !view.view_type.is_hdl_source() {
        return None;
    }
    let module = view
        .metadata
        .get("veriloga.module")
        .cloned()
        .unwrap_or_else(|| binding.cell.clone());
    let bundle = model
        .workspace
        .content
        .project_sources
        .bundle_for_owner(&crate::state::ProjectSourceOwner::cell_view(reference));
    // What a compile proved is the module's own: a source that holds two
    // modules has compiled one of them when its other was compiled.
    let compiled = bundle.and_then(|bundle| bundle.current_qualification_of(Some(&module)));
    Some(match (bundle, compiled) {
        (Some(_), Some(record))
            if record.disposition
                == crate::state::ProjectSourceQualificationDisposition::Passed =>
        {
            ComponentModelEvidence::resolved(module)
        }
        (Some(bundle), compiled) => {
            let (problem, text) = uncompiled_module_problem(bundle, &module, compiled, view);
            ComponentModelEvidence::failed(module, problem, text)
        }
        (None, _) => ComponentModelEvidence::failed(
            module,
            Problem::Failure,
            "No Verilog-A/AMS source for this view".to_owned(),
        ),
    })
}

/// Why a module whose source has no current compile cannot be taken as it
/// stands: its last compile of this very source failed, it has never
/// compiled, or it compiled and has changed since. Each is said in the
/// words the module's file row and the Verilog-A inspector use, after the
/// module's name.
///
/// The last two read alike from the source alone, which forgets its compile
/// on any edit; a module that once compiled has stated its ports on the view.
fn uncompiled_module_problem(
    bundle: &crate::state::ProjectSourceBundle,
    module: &str,
    compiled: Option<&crate::state::ProjectSourceQualificationRecord>,
    view: &crate::state::View,
) -> (Problem, String) {
    use crate::state::ProjectSourceQualificationDisposition;
    if let Some(failed) = compiled
        .filter(|attempt| attempt.disposition == ProjectSourceQualificationDisposition::Failed)
    {
        let errors = failed.error_count.max(1);
        let text = if errors == 1 {
            format!("{module}: Compile failed: 1 error")
        } else {
            format!("{module}: Compile failed: {errors} errors")
        };
        return (Problem::Failure, text);
    }
    let compiled_once = view.metadata.contains_key("veriloga.ports")
        || bundle.qualifications().iter().any(|attempt| {
            attempt.is_of_module(Some(module))
                && attempt.disposition == ProjectSourceQualificationDisposition::Passed
        });
    if compiled_once {
        (
            Problem::Warning,
            format!("{module}: Edited since the last compile"),
        )
    } else {
        (Problem::Failure, format!("{module}: Not compiled yet"))
    }
}

/// What is wrong with the file an S-parameter block runs from: that it names
/// none. Its Touchstone file row says which it names, so no model is stated.
/// Whether the file is on disk the run and the block's sheet look for; the
/// inspector does not on every frame.
fn nport_evidence(component: &Component) -> ComponentModelEvidence {
    use rspice_design::schematic::nport_catalog::{nport_value, setting};
    let params = rspice_design::parameters::parse_params_string(&component.params);
    let stored = nport_value(&params, setting::FILE);
    if stored.is_empty() {
        return ComponentModelEvidence {
            model: None,
            problem: Some((Problem::Failure, "No Touchstone file is chosen.".to_owned())),
        };
    }
    ComponentModelEvidence {
        model: None,
        problem: None,
    }
}

pub fn component_model_evidence(model: &Model, component: &Component) -> ComponentModelEvidence {
    if let Some(definition) = component.named_definition()
        && model.defined_on_a_sheet(component)
    {
        return ComponentModelEvidence::resolved(definition.name);
    }
    if let Some(binding) = component.library_cell.as_ref() {
        if binding.is_builtin_converter() {
            return match rspice_design::schematic::converter_catalog::validate_converter_binding(
                binding,
            ) {
                Ok((descriptor, _)) => ComponentModelEvidence::resolved(descriptor.model_type),
                Err(error) => ComponentModelEvidence::failed(
                    binding.master_name(),
                    Problem::Failure,
                    format!("Model invalid: {error}"),
                ),
            };
        }
        if binding.is_builtin_nport() {
            return nport_evidence(component);
        }
        if binding.is_builtin_functional() {
            return match crate::state::validate_builtin_functional_binding(binding) {
                Ok(descriptor) => match binding.functional_device() {
                    None => ComponentModelEvidence::resolved(descriptor.display_name),
                    Some(device) if model.finds_functional_device(component) => {
                        ComponentModelEvidence::resolved(device)
                    }
                    Some(device) => ComponentModelEvidence::failed(
                        device,
                        Problem::Failure,
                        format!(
                            "No {} called {device} is in the project's model files or the RSpice \
                             library.",
                            descriptor.display_name
                        ),
                    ),
                },
                Err(error) => ComponentModelEvidence::failed(
                    binding.master_name(),
                    Problem::Failure,
                    format!("Model invalid: {error}"),
                ),
            };
        }
        if binding.is_generated_veriloga() {
            return match crate::state::validate_generated_veriloga_binding(binding) {
                Ok(_) => ComponentModelEvidence::resolved(binding.master_name()),
                Err(error) => ComponentModelEvidence::failed(
                    binding.master_name(),
                    Problem::Failure,
                    format!("Model invalid: {error}"),
                ),
            };
        }
        if let Some(evidence) = project_module_evidence(model, binding) {
            return evidence;
        }
        if let Some(library) = model.model_library_manager.get_library(&binding.library) {
            let candidates = [
                binding.module_name.as_deref(),
                Some(binding.cell.as_str()),
                (!component.value.trim().is_empty()).then_some(component.value.trim()),
            ];
            if let Some(model) = candidates
                .into_iter()
                .flatten()
                .find_map(|candidate| library.bindable_model(candidate))
            {
                return bindable_model_evidence(library, &model);
            }
        }

        if let Some(evidence) = model
            .part_definition(component)
            .and_then(|definition| file_part_evidence(model, binding, definition))
        {
            return evidence;
        }

        let name = binding
            .module_name
            .clone()
            .unwrap_or_else(|| binding.cell.clone());
        let project_view_exists = model
            .library_manager
            .get_library(&binding.library)
            .and_then(|library| library.get_cell(&binding.cell))
            .and_then(|cell| cell.get_view(&binding.view))
            .is_some();
        return if project_view_exists {
            ComponentModelEvidence::resolved(name)
        } else {
            let text = format!(
                "Library cell {}/{} ({}) not found",
                binding.library, binding.cell, binding.view
            );
            ComponentModelEvidence::failed(name, Problem::Failure, text)
        };
    }

    if let Some(definition) = model.part_definition(component) {
        // The same four pins the netlister asks of it.
        if let Some(subcircuit) = model
            .subcircuit_defining(&definition)
            .filter(|subcircuit| subcircuit.ports.len() != 4)
        {
            let text = format!(
                "{} is a subcircuit with {} pins ({}), so the drain, gate, source and bulk of \
                 {} cannot be connected to it. Choose a transistor whose subcircuit has those \
                 four pins.",
                subcircuit.name,
                subcircuit.ports.len(),
                subcircuit.ports.join(", "),
                component.name
            );
            return ComponentModelEvidence::failed(&subcircuit.name, Problem::Failure, text);
        }
        if let Some(evidence) = found_evidence(model, &definition) {
            return evidence;
        }
        // A name no library defines is still sound when it is the device's
        // generic card, `NPN` on a bipolar: the engine runs the standard
        // defaults under it.
        let generic = component
            .generic_family()
            .is_some_and(|family| family.model_name().eq_ignore_ascii_case(&definition.name));
        if generic {
            return ComponentModelEvidence::resolved(definition.name);
        }
        let text = unfound_model_text(model, &definition.name, definition.named.as_deref());
        return ComponentModelEvidence::failed(definition.name, Problem::Failure, text);
    }

    // A device the standard defaults would misdescribe cannot run until a
    // model is chosen for it, and the row says why.
    if let Some(rspice_design::schematic::component::UnchosenModel::MustBeChosen(requirement)) =
        component.unchosen_model()
    {
        return ComponentModelEvidence {
            model: None,
            problem: Some((Problem::Failure, model_required_text(requirement))),
        };
    }

    // A native device, a bare device that runs its family's standard
    // defaults, or one whose model card the netlister writes from the
    // instance itself: there is no model to name.
    ComponentModelEvidence {
        model: None,
        problem: None,
    }
}

/// What a run reads for `definition` from the project's model files, and
/// what is wrong with it; `None` when it finds it in none of them.
///
/// The copy a run reads is the first in lookup order, so a name two
/// libraries define is not ambiguous: it reads as the first.
fn found_evidence(model: &Model, definition: &PartDefinition) -> Option<ComponentModelEvidence> {
    let library = model.library_defining(definition)?;
    let evidence = match definition.kind {
        DefinitionKind::Model => {
            bindable_model_evidence(library, &library.bindable_model(&definition.name)?)
        }
        DefinitionKind::Subcircuit => {
            ComponentModelEvidence::resolved(&model.subcircuit_defining(definition)?.name)
        }
    };
    Some(match definition.named.as_deref() {
        Some(named) if evidence.problem.is_none() && !named.eq_ignore_ascii_case(&library.name) => {
            let text = read_elsewhere_text(model, &definition.name, named, &library.name);
            ComponentModelEvidence {
                problem: Some((Problem::Warning, text)),
                ..evidence
            }
        }
        _ => evidence,
    })
}

/// What a part that is an instance of a model file's subcircuit or card
/// runs, as a subcircuit placed from its file and a symbol made for one are.
/// `None` when no model file the test reads has the name but the part's own
/// cell may: a cell of the project is written with the file it names, whose
/// definitions outside every section a run reads, or with a drawing's text.
fn file_part_evidence(
    model: &Model,
    binding: &LibraryCellInstance,
    definition: PartDefinition,
) -> Option<ComponentModelEvidence> {
    if let Some(evidence) = found_evidence(model, &definition) {
        return Some(evidence);
    }
    let name = &definition.name;
    let named = definition.named.as_deref();
    if !model.placed_from_a_model_file(binding) {
        let catalog = model.parts_index();
        match copy_spoken_of(&copies(&catalog, name), named) {
            Some(copy) if copy.section.is_some() => {}
            Some(_) => return None,
            // Made for a subcircuit of a file the project has since dropped.
            None if named.is_some() => {
                let text = format!(
                    "No model file of the project defines {name}. A run finds it only if the \
                     file this part was made from still defines it outside every section."
                );
                return Some(ComponentModelEvidence::failed(name, Problem::Warning, text));
            }
            None => return None,
        }
    }
    let text = unfound_model_text(model, name, named);
    Some(ComponentModelEvidence::failed(name, Problem::Failure, text))
}

/// The parts index's copies of `name` in the project's model files, in
/// lookup order.
fn copies<'a>(catalog: &'a Catalog, name: &str) -> Vec<&'a PartRow> {
    catalog
        .parts
        .iter()
        .filter(|part| {
            matches!(part.source, SourceKey::File(_)) && part.name.eq_ignore_ascii_case(name)
        })
        .collect()
}

/// The file `library` is, as the Models page names it.
fn file_named(catalog: &Catalog, library: &str) -> String {
    catalog
        .sources
        .iter()
        .find(|source| matches!(&source.key, SourceKey::File(file) if file == library))
        .map_or_else(|| library.to_owned(), |source| source.name.clone())
}

/// The one of `copies` a part that names the file `named` is told about:
/// the copy in that file, else the first in lookup order.
fn copy_spoken_of<'a>(copies: &[&'a PartRow], named: Option<&str>) -> Option<&'a PartRow> {
    copies
        .iter()
        .find(|part| {
            named.is_some_and(|named| {
                part.library
                    .as_deref()
                    .is_some_and(|library| library.eq_ignore_ascii_case(named))
            })
        })
        .or_else(|| copies.first())
        .copied()
}

/// Why a run finds no copy of `name` in what the test reads, in the words
/// Choose model… uses: the section or the file that holds it is not read,
/// or no model file of the project defines it. The copy in `named`, the
/// file the part names, is the one spoken of when it has one.
fn unfound_model_text(model: &Model, name: &str, named: Option<&str>) -> String {
    let catalog = model.parts_index();
    let Some(part) = copy_spoken_of(&copies(&catalog, name), named) else {
        return format!("No model file of the project defines {name}, so a run cannot find it.");
    };
    let library = part.library.as_deref().unwrap_or_default();
    if !crate::state::model_library::reads_model_file(&model.sim_setup.model_file_choices, library)
    {
        return format!(
            "The test does not read {}, which holds {}, so a run will not find it until that \
             file is chosen on Simulate.",
            part.source_name, part.name
        );
    }
    match part.section.as_deref() {
        Some(section) => format!(
            "The test does not read section {section}, which holds {}, so a run will not find \
             it until that section is chosen on Simulate.",
            part.name
        ),
        None => format!("No section the test reads defines {name}, so a run cannot find it."),
    }
}

/// Why a run reads the copy of `name` in `found` though the part names the
/// file `named`: that file holds it only in a section the test does not
/// read, or not at all.
fn read_elsewhere_text(model: &Model, name: &str, named: &str, found: &str) -> String {
    let catalog = model.parts_index();
    let found = file_named(&catalog, found);
    let held = copies(&catalog, name).into_iter().find(|part| {
        part.library
            .as_deref()
            .is_some_and(|library| library.eq_ignore_ascii_case(named))
    });
    match held.and_then(|part| part.section.as_deref().map(|section| (part, section))) {
        Some((part, section)) => format!(
            "The test does not read section {section} of {}, which holds {}, so a run reads the \
             copy in {found}.",
            part.source_name, part.name
        ),
        None => format!(
            "{} does not define {name}, so a run reads the copy in {found}.",
            file_named(&catalog, named)
        ),
    }
}

/// Why a device with no model needs one, as a sentence: "A zener diode needs
/// a model, because the standard SPICE diode has no breakdown voltage."
fn model_required_text(
    requirement: rspice_design::schematic::component::ModelRequirement,
) -> String {
    let device = requirement.device();
    let mut chars = device.chars();
    let device = chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect::<String>())
        .unwrap_or_default();
    format!("{device} needs a model, because {}.", requirement.reason())
}

/// A binned family is as sound as its least sound bin, since the instance's
/// geometry may select any of them.
fn bindable_model_evidence(
    library: &crate::state::model_library::ModelLibrary,
    model: &crate::state::model_library::BindableModel<'_>,
) -> ComponentModelEvidence {
    match model {
        crate::state::model_library::BindableModel::Card(card) => {
            catalog_model_evidence(library, card)
        }
        // The instance binds the family, so the family is what the row names;
        // the bin at fault is named in the problem.
        crate::state::model_library::BindableModel::Family(family) => family
            .bins
            .iter()
            .find_map(|bin| {
                let (problem, text) = catalog_model_evidence(library, bin).problem?;
                let text = if text.contains(bin.name.as_str()) {
                    text
                } else {
                    format!("{text} (bin {})", bin.name)
                };
                Some(ComponentModelEvidence::failed(family.name, problem, text))
            })
            .unwrap_or_else(|| ComponentModelEvidence::resolved(family.name.to_owned())),
    }
}

fn catalog_model_evidence(
    library: &crate::state::model_library::ModelLibrary,
    model: &crate::state::model_library::DeviceModel,
) -> ComponentModelEvidence {
    let external = library.root_path.is_some() || model.file_path.is_some();
    if !external {
        return ComponentModelEvidence::resolved(model.name.clone());
    }

    let source = model.file_path.as_deref().or(library.root_path.as_deref());
    let recorded = library.root_path.as_ref().and_then(|_| {
        source.and_then(|source| library.source_closure.iter().find(|pin| pin.path == source))
    });
    match (source, recorded) {
        (Some(_), Some(_)) => ComponentModelEvidence::resolved(model.name.clone()),
        (Some(source), None) => {
            let text = format!(
                "Model file {} is not one of library {}'s files",
                display_source_path(source),
                library.name
            );
            ComponentModelEvidence::failed(model.name.clone(), Problem::Failure, text)
        }
        (None, _) => {
            let text = format!(
                "Library {} does not say which file holds {}",
                library.name, model.name
            );
            ComponentModelEvidence::failed(model.name.clone(), Problem::Failure, text)
        }
    }
}

#[cfg(test)]
mod tests;
