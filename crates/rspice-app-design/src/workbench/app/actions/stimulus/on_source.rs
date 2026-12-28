//! The verbs that act on the placed sources selected on the drawing: Use
//! stimulus, Open in Stimulus Library, Make local copy and Save as stimulus;
//! and Place, which puts a new source down.
//!
//! The schematic's menu, the menu bar and the palette offer the four verbs
//! on the same selection, so this is the one place that says which sources a
//! verb acts on, whether it can act and why not, and what it does. Use and
//! Make local copy are the model's own transactions ([`Model::use_stimulus`],
//! [`Model::make_local_copies`]): one undo step however many sources they
//! take, and one sentence wherever they are asked for.

use super::selected;
use crate::state::stimulus_library::definition::StimulusKind;
use crate::state::stimulus_library::follow::Drive;
use crate::workbench::app::dialogs::stimulus_link::{
    DELETED_STIMULUS_SAVE_REFUSAL, StimulusLinkDialogState, StimulusLinkMode, open_stimulus_link,
    open_stimulus_use, show_stimulus_definition,
};
use crate::workbench::app_state::Model;
use crate::workbench::state::WorkbenchSession;

/// A verb on the selected sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SourceVerb {
    /// Make the sources follow a stimulus the reader picks.
    Use,
    /// Show the stimulus the sources follow in the Stimulus Library.
    Open,
    /// Give each source that follows a stimulus its values as its own.
    MakeLocalCopy,
    /// Make a stimulus of one source's drive, and have the source follow it.
    Save,
}

/// Why a verb cannot act on the selected sources now, read from what the
/// sources are: each verb says what stands in its own way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SourceVerbRefusal {
    /// The drawing in front is no schematic or testbench in Design.
    NoDrawing,
    /// Nothing selected, or something selected that is not an independent
    /// source.
    NoSource,
    /// Save as stimulus makes one stimulus, from one source.
    SeveralSources,
    /// The selection holds voltage and current sources.
    MixedQuantities,
    /// The library holds no stimulus of the sources' quantity.
    NoStimulusOf(StimulusKind),
    /// The one selected source has values of its own.
    OwnValues,
    /// The one selected source already has values of its own, so there is
    /// nothing to copy.
    AlreadyLocal,
    /// None of the selected sources follows a stimulus.
    NoneFollows,
    /// The selected source follows a stimulus the project no longer has.
    StimulusGone,
    /// The selected source follows a stimulus the project no longer has, so
    /// it drives nothing that could be saved.
    NothingToSave,
    /// The selected sources follow different stimuli.
    DifferentStimuli,
    /// The drawing in front refuses edits.
    ReadOnly,
}

impl SourceVerbRefusal {
    /// The reason as a command's unavailable state completes it.
    #[must_use]
    pub(crate) const fn reason(self) -> &'static str {
        match self {
            Self::NoDrawing => "select a source on a schematic in Design",
            Self::NoSource => "select an independent source",
            Self::SeveralSources => "select one source; a stimulus is saved from one",
            Self::MixedQuantities => {
                "the selection holds voltage and current sources; select sources of one quantity"
            }
            Self::NoStimulusOf(StimulusKind::Voltage) => {
                "this project has no voltage stimulus yet; save a voltage source as one first"
            }
            Self::NoStimulusOf(StimulusKind::Current) => {
                "this project has no current stimulus yet; save a current source as one first"
            }
            Self::OwnValues => "the selected source has values of its own and follows no stimulus",
            Self::AlreadyLocal => "the selected source already has values of its own",
            Self::NoneFollows => "none of the selected sources follows a stimulus",
            Self::StimulusGone => {
                "the selected source follows a stimulus the project no longer has"
            }
            Self::NothingToSave => {
                "the selected source follows a deleted stimulus and has no waveform to save"
            }
            Self::DifferentStimuli => "the selected sources follow different stimuli",
            Self::ReadOnly => "the active schematic is read-only",
        }
    }

    /// The reason as a sentence of its own, for a menu row's tooltip.
    #[must_use]
    pub(crate) const fn sentence(self) -> &'static str {
        match self {
            Self::NoDrawing => "Select a source on a schematic in Design",
            Self::NoSource => "Select an independent source",
            Self::SeveralSources => "Select one source; a stimulus is saved from one",
            Self::MixedQuantities => {
                "The selection holds voltage and current sources; a stimulus drives one \
                 quantity, so select only voltage sources or only current sources"
            }
            Self::NoStimulusOf(StimulusKind::Voltage) => {
                "This project has no voltage stimulus yet; save a voltage source as one first"
            }
            Self::NoStimulusOf(StimulusKind::Current) => {
                "This project has no current stimulus yet; save a current source as one first"
            }
            Self::OwnValues => "This source has values of its own and follows no stimulus",
            Self::AlreadyLocal => "This source already has values of its own",
            Self::NoneFollows => "None of the selected sources follows a stimulus",
            Self::StimulusGone => "This source follows a stimulus the project no longer has",
            Self::NothingToSave => DELETED_STIMULUS_SAVE_REFUSAL,
            Self::DifferentStimuli => {
                "The selected sources follow different stimuli; select the sources of one to \
                 open it"
            }
            Self::ReadOnly => {
                "The active schematic is read-only; open an editable view of it to change \
                 these sources"
            }
        }
    }
}

