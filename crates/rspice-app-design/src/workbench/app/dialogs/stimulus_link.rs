//! Linking a placed source to the project's stimulus library.
//!
//! Two directions, one transaction, one shell. Using a stimulus makes the
//! instance follow it; saving stores the instance's waveform as a stimulus and
//! makes the instance follow that. Both are one edit of one component against
//! one library, and both have to show the reader the same three things before
//! they commit — which instance, which line, and what the line becomes — so
//! the header, the pane split and the fact rows live in [`shell`] and are
//! called twice. The two bodies differ enough to be their own files: one is a
//! library to choose from, the other a record to author.
//!
//! Nothing here decides a refusal. `use_on`, `refusal_for` and `extract_from`
//! are the model's, the line comes from the netlist generator through
//! `stimulus_realize`, and every curve is drawn by
//! [`crate::properties::source_preview`] — the same painter the component
//! editor's evidence pane uses, because this dialog draws the same source.
//!
//! **Using a stimulus of another type re-places the instance.** Type is
//! waveform shape and it is spelled as a `ComponentType`, so a `SIN` stimulus
//! on a `PULSE` source is a new component type, symbol and property sheet. It
//! is performed as the narrowest possible re-type in one transaction
//! ([`Model::use_stimulus`]). Every independent source shares one terminal
//! geometry (`component_type::geometry`: `+` at `(0, -20)`, `-` at `(0, 20)`),
//! so both terminals stay exactly where they were and every attached conductor
//! keeps its net; undo restores the old type and values together because the
//! whole thing is one entry.

mod extract;
mod shell;
pub mod use_stimulus;

use egui::Context;

use crate::simulation::stimulus_realize::{self, PreviewTiming};
use crate::state::Component;
use crate::state::stimulus_library::definition::{
    StimulusDefinition, StimulusDefinitionError, StimulusFamily,
};
use crate::state::stimulus_library::follow::Drive;
use crate::workbench::app_state::Model;
use crate::workbench::state::{WorkbenchSession, Workspace};

use shell::MiniCache;

/// Which direction the dialog is open in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum StimulusLinkMode {
    /// Make the instance follow a stimulus.
    #[default]
    Use,
    /// Save the instance's waveform as a stimulus the instance then follows.
    Save,
}

/// One open link transaction over one placed source.
///
/// The instance's identity, card, nets and library standing are captured when
/// the dialog opens rather than resolved per frame: resolving the nets walks
/// the sheet, and the dialog is modal, so nothing can move underneath it while
/// it is up.
#[derive(Debug, Clone)]
pub struct StimulusLinkDialogState {
    pub open: bool,
    mode: StimulusLinkMode,
    component_id: u64,
    reference: String,
    /// What the instance follows now, in the header's words.
    pub chip: String,
    /// Whether it follows a stimulus the project no longer has, which is the
    /// one standing the header marks.
    pub missing: bool,
    card: String,
    nets: [String; 2],
    timing: PreviewTiming,
    /// Use: the stimulus the reader has picked.
    pub pick: Option<String>,
    /// Use: what the reader has typed into the list filter.
    filter: String,
    /// Save: the name and purpose being authored.
    pub name: String,
    pub purpose: String,
    /// Save: whether the generated name is still the untouched suggestion
    /// and should be offered whole to the first keystroke.
    select_name: bool,
    /// The refusal the last commit attempt produced.
    error: Option<String>,
    /// Every definition's list mini, evaluated once each while this dialog is
    /// open. See [`crate::properties::source_preview::ensure_minis`].
    minis: MiniCache,
}

impl Default for StimulusLinkDialogState {
    fn default() -> Self {
        Self {
            open: false,
            mode: StimulusLinkMode::default(),
            component_id: 0,
            reference: String::new(),
            chip: String::new(),
            missing: false,
            card: String::new(),
            nets: [String::new(), String::new()],
            timing: PreviewTiming::default(),
            pick: None,
            filter: String::new(),
            name: String::new(),
            purpose: String::new(),
            select_name: false,
            error: None,
            minis: MiniCache::new(),
        }
    }
}

