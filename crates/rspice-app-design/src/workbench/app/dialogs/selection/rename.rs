//! Rename one selected schematic object.
//!
//! Edit ▸ Rename captures one live object by durable ID, edits an isolated
//! name draft, and publishes exactly one guarded undo transaction. Components,
//! net labels, logical named nets and declared buses keep their IDs; bus
//! dependencies are rebased through the schematic's bus transaction rather
//! than by rewriting display text.
//!
//! The form asks for the new name and says how far it reaches when that is
//! more than the object itself. It does not state the internal ID of what it
//! is renaming, and it does not report what it preserved.

use egui::{Context, Id};

use crate::state::{BusDeclaration, Component, NetLabel, SchematicState, SheetCatalog};
use crate::ui::widgets::{CommandForm, DialogChoice, FieldLine};
use rspice_design::connectivity::display_net_name;
use rspice_schematic_editor::object_properties::{bus_kinds, listed, net_kinds};
use rspice_schematic_editor::view::design_view::object_is_on_active_sheet;

use crate::workbench::app::dialogs::hierarchy::create::sentence;
use crate::workbench::app::{bus_rename_reach, named_net_rename_reach, net_label_rename_reach};
use crate::workbench::app_state::Model;
use crate::workbench::state::WorkbenchSession;

/// The stable schematic object or exact logical net being renamed, captured
/// when Edit ▸ Rename selected object opens.
///
/// Retaining the complete source value is intentional: the primary action can
/// distinguish the original object from a later object that happens to reuse
/// the same numeric ID, and it can reject any concurrent edit without
/// overwriting it.
#[derive(Debug, Clone)]
pub enum RenameSelectionTarget {
    Component(Box<crate::state::Component>),
    NetLabel(crate::state::NetLabel),
    NamedNet(crate::workbench::app::NamedNetTarget),
    Bus(crate::state::Bus),
}

impl RenameSelectionTarget {
    pub(crate) fn current_name(&self) -> &str {
        match self {
            Self::Component(component) => &component.name,
            Self::NetLabel(label) => &label.name,
            Self::NamedNet(net) => &net.name,
            Self::Bus(bus) => bus
                .declaration
                .as_ref()
                .map_or("", |declaration| declaration.name.as_str()),
        }
    }
}

/// Isolated draft and revision guard for the mockup-owned stable-identity
/// rename workflow. No schematic field is changed until Primary validates and
/// publishes the draft.
#[derive(Debug, Clone, Default)]
pub struct RenameSelectionDialogState {
    pub open: bool,
    pub target: Option<RenameSelectionTarget>,
    pub draft: String,
    pub(crate) design_execution_epoch: u64,
    pub(crate) active_schematic_epoch: u64,
    pub(crate) topology_version: u64,
    pub(crate) view_path: String,
    /// What else takes the new name, when the object names a net.
    pub(crate) reach: Option<String>,
    pub(crate) validation_error: Option<String>,
}

impl RenameSelectionDialogState {
    pub(crate) fn open(
        &mut self,
        target: RenameSelectionTarget,
        design_execution_epoch: u64,
        active_schematic_epoch: u64,
        topology_version: u64,
        view_path: String,
    ) {
        let draft = target.current_name().to_owned();
        *self = Self {
            open: true,
            target: Some(target),
            draft,
            design_execution_epoch,
            active_schematic_epoch,
            topology_version,
            view_path,
            reach: None,
            validation_error: None,
        };
    }

    pub fn close(&mut self) {
        *self = Self::default();
    }
}

const TITLE: &str = "Rename";
const PRIMARY: &str = "Rename";
const FIELD_ID: &str = "rename-selected-object-name";

#[derive(Debug, Clone)]
pub enum RenameCommit {
    Component {
        expected: Box<Component>,
        name: String,
    },
    NetLabel {
        expected: NetLabel,
        name: String,
    },
    NamedNet {
        expected: crate::workbench::app::NamedNetTarget,
        name: String,
    },
    Bus {
        expected: crate::state::Bus,
        declaration: BusDeclaration,
    },
}

#[derive(Debug, Clone)]
pub enum RenameValidation {
    Valid(Box<RenameCommit>),
    Unchanged,
    Invalid(String),
}

impl RenameValidation {
    fn can_commit(&self) -> bool {
        matches!(self, Self::Valid(_))
    }

    fn message(&self) -> Option<&str> {
        match self {
            Self::Invalid(message) => Some(message),
            Self::Valid(_) | Self::Unchanged => None,
        }
    }
}

/// What the footer says: why Rename is refused, or, for a name nobody has
/// changed yet, what Rename is waiting for, as a plain fact.
fn rename_status<'a>(
    message: Option<&'a str>,
    validation: &RenameValidation,
) -> Result<Option<&'a str>, &'a str> {
    match (message, validation) {
        (Some(message), _) => Err(message),
        (None, RenameValidation::Unchanged) => Ok(Some("Type a new name.")),
        (None, _) => Ok(None),
    }
}