/// The independent sources the verbs act on, in drawing order: every part
/// selected on the drawing in front, when each one is an independent source
/// (wires and labels picked up with them do not count). Empty when anything
/// else is selected, or nothing is.
#[must_use]
pub(crate) fn selected_sources(model: &Model) -> Vec<&crate::state::Component> {
    let selection = &model.schematic.session.editor.selection;
    let parts: Vec<_> = model
        .schematic
        .document()
        .components
        .iter()
        .filter(|component| selection.has_component(component.id))
        .collect();
    let every_one_a_source = parts.iter().all(|component| {
        crate::simulation::stimulus_realize::is_independent_source(component.kind)
    });
    if every_one_a_source {
        parts
    } else {
        Vec::new()
    }
}

/// The names of the stimuli the selected sources follow, each once, while
/// the library holds them.
fn followed(model: &Model) -> Vec<&str> {
    let library = &model.workspace.content.stimulus_library;
    let mut names: Vec<&str> = Vec::new();
    for source in selected_sources(model) {
        if let Some(stimulus) = library.drive_of(source).stimulus()
            && !names.contains(&stimulus.name())
        {
            names.push(stimulus.name());
        }
    }
    names
}

/// The ids of the selected sources that follow a stimulus, whether or not
/// the library still holds it: each can be given values of its own.
fn followers(model: &Model) -> Vec<u64> {
    selected_sources(model)
        .into_iter()
        .filter(|source| source.follows.is_some())
        .map(|source| source.id)
        .collect()
}

/// Whether a menu that leaves out what could never apply lists `verb` for
/// the selection: every verb needs independent sources selected; Save as
/// stimulus, one of them; Make local copy, one that follows a stimulus; Open,
/// one that follows a stimulus the library holds.
#[must_use]
pub(crate) fn offered(verb: SourceVerb, model: &Model) -> bool {
    let sources = selected_sources(model);
    if sources.is_empty() {
        return false;
    }
    match verb {
        SourceVerb::MakeLocalCopy => !followers(model).is_empty(),
        SourceVerb::Open => !followed(model).is_empty(),
        SourceVerb::Save => sources.len() == 1,
        SourceVerb::Use => true,
    }
}