impl StimulusLinkDialogState {
    pub(crate) fn close(&mut self) {
        *self = Self::default();
    }
}

/// Whether one instance can be linked at all: an editable independent source.
fn stimulus_link_target(model: &Model, component_id: u64) -> Option<&Component> {
    if model.schematic_edit_read_only() {
        return None;
    }
    model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == component_id)
        .filter(|component| stimulus_realize::is_independent_source(component.kind))
}

/// Open the dialog over one placed source.
///
/// Returns the sentence to show the reader when it refuses, so the surface
/// that asked states it where they are looking.
pub fn open_stimulus_link(
    link: &mut StimulusLinkDialogState,
    model: &Model,
    component_id: u64,
    mode: StimulusLinkMode,
) -> Result<(), String> {
    let Some(component) = stimulus_link_target(model, component_id) else {
        return Err(
            "Select one independent source on an editable sheet to link it to the stimulus \
             library."
                .to_owned(),
        );
    };
    if mode == StimulusLinkMode::Use && model.workspace.content.stimulus_library.is_empty() {
        return Err(
            "This project has no stimuli yet. Save this source as one first, or author one in \
             the Stimulus Library workspace."
                .to_owned(),
        );
    }
    let component = component.clone();
    let library = &model.workspace.content.stimulus_library;
    let nets = instance_nets(model, component_id);
    let card = stimulus_realize::stated_card_text(
        &component,
        [nets[0].as_str(), nets[1].as_str()],
        library,
    )
    .unwrap_or_else(|errors| errors.join("; "));
    let reference = component.spice_instance_name();
    let name = format!(
        "{}_{}",
        reference.to_lowercase(),
        family_stem(&component).unwrap_or("stimulus")
    );
    // The stimulus the instance already follows; otherwise the first one
    // whose drive this local source already carries, which is what a reader
    // saving and then using almost always means.
    let drive = library.drive_of(&component);
    let pick = drive
        .stimulus()
        .map(|stimulus| stimulus.name().to_owned())
        .or_else(|| first_equal_definition(model, &component));
    let (chip, missing) = match drive {
        Drive::Local => ("local".to_owned(), false),
        Drive::Follows(stimulus) => (format!("follows {}", stimulus.name()), false),
        Drive::Missing(_) => ("follows a deleted stimulus".to_owned(), true),
    };

    *link = StimulusLinkDialogState {
        open: true,
        mode,
        component_id,
        chip,
        missing,
        reference,
        card,
        nets,
        timing: crate::workbench::app::actions::property_edit::stimulus_preview_timing(model),
        pick,
        name,
        select_name: true,
        ..StimulusLinkDialogState::default()
    };
    Ok(())
}

/// The stimulus a local source's own drive already equals, if the library
/// holds one. It is the pick a reader almost always wants when the source
/// follows nothing.
fn first_equal_definition(model: &Model, component: &Component) -> Option<String> {
    let library = &model.workspace.content.stimulus_library;
    library
        .definitions()
        .iter()
        .find(|definition| {
            let driven = definition.drive_onto(component);
            definition.component_type() == component.kind
                && driven.value.trim() == component.value.trim()
                && crate::state::parse_params_string(&driven.params)
                    == crate::state::parse_params_string(&component.params)
        })
        .map(|definition| definition.name().to_owned())
}

/// The family's name fragment, taken from the keyword the card carries so the
/// generated name and the card cannot disagree about what this source is.
fn family_stem(component: &Component) -> Option<&'static str> {
    Some(match StimulusFamily::of(component.kind)? {
        StimulusFamily::Dc => "dc",
        StimulusFamily::Pulse => "pulse",
        StimulusFamily::Sin => "sin",
        StimulusFamily::Pwl => "pwl",
        StimulusFamily::PwlFile => "pwl_file",
        StimulusFamily::Exp => "exp",
        StimulusFamily::Sffm => "sffm",
        StimulusFamily::Am => "am",
        StimulusFamily::Pat => "pat",
        StimulusFamily::Trnoise => "trnoise",
        StimulusFamily::Trrandom => "trrandom",
    })
}