/// Whether the active schematic currently owns exactly one live, renameable
/// object. This is the single availability predicate used by menus, the
/// command palette, and keyboard dispatch.
pub fn rename_selection_available(model: &Model) -> bool {
    !model.schematic_edit_read_only() && selected_rename_target(model).is_some()
}

/// Capture the current selection into an isolated stable-identity draft;
/// nothing opens while the form or another property form
/// (`another_form_open`) is open, or on a read-only schematic.
pub fn open_selected_object_rename(
    dialog: &mut RenameSelectionDialogState,
    another_form_open: bool,
    model: &Model,
) -> bool {
    if dialog.open || another_form_open || model.schematic_edit_read_only() {
        return false;
    }
    let Some(target) = selected_rename_target(model) else {
        return false;
    };
    dialog.open(
        target,
        model.design_execution_epoch,
        model.active_schematic_epoch,
        model.schematic.own_topology_version(),
        model.workspace.content.active_view.display_path(),
    );
    dialog.reach = dialog.target.as_ref().and_then(|target| {
        let drawn = rename_scope(&model.schematic, target, model.active_sheet_catalog());
        let read = match target {
            RenameSelectionTarget::Component(_) => None,
            RenameSelectionTarget::NetLabel(label) => net_label_rename_reach(model, label),
            RenameSelectionTarget::NamedNet(net) => named_net_rename_reach(model, net),
            RenameSelectionTarget::Bus(bus) => bus_rename_reach(model, bus),
        };
        let lines = drawn.into_iter().chain(read).collect::<Vec<_>>();
        (!lines.is_empty()).then(|| lines.join(" "))
    });
    true
}

pub fn selected_rename_target(model: &Model) -> Option<RenameSelectionTarget> {
    let schematic = &model.schematic;
    if let Some(target) = crate::workbench::app::selected_named_net_target(model) {
        return Some(RenameSelectionTarget::NamedNet(target));
    }
    if let Some(id) = schematic.session.editor.selection.single_component() {
        return schematic
            .document()
            .components
            .iter()
            .find(|component| component.id == id && !component.kind.spice_prefix().is_empty())
            .cloned()
            .map(Box::new)
            .map(RenameSelectionTarget::Component);
    }
    if let Some(id) = schematic.session.editor.selection.single_net_label() {
        return schematic
            .document()
            .net_labels
            .iter()
            .find(|label| label.id == id)
            .cloned()
            .map(RenameSelectionTarget::NetLabel);
    }
    if let Some(id) = schematic.session.editor.selection.single_bus() {
        return schematic
            .document()
            .buses
            .iter()
            .find(|bus| bus.id == id && bus.declaration.is_some())
            .cloned()
            .map(RenameSelectionTarget::Bus);
    }
    None
}

pub(in crate::workbench) fn render_rename_selection_dialog(
    dialog: &mut RenameSelectionDialogState,
    model: &mut Model,
    workbench: &mut WorkbenchSession,
    ctx: &Context,
) {
    if !dialog.open {
        return;
    }
    let Some(target) = dialog.target.as_ref() else {
        dialog.close();
        workbench.prompt_warning("Rename closed: the object it was renaming is gone.");
        return;
    };

    let authority_error = rename_session_error(dialog, model);
    let validation = authority_error.map_or_else(
        || {
            validate_draft(
                &model.schematic,
                target,
                &dialog.draft,
                model.active_sheet_catalog(),
            )
        },
        RenameValidation::Invalid,
    );
    let object = object_context(target, &model.schematic);
    let previous = target.current_name().to_owned();
    let reach = dialog.reach.clone();
    let validation_message = dialog
        .validation_error
        .as_deref()
        .or_else(|| validation.message())
        .map(str::to_owned);

    let mut edited = false;
    let choice = CommandForm::new(TITLE, PRIMARY)
        .primary_enabled(validation.can_commit())
        .status(rename_status(validation_message.as_deref(), &validation))
        .show(ctx, |rows| {
            rows.value("Object", &object);
            let field = Id::new(FIELD_ID);
            let response = rows.text("New name", field, &mut dialog.draft, name_hint(target));
            // A prior publication error belongs to an older candidate;
            // the live validation now owns what is typed.
            edited = response.changed();
            // What follows the name is said of a name the form takes.
            if let Some(reach) = reach.as_ref().filter(|_| validation_message.is_none()) {
                rows.field_line(Some(field), FieldLine::Derived(reach));
            }
            Some(field)
        });
    if edited {
        dialog.validation_error = None;
    }

    match choice {
        DialogChoice::Primary => {
            let Some(target) = dialog.target.clone() else {
                return;
            };
            let validation = rename_session_error(dialog, model).map_or_else(
                || {
                    validate_draft(
                        &model.schematic,
                        &target,
                        &dialog.draft,
                        model.active_sheet_catalog(),
                    )
                },
                RenameValidation::Invalid,
            );
            match validation {
                RenameValidation::Valid(commit) => {
                    match apply_commit(model, *commit) {
                        // One line in the log, because a rename reaches
                        // saved outputs and configuration paths the
                        // canvas does not show.
                        Ok(true) => {
                            let renamed = dialog.draft.trim().to_owned();
                            workbench.prompt(format!("Renamed {previous} to {renamed}."));
                            dialog.close();
                        }
                        Ok(false) => {
                            dialog.validation_error = Some("That is already its name.".to_owned());
                        }
                        Err(error) => {
                            dialog.validation_error = Some(error);
                        }
                    }
                }
                RenameValidation::Invalid(message) => {
                    dialog.validation_error = Some(message);
                }
                RenameValidation::Unchanged => {}
            }
        }
        DialogChoice::Ghost | DialogChoice::Cancelled => {
            dialog.close();
        }
        DialogChoice::None | DialogChoice::Secondary => {}
    }
}

