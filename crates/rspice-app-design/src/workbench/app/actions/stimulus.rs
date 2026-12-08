//! The stimulus verbs.
//!
//! Three parts. [`library`] acts on the project's stimuli, each change one
//! step of the project's Undo: New, Duplicate, Delete, Rename and field
//! edits. [`on_source`]
//! acts on a placed source: Use, Make local copy, Save as stimulus, Place and
//! Show. [`exchange`] carries stimuli between projects: Import, Export, Copy
//! from another project, and the stimuli a pasted source brings. All are
//! reached from the toolbar, the command palette, menus and
//! keyboard chords, which is why they live here rather than inside a painted
//! button: a verb that only existed inside a button would be a verb the
//! palette could not find.
//!
//! What both halves read — who uses a stimulus, and what the engine contract
//! says about one — is here.

use std::collections::HashMap;

use crate::properties::PropertyEditorSchema;
use crate::state::stimulus_library::definition::{StimulusDefinition, StimulusId};
use crate::workbench::app_state::Model;

pub(crate) mod exchange;
mod library;
mod on_source;
#[cfg(test)]
mod tests;

pub use exchange::{copied_in, followed_stimuli};
pub use library::{
    DELETE_CHOSEN, DELETE_IN_USE, DeleteQuestion, commit_field, commit_pending_field,
    delete_question, edit_family, edit_field, edit_name,
};
pub(crate) use library::{
    delete_definition, duplicate_definition, edit_kind, import_data_file, import_points,
    new_definition, request_delete, stored_data_file, validate_library,
};
pub use on_source::place_selected_definition;
pub(crate) use on_source::{
    link_selected_source, make_local_copy, make_selected_source_local,
    open_selected_source_stimulus, show_user_on_schematic, source_verb_refusal,
};

/// What the engine contract says about one record.
///
/// The audit strip and the library-wide check read the same function, so the
/// tally a console line reports cannot disagree with the verdict the
/// instrument is showing.
pub(crate) fn contract_findings(
    registry: &PropertyEditorSchema,
    record: &StimulusDefinition,
) -> Vec<crate::state::SourceContractFinding> {
    contract_findings_under(
        registry,
        record,
        rspice_core::netlist::SourceRules::default(),
    )
}

/// [`contract_findings`] read by the rules a run of the project reads the
/// card by: the dialect, and which simulator the project's decks were
/// written for.
pub(crate) fn contract_findings_under(
    registry: &PropertyEditorSchema,
    record: &StimulusDefinition,
    rules: rspice_core::netlist::SourceRules,
) -> Vec<crate::state::SourceContractFinding> {
    use crate::state::property_types::{SourceFields, source_contract_findings};

    let component = record.transient_component();
    let Some(sheet) = registry.get(component.kind) else {
        return Vec::new();
    };
    let values =
        crate::properties::property_bridge::collect_properties_from_component(&component, registry);
    let params = crate::state::parse_params_string(&component.params);
    let primary = crate::properties::property_bridge::get_primary_property_name(component.kind);
    let fields = SourceFields::new(&values, sheet, &params)
        .with_primary(primary, &component.value)
        .with_rules(rules);
    source_contract_findings(component.kind, &fields)
}

/// Every placed source the open test's design reaches that follows one
/// stimulus: the answer to "what does this run read".
///
/// The design rather than the open sheet, because that is what the run builds:
/// a stimulus followed inside a child master is a real use, and a stimulus two
/// instances of one master reach is used twice. The walk is
/// [`Model::test_excitations`] — the same reading Simulate ▸ Stimuli lists —
/// so the instrument's count, the inspector's cards and that list cannot
/// disagree about who follows what.
/// The answer across every cell view of the project, whether the plan reaches
/// it or not, is [`Model::stimulus_users`].
#[must_use]
pub(crate) fn design_users(model: &Model, name: &str) -> Vec<StimulusUser> {
    let Some(id) = stimulus_named(model, name) else {
        return Vec::new();
    };
    let (sources, _) = model.test_excitations();
    sources
        .into_iter()
        .filter(|source| source.follows.stimulus() == Some(id))
        .map(|source| StimulusUser {
            on_this_sheet: crate::workbench::app::actions::reveal::reaches_in(
                model,
                source.occurrence.as_ref(),
            ),
            occurrence: source.occurrence_label(),
            source,
        })
        .collect()
}