/// The two nets this instance sits across, as the deck spells them.
///
/// Read through the same walk the Excitations page reads, so the card in the
/// dialog header is the card in the deck. A source whose terminals are not
/// both wired has no net names to show, and the detached pair the preview
/// bridge uses stands in — the card's shape is what the reader is here for.
fn instance_nets(model: &Model, component_id: u64) -> [String; 2] {
    let detached = || {
        [
            stimulus_realize::DETACHED_NETS[0].to_owned(),
            stimulus_realize::DETACHED_NETS[1].to_owned(),
        ]
    };
    let sources = crate::simulation::placed_sources::placed_sources(
        &model.schematic,
        &model.workspace.content.stimulus_library,
        None,
    );
    let Some(source) = sources
        .iter()
        .find(|source| source.component_id == component_id)
    else {
        return detached();
    };
    match source.nets.as_slice() {
        [positive, negative, ..] if !positive.is_empty() && !negative.is_empty() => {
            [positive.clone(), negative.clone()]
        }
        _ => detached(),
    }
}

/// The instance as it would be once it follows `definition`, including the
/// re-type a change of type performs. `None` when the stimulus cannot drive
/// it at all.
fn realized(component: &Component, definition: &StimulusDefinition) -> Option<Component> {
    crate::state::SchematicState::prepare_stimulus_use(component, definition)
        .ok()
        .map(|prepared| prepared.into_component())
}

/// What confirming would do, in the one line a footer has for it.
///
/// A footer note sits beside two buttons: a sentence that has to elide to fit
/// is a sentence a reader does not finish, so this one names the instance, the
/// verb, and the way back.
fn consequence(component: &Component, definition: &StimulusDefinition) -> String {
    let reference = component.spice_instance_name();
    if let Some(refusal) = definition.refusal_for(component) {
        return refusal;
    }
    if definition.component_type() == component.kind {
        return format!(
            "{reference} follows {} and keeps its own resistances, capacitance and model.",
            definition.name(),
        );
    }
    let from = StimulusFamily::of(component.kind).map_or("this", StimulusFamily::label);
    let to = definition.family().label();
    format!(
        "Changes {reference} to {} {to} source that follows {}. One undo restores the {from} \
         source.",
        rspice_schematic_editor::indefinite_article(to),
        definition.name(),
    )
}

/// Why this name cannot be saved, in the model's own words.
pub fn extract_refusal(model: &Model, component: &Component, name: &str) -> Option<String> {
    if let Err(error) = StimulusDefinition::new(
        name,
        component.kind,
        crate::state::stimulus_library::now_unix_ms,
    ) {
        return Some(error.to_string());
    }
    model
        .workspace
        .content
        .stimulus_library
        .by_name(name)
        .map(|held| StimulusDefinitionError::DuplicateName(held.name().to_owned()).to_string())
}

/// `PULSE · voltage` — the two facts a definition's identity is made of.
fn family_line(component: &Component) -> String {
    match (
        StimulusFamily::of(component.kind),
        crate::state::stimulus_library::definition::StimulusKind::of(component.kind),
    ) {
        (Some(family), Some(kind)) => format!("{} \u{00b7} {}", family.label(), kind.word()),
        _ => component.kind_name().into_owned(),
    }
}

/// Render the open link transaction.
///
/// The minis are lifted out of the session for the duration of the render so
/// the per-frame clone of the session does not copy every evaluated curve, and
/// are only put back while the dialog is still open: a closed dialog holds no
/// samples for a library it is no longer showing.
pub fn render_stimulus_link_dialog(
    dialog: &mut StimulusLinkDialogState,
    selected_definition: &mut Option<String>,
    model: &mut Model,
    workbench: &mut WorkbenchSession,
    ctx: &Context,
) {
    if !dialog.open {
        return;
    }
    let mut minis = std::mem::take(&mut dialog.minis);
    let session = dialog.clone();
    let Some(component) = model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == session.component_id)
        .cloned()
    else {
        dialog.close();
        return;
    };

    match session.mode {
        StimulusLinkMode::Use => use_stimulus::render(
            ctx, dialog, model, workbench, &session, &component, &mut minis,
        ),
        StimulusLinkMode::Save => extract::render(
            ctx,
            dialog,
            selected_definition,
            model,
            &session,
            &component,
        ),
    }
    if dialog.open {
        dialog.minis = minis;
    }
}