/// What the form is renaming, as its Object row: what kind of thing it is
/// and the name it has now. No internal ID — the reader cannot act on one,
/// and the object is the same object either way.
pub fn object_context(target: &RenameSelectionTarget, schematic: &SchematicState) -> String {
    match target {
        RenameSelectionTarget::Component(component) => {
            format!("{} {}", component.kind_name(), component.name)
        }
        RenameSelectionTarget::NetLabel(label) => format!("Net label {}", label.name),
        RenameSelectionTarget::NamedNet(net) => {
            format!("Net {}", display_net_name(schematic.document(), &net.name))
        }
        RenameSelectionTarget::Bus(bus) => bus.declaration.as_ref().map_or_else(
            || "Undeclared bus".to_owned(),
            |declaration| format!("Bus {declaration}"),
        ),
    }
}

/// The New name field's hint: an unnamed bus takes its width with its name.
fn name_hint(target: &RenameSelectionTarget) -> &'static str {
    match target {
        RenameSelectionTarget::Bus(bus) if bus.declaration.is_none() => {
            rspice_schematic_editor::bus_tap_placement::BUS_SHAPE
        }
        _ => "A SPICE-safe name",
    }
}

/// How far the rename reaches in the drawing, for the two targets that carry
/// other names with them. A component and a single label rename only
/// themselves, and a form does not report that it is ordinary.
pub fn rename_scope(
    schematic: &SchematicState,
    target: &RenameSelectionTarget,
    sheets: Option<&SheetCatalog>,
) -> Option<String> {
    match target {
        RenameSelectionTarget::Component(_) | RenameSelectionTarget::NetLabel(_) => None,
        RenameSelectionTarget::NamedNet(net) => {
            Some(format!("Renames {}.", listed(net_kinds(net))?))
        }
        RenameSelectionTarget::Bus(bus) => {
            // What follows is the same whatever the new name is.
            let mut renamed = bus.declaration.clone()?;
            renamed.name.push('_');
            let on_sheet = |id| object_is_on_active_sheet(sheets, id);
            let mut impact = schematic
                .validate_bus_properties(bus, Some(&renamed), &on_sheet)
                .ok()?;
            impact.buses_changed -= 1;
            Some(format!("Renames {} with it.", listed(bus_kinds(impact))?))
        }
    }
}

fn rename_session_error(dialog: &RenameSelectionDialogState, model: &Model) -> Option<String> {
    if model.schematic_edit_read_only() {
        return Some(model.refused_for_somebody_else().unwrap_or_else(|| {
            "The active schematic is read-only; no name can be changed.".to_owned()
        }));
    }
    if dialog.design_execution_epoch != model.design_execution_epoch {
        return Some(
            "The design document changed while Rename was open. Cancel and reopen the current object."
                .to_owned(),
        );
    }
    if dialog.active_schematic_epoch != model.active_schematic_epoch {
        return Some(
            "The active schematic buffer changed while Rename was open. Cancel and reopen the current object."
                .to_owned(),
        );
    }
    if dialog.topology_version != model.schematic.own_topology_version() {
        return Some(
            "Schematic connectivity changed while Rename was open. Cancel and reopen the current object."
                .to_owned(),
        );
    }
    (dialog.view_path != model.workspace.content.active_view.display_path()).then(|| {
        "The active cell/view changed while Rename was open. Cancel and reopen the current object."
            .to_owned()
    })
}

