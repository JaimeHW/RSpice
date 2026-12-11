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
    StimulusDefinition, StimulusDefinitionError, StimulusFamily, StimulusKind,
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
#[derive(Debug, Clone, Default)]
pub struct StimulusLinkDialogState {
    pub open: bool,
    mode: StimulusLinkMode,
    /// The source the dialog shows: its line, nets and waveform.
    component_id: u64,
    /// Use: the other selected sources the same stimulus goes on, in the
    /// drawing's order. Empty for one source.
    also: Vec<u64>,
    /// Use: the deck spelling of every source the transaction is over, the
    /// shown one first.
    references: Vec<String>,
    reference: String,
    /// What the instance follows now, in the header's words.
    pub chip: String,
    /// Whether it follows a stimulus the project no longer has, which is the
    /// one standing the header marks.
    pub missing: bool,
    card: String,
    nets: [String; 2],
    timing: PreviewTiming,
    /// The active test's variables, which every preview here reads a field
    /// holding one with.
    variables: crate::simulation::stimulus_realize::PreviewVariables,
    /// The occurrence of the cell the source is drawn in, which names the
    /// instance a run draws its noise for.
    occurrence: crate::state::InstancePath,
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

impl StimulusLinkDialogState {
    pub(crate) fn close(&mut self) {
        *self = Self::default();
    }

    /// Every source the transaction is over, the shown one first.
    #[must_use]
    pub fn sources(&self) -> Vec<u64> {
        std::iter::once(self.component_id)
            .chain(self.also.iter().copied())
            .collect()
    }