/// Make the instance follow one stimulus: [`Model::use_stimulus`], the one
/// transaction every surface that offers Use commits through.
pub fn commit_use(
    model: &mut Model,
    component_id: u64,
    definition: &StimulusDefinition,
) -> Result<String, String> {
    model.use_stimulus(component_id, definition.id())
}

/// Save the instance's waveform as a new stimulus and make the instance follow
/// it.
pub fn commit_save(
    dialog: &StimulusLinkDialogState,
    selected_definition: &mut Option<String>,
    model: &mut Model,
    component_id: u64,
) -> Result<String, String> {
    let session = dialog.clone();
    let expected = model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == component_id)
        .cloned()
        .ok_or_else(|| "That instance is no longer on this sheet.".to_owned())?;
    if let Some(refusal) = extract_refusal(model, &expected, &session.name) {
        return Err(refusal);
    }
    // A follower saves what it writes: its stimulus's drive, and that
    // stimulus's stored data where it has some, beside its own fields.
    let library = &model.workspace.content.stimulus_library;
    let followed_data = library
        .drive_of(&expected)
        .stimulus()
        .map(|stimulus| stimulus.data_file.clone());
    let mut candidate = library.driven(&expected).into_owned();
    let data_file = match followed_data {
        Some(stored) => stored,
        None => data_file_to_store(model, &candidate)?,
    };
    let definition = StimulusDefinition::extract_from(
        &mut candidate,
        &session.name,
        &session.purpose,
        data_file,
        crate::state::stimulus_library::now_unix_ms,
    )
    .map_err(|error| error.to_string())?;
    let name = definition.name().to_owned();
    let id = definition.id();
    // The library first, then the instance, and the library back out if the
    // instance refuses. The other order leaves a source following a stimulus
    // the project does not hold, over a save the reader was told had failed.
    model
        .workspace
        .content
        .stimulus_library
        .insert(definition)
        .map_err(|error| error.to_string())?;
    if let Err(refusal) = model.edit_component_transaction(&expected, candidate, "save as stimulus")
    {
        let _ = model.workspace.content.stimulus_library.delete(id);
        return Err(refusal);
    }
    *selected_definition = Some(name.clone());
    Ok(format!(
        "Saved {} as stimulus {name}; it follows {name} now.",
        session.reference
    ))
}

/// The bytes a file source's new stimulus stores: the file its line names,
/// read now from where the run reads it. A source that names no file stores
/// nothing; a file that cannot be read is refused with the reason, rather
/// than saving a stimulus whose data is not in the project.
fn data_file_to_store(
    model: &Model,
    component: &Component,
) -> Result<Option<crate::state::stimulus_library::definition::StoredDataFile>, String> {
    let Some(reference) = stimulus_realize::data_file_reference(component) else {
        return Ok(None);
    };
    if reference.is_empty() {
        return Ok(None);
    }
    let path = crate::simulation::table_route::resolved(
        &reference,
        model.workspace.content.project.data_root(),
    );
    let bytes = std::fs::read(&path).map_err(|error| {
        format!("{reference} cannot be stored with the stimulus: it cannot be read here ({error}).")
    })?;
    crate::workbench::app::actions::stimulus::stored_data_file(&reference, bytes).map(Some)
}

/// Select one definition in the Stimulus Library and bring its workspace
/// forward.
pub fn show_stimulus_definition(
    selected: &mut Option<String>,
    workbench: &mut WorkbenchSession,
    name: &str,
) {
    *selected = Some(name.to_owned());
    workbench.activate(Workspace::Stimulus);
}
