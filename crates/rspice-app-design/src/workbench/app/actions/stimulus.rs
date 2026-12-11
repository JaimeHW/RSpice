//! The stimulus verbs.
//!
//! Four parts. [`library`] acts on the project's stimuli, each change one
//! step of the project's Undo: New, Duplicate, Delete, Rename and field
//! edits; [`file_import`] reads a picked file into one beside the window.
//! [`on_source`] acts on the selected sources: Use, Make local copy, Save as
//! stimulus and Open, and Place puts a new one down. [`exchange`] carries
//! stimuli between projects: Import, Export, Copy from another project, and
//! the stimuli a pasted source brings. All are
//! reached from the toolbar, the command palette, menus and
//! keyboard chords, which is why they live here rather than inside a painted
//! button: a verb that only existed inside a button would be a verb the
//! palette could not find.
//!
//! What both halves read — who uses a stimulus, and what the engine contract
//! says about one — is here.

use crate::diagnostics::{LogSeverity, LogSource};
use crate::properties::PropertyEditorSchema;
use crate::state::stimulus_library::definition::{StimulusDefinition, StimulusId};
use crate::workbench::app_state::Model;
use crate::workbench::state::WorkbenchSession;

pub(crate) mod exchange;
mod file_import;
mod library;
pub(crate) mod on_source;
#[cfg(test)]
mod tests;

pub use exchange::{copied_in, followed_stimuli};
pub(crate) use file_import::start_import;
pub use file_import::{ImportInto, StimulusImport, importing, poll_imports};
pub use library::{
    DELETE_CHOSEN, DELETE_IN_USE, DeleteQuestion, commit_field, commit_pending_field,
    delete_question, edit_family, edit_field, edit_name,
};
pub(crate) use library::{
    LibraryParts, chosen_stimuli, copy_stimuli, delete_definitions, duplicate_definitions,
    edit_kind, kind_refusal, new_definition, paste_stimuli, rename_stimulus, request_delete,
    stored_data_file,
};
pub(crate) use on_source::make_local_copy;
pub use on_source::place_selected_definition;

/// Say what a stimulus verb did: on the status line, the one place a result
/// is read, and as a line of the console's history.
pub(crate) fn report(model: &mut Model, wb: &mut WorkbenchSession, line: String) {
    model.record(LogSeverity::Info, LogSource::Studio, line.clone());
    wb.prompt(line);
}

/// What the engine contract says about one record, read by the rules a run
/// of the project reads the card by: the dialect, and which simulator the
/// project's decks were written for.
///
/// The instrument, the list's marks and the Problems page read the same
/// function, so none of them can disagree with another about a stimulus.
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