/// The sources the open test drives with `stimulus` by its own choice, by
/// their names now: uses of the stimulus beside the sources that follow it.
#[must_use]
pub(crate) fn chosen_in_this_test(model: &Model, stimulus: StimulusId) -> Vec<String> {
    model
        .open_test_choices()
        .iter()
        .filter(|choice| choice.stimulus == stimulus)
        .map(|choice| model.choice_names(choice).0)
        .collect()
}

/// Each test that drives sources with `stimulus` by its own choice, open or
/// not, with the sentence that names it and them: what the Used by list says
/// of a test, as the delete confirmation does.
#[must_use]
pub(crate) fn tests_choosing(
    model: &Model,
    stimulus: StimulusId,
) -> Vec<(crate::product::SimulationPlanId, String)> {
    model
        .tests_choosing(stimulus)
        .into_iter()
        .map(|choosing| (choosing.test, library::choosing_sentence(&choosing)))
        .collect()
}

/// One placed source that follows the stimulus a surface is showing.
///
/// It carries the walk's own row rather than a copy of its fields, so a surface
/// that needs the terminals, the key figure or the analyses reading it takes
/// them from the list the run was built from.
#[derive(Debug, Clone)]
pub struct StimulusUser {
    /// The row [`design_users`] resolved this from.
    pub source: crate::simulation::placed_sources::PlacedSource,
    /// Whether the buffer on screen is the one this instance is drawn in, and
    /// therefore whether the verbs that edit it can reach it at all.
    pub on_this_sheet: bool,
    /// The occurrence the run reaches it through, as a column states it.
    pub occurrence: String,
}

/// How many uses each stimulus has in the project: the sources that follow
/// it, and the sources tests drive with it.
///
/// One pass for the whole library rather than a search per row: a browser
/// listing fourteen stimuli would otherwise read the project fourteen times
/// for one number per row. Every cell view and every test counts, whether
/// the active plan reaches it or not, because that is what a change to the
/// stimulus reaches.
#[must_use]
pub(crate) fn project_use_tally(model: &Model) -> HashMap<String, UseTally> {
    let library = &model.workspace.content.stimulus_library;
    let mut tally: HashMap<String, UseTally> = HashMap::new();
    for definition in library.definitions() {
        let uses = model.stimulus_uses(definition.id());
        if uses.is_empty() {
            continue;
        }
        let entry = tally.entry(definition.name().to_owned()).or_default();
        entry.users = uses.count();
        entry.references = uses
            .followers
            .into_iter()
            .map(|user| user.reference)
            .chain(uses.tests.into_iter().flat_map(|choosing| choosing.sources))
            .collect();
    }
    tally
}

/// What one stimulus's users amount to, for a row that has space for one
/// number and a filter that searches for a second thing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct UseTally {
    /// How many uses: placed sources that follow this stimulus, and sources
    /// a test drives with it.
    pub users: usize,
    /// The name of each source using it, so a browser can answer a filter
    /// naming an instance without reading the project once per row.
    pub references: Vec<String>,
}

/// Whether anything the active plan reaches follows the selected stimulus.
#[must_use]
pub(crate) fn selected_definition_has_user(selection: Option<&str>, model: &Model) -> bool {
    selection.is_some_and(|name| !design_users(model, name).is_empty())
}

/// The stimulus the library browser is on, by the name the library spells.
fn selected(selection: Option<&str>, model: &Model) -> Option<String> {
    let name = selection?;
    model
        .workspace
        .content
        .stimulus_library
        .by_name(name)
        .map(|definition| definition.name().to_owned())
}

/// The id of the stimulus of that name.
fn stimulus_named(model: &Model, name: &str) -> Option<StimulusId> {
    model
        .workspace
        .content
        .stimulus_library
        .by_name(name)
        .map(StimulusDefinition::id)
}