/// `sheets` is the catalog of the drawing: what a bus or a net touches is asked
/// for sheet by sheet.
pub fn validate_draft(
    schematic: &SchematicState,
    target: &RenameSelectionTarget,
    draft: &str,
    sheets: Option<&SheetCatalog>,
) -> RenameValidation {
    if schematic.session.read_only {
        return RenameValidation::Invalid(
            "The active schematic is read-only; no name can be changed.".to_owned(),
        );
    }
    let candidate = draft.trim();
    if candidate.is_empty() {
        return RenameValidation::Invalid("Enter a non-empty name.".to_owned());
    }
    match target {
        RenameSelectionTarget::Component(expected) => {
            let Some(current) = schematic
                .document()
                .components
                .iter()
                .find(|component| component.id == expected.id)
            else {
                return stale("The selected component no longer exists.");
            };
            if current != expected.as_ref() {
                return stale("The selected component changed while Rename was open.");
            }
            if candidate == expected.name {
                return RenameValidation::Unchanged;
            }
            if let Err(error) = expected.validate_reference_designator(candidate) {
                return RenameValidation::Invalid(error);
            }
            if schematic.document().components.iter().any(|component| {
                component.id != expected.id && component.name.eq_ignore_ascii_case(candidate)
            }) {
                return RenameValidation::Invalid(format!(
                    "A component named \u{201c}{candidate}\u{201d} already exists; SPICE designators are case-insensitively unique."
                ));
            }
            RenameValidation::Valid(Box::new(RenameCommit::Component {
                expected: expected.clone(),
                name: candidate.to_owned(),
            }))
        }
        RenameSelectionTarget::NetLabel(expected) => {
            let Some(current) = schematic
                .document()
                .net_labels
                .iter()
                .find(|label| label.id == expected.id)
            else {
                return stale("The selected net label no longer exists.");
            };
            if current != expected {
                return stale("The selected net label changed while Rename was open.");
            }
            if candidate == expected.name {
                return RenameValidation::Unchanged;
            }
            if let Err(reason) = crate::state::NetLabel::validate_name(
                candidate,
                schematic.document().document_policy.net_naming,
            ) {
                return RenameValidation::Invalid(format!("Net name: {reason}."));
            }
            RenameValidation::Valid(Box::new(RenameCommit::NetLabel {
                expected: expected.clone(),
                name: candidate.to_owned(),
            }))
        }
        RenameSelectionTarget::NamedNet(expected) => {
            let candidate = match crate::workbench::app::validate_named_net_rename(
                schematic, sheets, expected, candidate,
            ) {
                Ok(candidate) => candidate,
                Err(message) => return RenameValidation::Invalid(message),
            };
            if candidate == expected.name {
                return RenameValidation::Unchanged;
            }
            RenameValidation::Valid(Box::new(RenameCommit::NamedNet {
                expected: expected.clone(),
                name: candidate,
            }))
        }
        RenameSelectionTarget::Bus(expected) => {
            let Some(current) = schematic
                .document()
                .buses
                .iter()
                .find(|bus| bus.id == expected.id)
            else {
                return stale("The selected bus no longer exists.");
            };
            if current != expected {
                return stale("The selected bus changed while Rename was open.");
            }
            // A bus drawn without a name is named with its width, as Bus
            // properties names it; a named bus keeps its width under a new
            // name.
            let declaration = match expected.declaration.as_ref() {
                None => match BusDeclaration::parse(candidate) {
                    Ok(declaration) => declaration,
                    Err(error) => {
                        return RenameValidation::Invalid(format!(
                            "Name the bus with its width, NAME[msb:lsb]: {error}."
                        ));
                    }
                },
                Some(original) if candidate == original.name => {
                    return RenameValidation::Unchanged;
                }
                Some(original) => match BusDeclaration::new(
                    candidate,
                    original.msb,
                    original.lsb,
                    original.notation,
                ) {
                    Ok(declaration) => declaration,
                    Err(error) => {
                        return RenameValidation::Invalid(
                            bits_after_the_name(candidate, original)
                                .unwrap_or_else(|| sentence(&error.to_string())),
                        );
                    }
                },
            };
            let on_sheet = &|id| object_is_on_active_sheet(sheets, id);
            match schematic.validate_bus_properties(expected, Some(&declaration), on_sheet) {
                Ok(_) => RenameValidation::Valid(Box::new(RenameCommit::Bus {
                    expected: expected.clone(),
                    declaration,
                })),
                Err(error) => RenameValidation::Invalid(format!(
                    "The connected bus network cannot be renamed: {error}."
                )),
            }
        }
    }
}