    /// The sources as a sentence names them: `V1`, `V1 and V2`, `V1, V2 and
    /// V3`.
    #[must_use]
    pub fn named_sources(&self) -> String {
        listed(&self.references)
    }
}

/// Names as a sentence lists them: `a`, `a and b`, `a, b and c`.
fn listed(names: &[String]) -> String {
    match names.split_last() {
        None => String::new(),
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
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

/// Why a follower of a deleted stimulus cannot be saved as a stimulus: it
/// holds no drive of its own, so the stimulus saved would be empty. The
/// canvas menu shows it on its disabled row and the command says it.
pub const DELETED_STIMULUS_SAVE_REFUSAL: &str = "This source follows a deleted stimulus, so it \
     has no waveform to save; choose Make local copy or Use stimulus first";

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
    if mode == StimulusLinkMode::Use {
        return open_stimulus_use(link, model, &[component_id]);
    }
    if let Some(refusal) = stimulus_save_refusal(model, component_id) {
        return Err(refusal);
    }
    let Some(component) = stimulus_link_target(model, component_id).cloned() else {
        return Ok(());
    };
    let library = &model.workspace.content.stimulus_library;
    let reference = component.spice_instance_name();
    // A name the library does not hold yet, so the dialog never opens on a
    // refusal of the name it suggested itself.
    let name = library.unique_name(&format!(
        "{}_{}",
        reference.to_lowercase(),
        family_stem(&library.driven(&component)).unwrap_or("stimulus")
    ));
    *link = StimulusLinkDialogState {
        mode,
        name,
        select_name: true,
        ..shown_source(model, &component)
    };
    Ok(())
}

/// Why the source `component_id` cannot be saved as a stimulus: it is not
/// an independent source on an editable sheet, or it follows a deleted
/// stimulus. The editor greys Save as stimulus with it.
pub fn stimulus_save_refusal(model: &Model, component_id: u64) -> Option<String> {
    let Some(component) = stimulus_link_target(model, component_id) else {
        return Some(
            "Select one independent source on an editable sheet to save it as a stimulus."
                .to_owned(),
        );
    };
    matches!(
        model.workspace.content.stimulus_library.drive_of(component),
        Drive::Missing(_)
    )
    .then(|| format!("{DELETED_STIMULUS_SAVE_REFUSAL}."))
}

/// Why a stimulus cannot be used on the sources `component_ids`: they are
/// not all independent sources on the editable sheet, they mix voltage and
/// current, or the library holds no stimulus of their quantity. The editor
/// greys Use stimulus with it.
pub fn stimulus_use_refusal(model: &Model, component_ids: &[u64]) -> Option<String> {
    let sources: Option<Vec<&Component>> = component_ids
        .iter()
        .map(|&id| stimulus_link_target(model, id))
        .collect();
    let Some(sources) = sources.filter(|sources| !sources.is_empty()) else {
        return Some(
            "Select independent sources on an editable sheet to use a stimulus on them.".to_owned(),
        );
    };
    let quantities: Vec<_> = sources
        .iter()
        .filter_map(|source| StimulusKind::of(source.kind))
        .collect();
    if quantities
        .iter()
        .any(|kind| Some(kind) != quantities.first())
    {
        return Some(
            "The selection holds voltage and current sources. A stimulus drives one quantity: \
             select only voltage sources or only current sources."
                .to_owned(),
        );
    }
    let library = &model.workspace.content.stimulus_library;
    let kind = quantities.first()?;
    (!library
        .definitions()
        .iter()
        .any(|definition| definition.kind() == *kind))
    .then(|| {
        format!(
            "This project has no {} stimulus yet. Save a {} source as one first, or author one \
             in the Stimulus Library.",
            kind.word(),
            kind.word()
        )
    })
}

/// Open the Use dialog over one source or several, showing the first.
///
/// Every source must be an independent source on the editable sheet, all of
/// one quantity, and the library must hold a stimulus of that quantity:
/// otherwise the sentence to show the reader says which of those to change.
pub fn open_stimulus_use(
    link: &mut StimulusLinkDialogState,
    model: &Model,
    component_ids: &[u64],
) -> Result<(), String> {
    if let Some(refusal) = stimulus_use_refusal(model, component_ids) {
        return Err(refusal);
    }
    let sources: Vec<&Component> = component_ids
        .iter()
        .filter_map(|&id| stimulus_link_target(model, id))
        .collect();
    let library = &model.workspace.content.stimulus_library;
    let lead = sources[0].clone();
    // The stimulus the sources already follow, when they all follow one;
    // otherwise the first one whose drive the shown local source already
    // carries, which is what a reader saving and then using almost always
    // means.
    let followed: Vec<Option<&str>> = sources
        .iter()
        .map(|source| {
            library
                .drive_of(source)
                .stimulus()
                .map(StimulusDefinition::name)
        })
        .collect();
    let pick = match followed.first() {
        Some(Some(name)) if followed.iter().all(|other| *other == Some(*name)) => {
            Some((*name).to_owned())
        }
        _ => first_equal_definition(model, &lead),
    };
    let shown = shown_source(model, &lead);
    let drives: Vec<Drive<'_>> = sources
        .iter()
        .map(|source| library.drive_of(source))
        .collect();
    let (chip, missing) = if drives
        .iter()
        .all(|drive| drive_chip(*drive).0 == shown.chip)
    {
        (shown.chip.clone(), shown.missing)
    } else {
        mixed_chip(&drives)
    };
    *link = StimulusLinkDialogState {
        mode: StimulusLinkMode::Use,
        also: sources[1..].iter().map(|source| source.id).collect(),
        references: sources
            .iter()
            .map(|source| source.spice_instance_name())
            .collect(),
        chip,
        missing,
        pick,
        ..shown
    };
    Ok(())
}

/// Sources that stand differently, counted by standing: "2 following,
/// 1 local". Marked when any of them follows a deleted stimulus.
fn mixed_chip(drives: &[Drive<'_>]) -> (String, bool) {
    let count = |standing: fn(&Drive<'_>) -> bool| drives.iter().filter(|d| standing(d)).count();
    let following = count(|drive| matches!(drive, Drive::Follows(_)));
    let local = count(|drive| matches!(drive, Drive::Local));
    let missing = count(|drive| matches!(drive, Drive::Missing(_)));
    let chip = [
        (following, "following"),
        (local, "local"),
        (missing, "deleted stimulus"),
    ]
    .into_iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, standing)| format!("{count} {standing}"))
    .collect::<Vec<_>>()
    .join(", ");
    (chip, missing > 0)
}

/// The dialog open over `component`: its line, nets and standing.
fn shown_source(model: &Model, component: &Component) -> StimulusLinkDialogState {
    let library = &model.workspace.content.stimulus_library;
    let nets = instance_nets(model, component.id);
    let card = stimulus_realize::stated_card_text(
        component,
        [nets[0].as_str(), nets[1].as_str()],
        library,
    )
    .unwrap_or_else(|errors| errors.join("; "));
    let (chip, missing) = drive_chip(library.drive_of(component));
    StimulusLinkDialogState {
        open: true,
        component_id: component.id,
        references: vec![component.spice_instance_name()],
        reference: component.spice_instance_name(),
        chip,
        missing,
        card,
        nets,
        timing: crate::workbench::app::actions::property_edit::stimulus_preview_timing(model),
        variables: crate::workbench::app::actions::property_edit::stimulus_preview_variables(model),
        occurrence: model.workspace.content.occurrence_path(),
        ..StimulusLinkDialogState::default()
    }
}

/// What a source's drive reads as in the header's chip, and whether it is
/// the one standing the chip marks.
fn drive_chip(drive: Drive<'_>) -> (String, bool) {
    match drive {
        Drive::Local => ("local".to_owned(), false),
        Drive::Follows(stimulus) => (format!("follows {}", stimulus.name()), false),
        Drive::Missing(_) => ("follows a deleted stimulus".to_owned(), true),
    }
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
        StimulusFamily::WaveFile => "wave_file",
        StimulusFamily::Exp => "exp",
        StimulusFamily::Sffm => "sffm",
        StimulusFamily::Am => "am",
        StimulusFamily::Pat => "pat",
        StimulusFamily::Trnoise => "trnoise",
        StimulusFamily::Trrandom => "trrandom",
        StimulusFamily::Prbs => "prbs",
        StimulusFamily::MultiTone => "tones",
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
        model.workspace.content.project.data_root(),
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
fn consequence(
    session: &StimulusLinkDialogState,
    component: &Component,
    definition: &StimulusDefinition,
) -> String {
    let reference = component.spice_instance_name();
    if let Some(refusal) = definition.refusal_for(component) {
        return refusal;
    }
    if !session.also.is_empty() {
        return format!(
            "{} follow {}. One undo takes all of them back.",
            session.named_sources(),
            definition.name(),
        );
    }
    if definition.component_type() == component.kind {
        return format!(
            "{reference} follows {} and keeps its own resistances, capacitance and model.",
            definition.name(),
        );
    }
    let from = StimulusFamily::of(component.kind).map_or("this", StimulusFamily::plain_name);
    let to = definition.family().plain_name();
    format!(
        "Changes {reference} to {} {to} source that follows {}. One undo restores the {from} \
         source.",
        rspice_schematic_editor::indefinite_article(to),
        definition.name(),
    )
}

/// What using one stimulus does to the sources it goes on, as the dialog
/// lists it before the reader commits.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UseChanges {
    /// What changes, one short sentence a line.
    pub changes: Vec<String>,
    /// What every source keeps.
    pub keeps: Vec<String>,
}

/// What using `definition` on the dialog's sources changes and what it
/// keeps: each type change, what each source gives up or stops following,
/// and the fields a source owns, which no stimulus replaces.
#[must_use]
pub fn use_changes(
    model: &Model,
    session: &StimulusLinkDialogState,
    definition: &StimulusDefinition,
) -> UseChanges {
    let library = &model.workspace.content.stimulus_library;
    let sources: Vec<Component> = session
        .sources()
        .into_iter()
        .filter_map(|id| {
            model
                .schematic
                .document()
                .components
                .iter()
                .find(|component| component.id == id)
                .cloned()
        })
        .collect();
    let one = sources.len() == 1;
    let to = definition.family().plain_name();
    let mut changes = Vec::new();
    // Each type a change of type leaves, in the order the sources stand.
    let mut retyped: Vec<(&'static str, Vec<String>)> = Vec::new();
    for source in &sources {
        if source.kind == definition.component_type() {
            continue;
        }
        let from = StimulusFamily::of(source.kind).map_or("its", StimulusFamily::plain_name);
        let reference = source.spice_instance_name();
        match retyped.iter_mut().find(|(family, _)| *family == from) {
            Some((_, names)) => names.push(reference),
            None => retyped.push((from, vec![reference])),
        }
    }
    for (from, names) in retyped {
        changes.push(if one {
            format!("Type changes from {from} to {to}")
        } else {
            format!(
                "{} {} type from {from} to {to}",
                listed(&names),
                if names.len() == 1 {
                    "changes"
                } else {
                    "change"
                }
            )
        });
    }
    // What each source drives now, and so what following the stimulus ends.
    let mut own = Vec::new();
    let mut already = Vec::new();
    let mut stops: Vec<(String, Vec<String>)> = Vec::new();
    for source in &sources {
        let reference = source.spice_instance_name();
        let followed = match library.drive_of(source) {
            Drive::Local => {
                own.push(reference);
                continue;
            }
            Drive::Follows(held) if held.id() == definition.id() => {
                already.push(reference);
                continue;
            }
            Drive::Follows(held) => held.name().to_owned(),
            Drive::Missing(_) => "a deleted stimulus".to_owned(),
        };
        match stops.iter_mut().find(|(name, _)| *name == followed) {
            Some((_, names)) => names.push(reference),
            None => stops.push((followed, vec![reference])),
        }
    }
    if !own.is_empty() {
        changes.push(if own.len() == 1 {
            format!("{} gives up its own drive", own[0])
        } else {
            format!("{} give up their own drives", listed(&own))
        });
    }
    for (followed, names) in stops {
        changes.push(format!(
            "{} {} following {followed}",
            listed(&names),
            if names.len() == 1 { "stops" } else { "stop" }
        ));
    }
    if !already.is_empty() {
        changes.push(format!(
            "{} already {} {}",
            listed(&already),
            if already.len() == 1 {
                "follows"
            } else {
                "follow"
            },
            definition.name()
        ));
    }
    let keeps = if one {
        let mut keeps = vec![format!(
            "Its name and nets, {} and {}",
            session.nets[0], session.nets[1]
        )];
        let fields = own_fields(&sources[0]);
        keeps.push(if fields.is_empty() {
            "No resistance, capacitance or model of its own is set".to_owned()
        } else {
            fields.join(", ")
        });
        keeps
    } else {
        vec!["Each one's name, nets, resistances, capacitance and model".to_owned()]
    };
    UseChanges { changes, keeps }
}

/// The fields `source` owns that are set, in words: `series resistance 2`.
fn own_fields(source: &Component) -> Vec<String> {
    let fields = crate::state::parse_params_string(&source.params);
    [
        ("rs", "series resistance"),
        ("rp", "parallel resistance"),
        ("cpar", "capacitance"),
        ("isnoisy", "noise switch"),
        ("model_library", "model"),
        ("model_corner", "corner"),
    ]
    .into_iter()
    .filter_map(|(key, word)| {
        fields
            .get(key)
            .filter(|value| !value.trim().is_empty())
            .map(|value| format!("{word} {}", value.trim()))
    })
    .collect()
}

/// The design variables `definition` reads that neither the active test nor
/// a `.param` card on the open drawing defines, as first spelled. A run
/// refuses a source that reads one, so the Use dialog says so before the
/// reader commits.
#[must_use]
pub fn undefined_variables(model: &Model, definition: &StimulusDefinition) -> Vec<String> {
    use rspice_app_state::simulation::design_parameter_uses::{
        names_read_by, parameters_defined_in,
    };
    let names = names_read_by(&definition.transient_component());
    if names.is_empty() {
        return names;
    }
    let variables = model.test_variables();
    let drawn = parameters_defined_in(model.schematic.document());
    names
        .into_iter()
        .filter(|name| {
            variables.named(name).is_none() && !drawn.contains(&name.to_ascii_uppercase())
        })
        .collect()
}

/// The warning the Use dialog shows when the picked stimulus reads design
/// variables the active test does not define.
fn undefined_variable_warning(definition: &StimulusDefinition, names: &[String]) -> String {
    let (noun, verb) = if names.len() == 1 {
        ("variable", "it")
    } else {
        ("variables", "them")
    };
    format!(
        "{} uses the design {noun} {}, which the active test does not define. Define {verb} \
         in Simulate before running.",
        definition.name(),
        listed(names),
    )
}

/// Why this name cannot be saved, in the model's own words.
pub fn extract_refusal(model: &Model, component: &Component, name: &str) -> Option<String> {
    if let Err(error) = StimulusDefinition::new(name, component.kind) {
        return Some(error.to_string());
    }
    model
        .workspace
        .content
        .stimulus_library
        .by_name(name)
        .map(|held| StimulusDefinitionError::DuplicateName(held.name().to_owned()).to_string())
}

/// `Pulse · voltage` — the two facts a definition's identity is made of.
fn family_line(component: &Component) -> String {
    match (
        StimulusFamily::of(component.kind),
        crate::state::stimulus_library::definition::StimulusKind::of(component.kind),
    ) {
        (Some(family), Some(kind)) => format!("{} \u{00b7} {}", family.plain_name(), kind.word()),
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
            workbench,
            &session,
            &component,
        ),
    }
    if dialog.open {
        dialog.minis = minis;
    }
}

/// Make the sources follow one stimulus: [`Model::use_stimulus_on`], the one
/// transaction every surface that offers Use commits through, one undo step
/// however many sources it is over.
pub fn commit_use(
    model: &mut Model,
    component_ids: &[u64],
    definition: &StimulusDefinition,
) -> Result<String, String> {
    model.use_stimulus_on(component_ids, definition.id())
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
    )
    .map_err(|error| error.to_string())?;
    let name = definition.name().to_owned();
    // The new stimulus and the source that now follows it are one step of the
    // project's Undo, so undoing the save takes both back.
    let mut library = model.workspace.content.stimulus_library.clone();
    library
        .insert(definition)
        .map_err(|error| error.to_string())?;
    let document = model.workspace.content.active_schematic_reference();
    model.publish_stimulus_library(library, vec![(document, candidate)], "save as stimulus")?;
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
    let bytes = named_file_bytes(&reference, &path)?;
    crate::workbench::app::actions::stimulus::stored_data_file(&reference, bytes).map(Some)
}

/// The bytes of the file `reference` names, read from `path`, or why they
/// cannot be stored.
#[cfg(not(target_arch = "wasm32"))]
fn named_file_bytes(reference: &str, path: &str) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|error| {
        let why = if error.kind() == std::io::ErrorKind::NotFound {
            "there is no such file".to_owned()
        } else {
            error.kind().to_string()
        };
        format!(
            "{reference} cannot be stored with the stimulus: {why}. Put the file there, or \
             choose one that exists in the source's properties."
        )
    })
}

/// The browser reads no file a line names: a table reaches a project there
/// only by being imported into a stimulus.
#[cfg(target_arch = "wasm32")]
fn named_file_bytes(reference: &str, _: &str) -> Result<Vec<u8>, String> {
    Err(format!(
        "{reference} cannot be stored with the stimulus, because the browser reads no file a \
         project names. Create the stimulus in the Stimulus Library and import the file into \
         it there."
    ))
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