/// Why `verb` cannot act on the selection now, `None` when it can.
#[must_use]
pub(crate) fn refusal(verb: SourceVerb, model: &Model) -> Option<SourceVerbRefusal> {
    let sources = selected_sources(model);
    let Some(&first) = sources.first() else {
        return Some(SourceVerbRefusal::NoSource);
    };
    let library = &model.workspace.content.stimulus_library;
    let edits = || {
        model
            .schematic_edit_read_only()
            .then_some(SourceVerbRefusal::ReadOnly)
    };
    match verb {
        SourceVerb::Use => {
            let quantities: Vec<_> = sources
                .iter()
                .filter_map(|source| StimulusKind::of(source.kind))
                .collect();
            let Some(&quantity) = quantities.first() else {
                return Some(SourceVerbRefusal::NoSource);
            };
            if quantities.iter().any(|other| *other != quantity) {
                return Some(SourceVerbRefusal::MixedQuantities);
            }
            if !library
                .definitions()
                .iter()
                .any(|stimulus| stimulus.kind() == quantity)
            {
                return Some(SourceVerbRefusal::NoStimulusOf(quantity));
            }
            edits()
        }
        SourceVerb::Save => {
            if sources.len() > 1 {
                Some(SourceVerbRefusal::SeveralSources)
            } else if matches!(library.drive_of(first), Drive::Missing(_)) {
                Some(SourceVerbRefusal::NothingToSave)
            } else {
                edits()
            }
        }
        SourceVerb::MakeLocalCopy => {
            if !followers(model).is_empty() {
                edits()
            } else if sources.len() == 1 {
                Some(SourceVerbRefusal::AlreadyLocal)
            } else {
                Some(SourceVerbRefusal::NoneFollows)
            }
        }
        SourceVerb::Open => match followed(model).len() {
            1 => None,
            0 if sources.len() > 1 => Some(SourceVerbRefusal::NoneFollows),
            0 if matches!(library.drive_of(first), Drive::Missing(_)) => {
                Some(SourceVerbRefusal::StimulusGone)
            }
            0 => Some(SourceVerbRefusal::OwnValues),
            _ => Some(SourceVerbRefusal::DifferentStimuli),
        },
    }
}

/// Take `verb` on the selected sources, through the entry point Component
/// Properties uses for it. Returns what the status line says, if anything;
/// a refusal is the error.
pub(crate) fn take(
    verb: SourceVerb,
    link: &mut StimulusLinkDialogState,
    open: &mut Option<String>,
    model: &mut Model,
    wb: &mut WorkbenchSession,
) -> Result<Option<String>, String> {
    let sources: Vec<u64> = selected_sources(model)
        .into_iter()
        .map(|source| source.id)
        .collect();
    let Some(&lead) = sources.first() else {
        return Ok(None);
    };
    match verb {
        SourceVerb::Use => open_stimulus_use(link, model, &sources).map(|()| None),
        SourceVerb::Save => {
            open_stimulus_link(link, model, lead, StimulusLinkMode::Save).map(|()| None)
        }
        SourceVerb::MakeLocalCopy => {
            let followers = followers(model);
            model.make_local_copies(&followers).map(Some)
        }
        SourceVerb::Open => {
            let name = followed(model).first().map(|name| (*name).to_owned());
            if let Some(name) = name {
                show_stimulus_definition(open, wb, &name);
            }
            Ok(None)
        }
    }
}

/// Give one follower its stimulus's values as its own, and say what
/// happened where the reader is looking.
pub(crate) fn make_local_copy(model: &mut Model, wb: &mut WorkbenchSession, component_id: u64) {
    match model.make_local_copy(component_id) {
        Ok(line) => super::report(model, wb, line),
        Err(refusal) => model.report_failure(LOCAL_COPY_NOT_MADE, refusal),
    }
}

/// The title of the notice a local copy refused on the press raises: what
/// only the disk shows, such as a data file that is not there.
pub(crate) const LOCAL_COPY_NOT_MADE: &str = "Local copy not made";

/// Say why `verb` did not act. Each verb's control is greyed with what the
/// selection shows; a local copy is refused after that only for what the
/// disk shows, which a notice says. Any other refusal goes to the status
/// line.
pub(crate) fn say_refusal(
    model: &mut Model,
    wb: &mut WorkbenchSession,
    verb: SourceVerb,
    refusal: String,
) {
    if verb == SourceVerb::MakeLocalCopy {
        model.report_failure(LOCAL_COPY_NOT_MADE, refusal);
    } else {
        wb.prompt_warning(refusal);
    }
}

/// Arm the next placement with the selected stimulus.
pub fn place_selected_definition(
    selection: Option<&str>,
    model: &mut Model,
    wb: &mut WorkbenchSession,
) {
    let Some(name) = selected(selection, model) else {
        return;
    };
    if let Err(refusal) = crate::workbench::app::arm_placement_from_definition(model, wb, &name) {
        wb.prompt_warning(refusal);
    }
}