/// What to enter where `candidate` is a name with bits after it, as a bus is
/// declared: a named bus, `original`, is renamed by its name alone.
fn bits_after_the_name(candidate: &str, original: &BusDeclaration) -> Option<String> {
    let name = candidate[..candidate.find(['[', '<', '('])?].trim_end();
    BusDeclaration::new(name, original.msb, original.lsb, original.notation).ok()?;
    let (open, close) = original.notation.delimiters();
    Some(format!(
        "Enter the name without its bits, such as {name}. The bus keeps its bits \
         {open}{}:{}{close}.",
        original.msb, original.lsb
    ))
}

fn stale(message: &str) -> RenameValidation {
    RenameValidation::Invalid(format!(
        "{message} Cancel and reopen Rename from the current object."
    ))
}

pub fn apply_commit(model: &mut Model, commit: RenameCommit) -> Result<bool, String> {
    match commit {
        RenameCommit::Component { expected, name } => {
            model.rename_component_transaction(&expected, name)
        }
        RenameCommit::NetLabel { expected, name } => model
            .edit_net_names("rename net label", &|schematic| {
                schematic.rename_net_label(expected.clone(), name.clone())
            }),
        RenameCommit::NamedNet { expected, name } => {
            let sheets = model.active_sheet_catalog().cloned();
            model.edit_net_names("rename named net", &|schematic| {
                crate::workbench::app::apply_named_net_rename(
                    schematic,
                    sheets.as_ref(),
                    expected.clone(),
                    name.clone(),
                )
            })
        }
        RenameCommit::Bus {
            expected,
            declaration,
        } => {
            let sheets = model.active_sheet_catalog().cloned();
            let on_sheet = |id| object_is_on_active_sheet(sheets.as_ref(), id);
            model.edit_net_names("rename bus", &|schematic| {
                schematic
                    .edit_bus_properties(&expected, Some(declaration.clone()), &on_sheet)
                    .map_err(|error| format!("The bus rename was rejected: {error}."))
            })
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod tests {
    use super::*;
    #[cfg(test)]
    use crate::state::{Bus, Point};
    #[cfg(test)]
    use crate::workbench::design::test_host::DesignTestHost;

    /// Draw the dialog as its dialog step does.
    pub fn render(
        dialog: &mut RenameSelectionDialogState,
        model: &mut Model,
        workbench: &mut WorkbenchSession,
        ctx: &Context,
    ) {
        render_rename_selection_dialog(dialog, model, workbench, ctx);
    }

    /// The commit, over the model it edits.
    #[cfg(test)]
    pub(crate) fn apply_commit(
        state: &mut DesignTestHost,
        commit: RenameCommit,
    ) -> Result<bool, String> {
        super::apply_commit(&mut state.model, commit)
    }

    pub fn key_event(key: egui::Key) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }
    }

    /// A name nobody has changed says what Rename waits for, as a fact; a
    /// refusal is stated as one. Both over the footer, so the body ends at the
    /// field.
    #[test]
    fn an_unchanged_name_says_what_rename_waits_for() {
        assert_eq!(
            rename_status(None, &RenameValidation::Unchanged),
            Ok(Some("Type a new name."))
        );
        let refused = RenameValidation::Invalid("R2 is already used.".to_owned());
        assert_eq!(
            rename_status(refused.message(), &refused),
            Err("R2 is already used.")
        );
    }

    #[test]
    fn net_labels_allow_case_insensitive_aliases_and_keep_stable_id() {
        let mut schematic = SchematicState::default();
        let first = schematic.add_net_label(Point::new(0, 0), "sense".to_owned());
        schematic.add_net_label(Point::new(10, 0), "SENSE".to_owned());
        let expected = schematic
            .document()
            .net_labels
            .iter()
            .find(|label| label.id == first)
            .unwrap()
            .clone();
        let commit = match validate_draft(
            &schematic,
            &RenameSelectionTarget::NetLabel(expected),
            "gain_node",
            None,
        ) {
            RenameValidation::Valid(commit) => commit,
            other => panic!("expected valid label rename, got {other:?}"),
        };

        let mut state = DesignTestHost::default();
        state.model.schematic = schematic;
        assert!(apply_commit(&mut state, *commit).unwrap());
        let renamed = state
            .model
            .schematic
            .document()
            .net_labels
            .iter()
            .find(|label| label.id == first)
            .unwrap();
        assert_eq!(renamed.id, first);
        assert_eq!(renamed.name, "gain_node");
    }

    #[test]
    fn declared_bus_rename_preserves_range_and_uses_semantic_undo() {
        let mut schematic = SchematicState::default();
        let bus = Bus::segment(
            71,
            Point::new(0, 0),
            Point::new(10, 0),
            Some(BusDeclaration::parse("DATA[7:0]").unwrap()),
        )
        .unwrap();
        schematic.document_mut_for_test().buses.push(bus.clone());
        let commit =
            match validate_draft(&schematic, &RenameSelectionTarget::Bus(bus), "ADDR", None) {
                RenameValidation::Valid(commit) => commit,
                other => panic!("expected valid bus rename, got {other:?}"),
            };

        let mut state = DesignTestHost::default();
        state.model.schematic = schematic;
        assert!(apply_commit(&mut state, *commit).unwrap());
        let named = |state: &DesignTestHost| {
            let bus = &state.model.schematic.document().buses[0];
            assert_eq!(bus.id, 71);
            bus.declaration.as_ref().unwrap().to_string()
        };
        assert_eq!(named(&state), "ADDR[7:0]");

        // The names that read the bus follow it, so the rename is a step of
        // the project, and the only one.
        let staged = state.model.stage_project_undo().unwrap();
        let mut effects = Default::default();
        let applied = state
            .model
            .apply_project_step(staged.expect("one step"), None, &mut effects)
            .unwrap();
        state.model.finish_project_step(applied).unwrap();
        assert_eq!(named(&state), "DATA[7:0]");
        assert!(state.model.stage_project_undo().unwrap().is_none());
        assert!(!state.model.schematic.undo());
    }

    /// A bus drawn without a name is named by Rename with its width; a bare
    /// name, which says nothing of the width, is refused with what to type.
    #[test]
    fn rename_names_an_unnamed_bus_with_its_width() {
        let mut schematic = SchematicState::default();
        let bus = Bus::segment(72, Point::new(0, 0), Point::new(10, 0), None).unwrap();
        schematic.document_mut_for_test().buses.push(bus.clone());
        let target = RenameSelectionTarget::Bus(bus);
        match validate_draft(&schematic, &target, "DATA", None) {
            RenameValidation::Invalid(message) => {
                assert!(message.contains("NAME[msb:lsb]"), "{message}");
            }
            other => panic!("a bare name was not refused: {other:?}"),
        }
        let commit = match validate_draft(&schematic, &target, "DATA[3:0]", None) {
            RenameValidation::Valid(commit) => commit,
            other => panic!("expected a valid bus naming, got {other:?}"),
        };

        let mut state = DesignTestHost::default();
        state.model.schematic = schematic;
        assert!(apply_commit(&mut state, *commit).unwrap());
        assert_eq!(
            bus_by_id(&state, 72).declaration.map(|d| d.to_string()),
            Some("DATA[3:0]".to_owned())
        );
    }

    /// A named bus is renamed by its name alone. Bits typed after the name are
    /// answered with the name to enter, and a name no bus can have with what
    /// a bus name is.
    #[test]
    fn a_bus_name_that_is_refused_says_what_to_enter() {
        let mut schematic = SchematicState::default();
        let ends = (Point::new(0, 0), Point::new(10, 0));
        let bus = Bus::segment(72, ends.0, ends.1, Some(declaration("DATA[3:0]"))).unwrap();
        schematic.document_mut_for_test().buses.push(bus.clone());
        let target = RenameSelectionTarget::Bus(bus);
        for (typed, said) in [
            (
                "BITS[7:0]",
                "Enter the name without its bits, such as BITS. The bus keeps its bits [3:0].",
            ),
            (
                "4BITS",
                "A bus name begins with a letter or an underscore, and the rest is letters, \
                 digits, underscores, periods and dollar signs.",
            ),
        ] {
            match validate_draft(&schematic, &target, typed, None) {
                RenameValidation::Invalid(message) => assert_eq!(message, said),
                other => panic!("{typed} was not refused: {other:?}"),
            }
        }
    }

    #[cfg(test)]
    fn declaration(text: &str) -> crate::state::BusDeclaration {
        crate::state::BusDeclaration::parse(text).unwrap()
    }

    #[cfg(test)]
    fn bus_by_id(state: &DesignTestHost, id: u64) -> Bus {
        state
            .model
            .schematic
            .document()
            .buses
            .iter()
            .find(|bus| bus.id == id)
            .unwrap()
            .clone()
    }

    /// `DATA[7:0]` with a multi-bit `DATA[3:0]` tap ending at (50, 20) on
    /// the active sheet, optionally on a `DATA[3:0]` bus there, and on a
    /// second sheet a `DATA[3:0]` bus passing through that same point.
    /// Returns the tapped bus, the active-sheet destination, and the bus on
    /// the other sheet.
    #[cfg(test)]
    fn tap_over_another_sheets_bus(state: &mut DesignTestHost) -> (u64, u64, u64) {
        use crate::state::{BusSlice, BusTapOrientation, SheetDefinition};
        let schematic = &mut state.model.schematic;
        let source = schematic
            .add_bus(
                vec![Point::new(0, 0), Point::new(100, 0)],
                Some(declaration("DATA[7:0]")),
            )
            .unwrap();
        let target = schematic
            .add_bus(
                vec![Point::new(0, 20), Point::new(100, 20)],
                Some(declaration("DATA[3:0]")),
            )
            .unwrap();
        schematic
            .place_bus_tap(
                source,
                Point::new(50, 0),
                Point::new(50, 20),
                BusSlice::parse("DATA[3:0]").unwrap(),
                BusTapOrientation::Down,
            )
            .unwrap();
        let hidden = schematic
            .add_bus(
                vec![Point::new(50, 10), Point::new(50, 40)],
                Some(declaration("DATA[3:0]")),
            )
            .unwrap();
        let document = state.model.schematic.document();
        let ids: Vec<u64> = document
            .buses
            .iter()
            .map(|bus| bus.id)
            .chain(document.bus_taps.iter().map(|tap| tap.id))
            .collect();
        let key = state
            .model
            .workspace
            .content
            .active_schematic_reference()
            .key();
        let management = &mut state.model.workspace.content.design_management;
        let first = management
            .bootstrap_for_cell_view(&key, "Sheet 1", ids)
            .unwrap();
        let catalog = management.sheet_catalog_mut(&key).unwrap();
        let second = catalog
            .create_sheet(
                SheetDefinition {
                    name: "Sheet 2".to_owned(),
                },
                Some(first),
            )
            .unwrap();
        catalog
            .assign_objects(catalog.revision(), second, [hidden])
            .unwrap();
        catalog.set_active(first).unwrap();
        (source, target, hidden)
    }

    #[test]
    fn a_bus_rename_is_not_refused_over_another_sheets_bus() {
        let mut state = DesignTestHost::default();
        let (source, target, hidden) = tap_over_another_sheets_bus(&mut state);

        let commit = RenameCommit::Bus {
            expected: bus_by_id(&state, source),
            declaration: declaration("ADDR[7:0]"),
        };
        apply_commit(&mut state, commit)
            .expect("the tap has one destination on this sheet, which is renamed with it");

        assert_eq!(
            bus_by_id(&state, target).declaration,
            Some(declaration("ADDR[3:0]"))
        );
        // The bus of that name on the other sheet is the same bus.
        assert_eq!(
            bus_by_id(&state, hidden).declaration,
            Some(declaration("ADDR[3:0]"))
        );
    }

    /// The form of the one selected object, as Edit opens it.
    #[cfg(test)]
    fn opened(state: &DesignTestHost) -> RenameSelectionDialogState {
        let mut dialog = RenameSelectionDialogState::default();
        assert!(open_selected_object_rename(
            &mut dialog,
            false,
            &state.model
        ));
        dialog
    }

    /// Type `name` into the form and rename.
    #[cfg(test)]
    fn rename_to(state: &mut DesignTestHost, dialog: &RenameSelectionDialogState, name: &str) {
        let target = dialog.target.as_ref().expect("an open form");
        let sheets = state.model.active_sheet_catalog();
        let validation = validate_draft(&state.model.schematic, target, name, sheets);
        let RenameValidation::Valid(commit) = validation else {
            panic!("{name} was refused: {validation:?}");
        };
        assert!(apply_commit(state, *commit).unwrap());
    }

    /// A label elsewhere names a bit of the bus and is joined to it by that
    /// name, so it is renamed with the bus and the form counts it.
    #[test]
    fn a_bus_takes_the_labels_of_its_bits_to_the_new_name() {
        use crate::state::{BusSlice, BusTapOrientation};
        let mut state = DesignTestHost::default();
        let schematic = &mut state.model.schematic;
        let ends = vec![Point::new(0, 0), Point::new(100, 0)];
        let bus = schematic.add_bus(ends, Some(declaration("DATA[3:0]")));
        let bus = bus.unwrap();
        for bit in 0..4 {
            let from = Point::new(20 * (bit + 1), 0);
            let slice = BusSlice::parse(&format!("DATA[{bit}]")).unwrap();
            let down = BusTapOrientation::Down;
            let to = from + Point::new(0, 20);
            schematic.place_bus_tap(bus, from, to, slice, down).unwrap();
            let far = Point::new(300, 20 * bit);
            schematic.add_net_label(far, format!("DATA[{bit}]"));
        }
        schematic.session.editor.selection.select_only_bus(bus);

        let dialog = opened(&state);
        let says = Some("Renames 4 taps and 4 labels with it.");
        assert_eq!(dialog.reach.as_deref(), says);
        rename_to(&mut state, &dialog, "BITS");
        let document = state.model.schematic.document();
        let taps = document.bus_taps.iter().map(|tap| tap.slice.to_string());
        let labels = document.net_labels.iter().map(|label| label.name.clone());
        let bits = ["BITS[0]", "BITS[1]", "BITS[2]", "BITS[3]"];
        assert_eq!(taps.collect::<Vec<_>>(), bits);
        assert_eq!(labels.collect::<Vec<_>>(), bits);
    }

    /// Two sheets, each with a wire that an off-sheet connector named `dac`
    /// carries to the other. Returns the two connectors, the second on the
    /// sheet in front.
    #[cfg(test)]
    fn connected_sheets(state: &mut DesignTestHost) -> [u64; 2] {
        use crate::state::{NetLabel, Wire};
        use rspice_design_model::design_management::CrossSheetPortDirection;
        let ends = [Point::new(0, 0), Point::new(100, 0)];
        let document = state.model.schematic.document_mut_for_test();
        for (wire, label) in [(11, 21), (12, 22)] {
            document.wires.push(Wire::new(wire, ends.to_vec()));
            let direction = CrossSheetPortDirection::Output;
            let connector = NetLabel::off_sheet(label, ends[1], "dac", direction);
            document.net_labels.push(connector);
        }
        state.move_to_a_second_sheet(&[12, 22]);
        [21, 22]
    }

    /// A connector's name is the net it carries, so its new name goes to the
    /// connector on the other sheet, and so does the net's from its wire.
    #[test]
    fn a_net_is_renamed_on_every_sheet_its_connectors_carry_it_to() {
        for by_wire in [false, true] {
            let mut state = DesignTestHost::default();
            let [_, picked] = connected_sheets(&mut state);
            let selection = &mut state.model.schematic.session.editor.selection;
            if by_wire {
                selection.select_only_wire(12);
            } else {
                selection.select_only_net_label(picked);
            }

            let dialog = opened(&state);
            assert_eq!(dialog.draft, "dac");
            assert_eq!(dialog.reach.as_deref(), Some("Renames 2 labels."));
            rename_to(&mut state, &dialog, "vout");
            let labels = &state.model.schematic.document().net_labels;
            assert!(labels.iter().all(|label| label.name == "vout"));
        }
    }

    /// A plain label picked by itself is moved to another net by its new name,
    /// and the label beside it keeps the old one.
    #[test]
    fn a_plain_label_picked_by_itself_renames_only_itself() {
        let mut state = DesignTestHost::default();
        let schematic = &mut state.model.schematic;
        let picked = schematic.add_net_label(Point::new(0, 0), "sense".to_owned());
        schematic.add_net_label(Point::new(100, 0), "sense".to_owned());
        let selection = &mut schematic.session.editor.selection;
        selection.select_only_net_label(picked);

        let dialog = opened(&state);
        assert_eq!(dialog.reach, None);
        rename_to(&mut state, &dialog, "gain");
        let labels = &state.model.schematic.document().net_labels;
        assert_eq!([&labels[0].name, &labels[1].name], ["gain", "sense"]);
    }

    /// The bus names the wire at its tap, so a label elsewhere that writes the
    /// bit cannot take the net to another name: the bus has to.
    #[test]
    fn a_bit_of_a_bus_is_renamed_by_its_bus() {
        use crate::state::{BusSlice, BusTapOrientation, Wire};
        let mut state = DesignTestHost::default();
        let schematic = &mut state.model.schematic;
        let ends = vec![Point::new(0, 0), Point::new(100, 0)];
        let bus = schematic.add_bus(ends, Some(declaration("DATA[3:0]")));
        let (from, tap) = (Point::new(20, 0), Point::new(20, 20));
        let slice = BusSlice::parse("DATA[0]").unwrap();
        let down = BusTapOrientation::Down;
        schematic
            .place_bus_tap(bus.unwrap(), from, tap, slice, down)
            .unwrap();
        let far = Point::new(300, 0);
        let document = schematic.document_mut_for_test();
        document
            .wires
            .push(Wire::new(101, vec![tap, Point::new(20, 80)]));
        document
            .wires
            .push(Wire::new(102, vec![far, Point::new(300, 80)]));
        schematic.add_net_label(far, "DATA[0]".to_owned());
        let selection = &mut schematic.session.editor.selection;
        selection.select_only_wire(102);

        let target = opened(&state).target.expect("the net");
        let schematic = &mut state.model.schematic;
        let refused = validate_draft(schematic, &target, "ready", None);
        assert_eq!(
            refused.message(),
            Some("DATA[0] is a bit of the bus DATA. Rename the bus, or give its tap another bit.")
        );

        // A label on the tapped wire too keeps the net whole under any name.
        schematic.add_net_label(tap, "DATA[0]".to_owned());
        let selection = &mut state.model.schematic.session.editor.selection;
        selection.select_only_wire(102);
        let dialog = opened(&state);
        assert_eq!(dialog.reach.as_deref(), Some("Renames 2 labels."));
        rename_to(&mut state, &dialog, "ready");
    }
}
