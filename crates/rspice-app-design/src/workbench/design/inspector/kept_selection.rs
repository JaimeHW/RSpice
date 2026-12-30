//! What the inspector's panel over several instances is drawn from, derived
//! once for a selection and a state of the drawing and kept until either
//! changes: the table's rows and widths, the fields the instances share, the
//! form they stand on, and what the followers among them follow.

use std::collections::BTreeSet;
use std::sync::Arc;

use egui::Ui;
use rspice_design::schematic::component::{ModelRequirement, UnchosenModel};
use rspice_design::schematic::selection::Selection;
use rspice_model_library::lookup::ModelLookup;
use rspice_schematic_editor::component_properties::{PropertyForm, property_form};
use rspice_ui_kit::widgets::CheckState;
use rspice_ui_kit::widgets::table::{Cell, fitted_standard_width};

use super::component::{FollowerOf, component_title_kind, follower_of};

use super::selection::instance_value;
use crate::schematic::view::sheet_visibility::{self, SheetScope};
use crate::schematic::view::simulation_exclusion::exclusion_state;
use crate::state::{Component, ComponentType};
use crate::workbench::app::dialogs::selection::shared_properties::{
    SharedField, instances, selected_instances, shared_fields, shared_sheet,
};
use crate::workbench::app_state::Model;
use crate::workbench::slots::DesignState;

/// What the panel is read from. Equal reads give an equal panel.
#[derive(Debug, Clone)]
struct SelectionRead {
    selection: Selection,
    scope: SheetScope,
    view: String,
    drawing: u64,
    sheets: u64,
    stimuli: u64,
    cells: u64,
    models: Arc<ModelLookup>,
}

impl SelectionRead {
    fn of(model: &Model, scope: SheetScope) -> Self {
        let content = &model.workspace.content;
        Self {
            selection: model.schematic.session.editor.selection.clone(),
            scope,
            view: content.active_schematic_reference().key(),
            drawing: model.schematic.editor_ref().design.content_stamp(),
            sheets: crate::workbench::design::navigator::hierarchy_tree::sheets_stamp(model),
            stimuli: content.stimulus_library.stamp(),
            cells: model.library_manager.content_stamp(),
            models: model.model_lookup(),
        }
    }

    /// Whether what was read as `self` still stands. A drag moves the
    /// drawing on every frame and changes no value, so it stands until the
    /// drop.
    fn stands(&self, model: &Model, scope: SheetScope) -> bool {
        let content = &model.workspace.content;
        let drawing = model.schematic.editor_ref().design.content_stamp();
        self.scope == scope
            && (self.drawing == drawing || model.canvas_gesture_in_progress())
            && self.stimuli == content.stimulus_library.stamp()
            && self.cells == model.library_manager.content_stamp()
            && self.sheets
                == crate::workbench::design::navigator::hierarchy_tree::sheets_stamp(model)
            && Arc::ptr_eq(&self.models, &model.model_lookup())
            && self.view == content.active_schematic_reference().key()
            && self.selection == model.schematic.session.editor.selection
    }
}

/// The widths a table's words need, measured at one scale of the screen.
#[derive(Debug, Clone, Copy)]
pub(super) struct InstanceWidths {
    pub names: f32,
    pub kinds: f32,
    pub values: f32,
}

/// The panel as last derived. Runtime only.
#[derive(Debug, Clone, Default)]
pub struct KeptSelection {
    held: Option<(SelectionRead, Arc<SelectedInstances>)>,
    widths: Option<(f32, InstanceWidths)>,
}

/// The selected objects in the reading scope, as the panel shows them.
#[derive(Debug)]
pub(super) struct SelectedInstances {
    /// How many objects of every kind are selected.
    pub total: usize,
    /// The instances among them, in the drawing's order.
    pub ids: Vec<u64>,
    /// Whether those are left out of simulation.
    pub excluded: CheckState,
    /// A row for each instance: its name, its kind and its value.
    pub rows: Vec<[Cell; 3]>,
    /// What the instances share, where the form can edit them together.
    pub shared: Option<SharedParameters>,
}

/// The properties the selected instances share and the form they stand on.
#[derive(Debug)]
pub(super) struct SharedParameters {
    pub ids: Vec<u64>,
    /// The first one's kind, which is all of theirs where `same_kind`.
    pub kind: ComponentType,
    pub same_kind: bool,
    pub fields: Vec<SharedField>,
    pub form: PropertyForm,
    /// The followers among the parts, and what they follow: one stimulus by
    /// name, else how many follow.
    pub followers: Option<(Vec<u64>, FollowerOf)>,
    /// The model every part names as its value, where they are of one kind
    /// and that kind's value is its model, as a diode's, a transistor's or a
    /// FET's is.
    pub model: Option<SharedModel>,
}

/// What the parts' Model row says beside its field.
#[derive(Debug)]
pub(super) struct SharedModel {
    /// The kind every part is of.
    pub kind: ComponentType,
    /// The model every part lacks, where all of them lack the same one.
    pub requirement: Option<ModelRequirement>,
    /// Whether every part runs the standard SPICE defaults.
    pub standard_defaults: bool,
    /// The library the model is bound from, where every part names the same.
    pub library: Option<String>,
}

#[cfg(test)]
thread_local! {
    /// Times this thread derived the panel over several instances.
    pub(super) static DERIVED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl KeptSelection {
    /// The panel for what is selected in `scope`, derived anew only where
    /// something it is read from has changed.
    pub(super) fn read(
        &mut self,
        design: &DesignState,
        model: &Model,
        scope: SheetScope,
    ) -> Arc<SelectedInstances> {
        if let Some((read, held)) = &self.held
            && read.stands(model, scope)
        {
            return Arc::clone(held);
        }
        #[cfg(test)]
        DERIVED.set(DERIVED.get() + 1);
        let derived = Arc::new(SelectedInstances::of(design, model, scope));
        self.held = Some((SelectionRead::of(model, scope), Arc::clone(&derived)));
        self.widths = None;
        derived
    }

    /// The widths `rows` need, the rows [`Self::read`] last gave, measured
    /// once for them and for each scale of the screen.
    pub(super) fn widths(&mut self, ui: &Ui, rows: &[[Cell; 3]]) -> InstanceWidths {
        let scale = ui.ctx().pixels_per_point();
        if let Some((measured, widths)) = self.widths
            && measured == scale
        {
            return widths;
        }
        // Each kind is measured once, however many parts share it.
        let kinds = rows
            .iter()
            .map(|row| row[1].text.as_str())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(Cell::text)
            .collect::<Vec<_>>();
        let widths = InstanceWidths {
            names: fitted_standard_width(ui, "Instance", rows.iter().map(|row| &row[0])),
            kinds: fitted_standard_width(ui, "Kind", &kinds),
            values: fitted_standard_width(ui, "Value", rows.iter().map(|row| &row[2])),
        };
        self.widths = Some((scale, widths));
        widths
    }
}

impl SelectedInstances {
    fn of(design: &DesignState, model: &Model, scope: SheetScope) -> Self {
        let selection = &model.schematic.session.editor.selection;
        let parts = model
            .schematic
            .document()
            .components
            .iter()
            .filter(|component| selection.has_component(component.id))
            .filter(|component| sheet_visibility::object_is_in_scope(model, scope, component.id))
            .collect::<Vec<_>>();
        let total = match scope {
            SheetScope::AllSheets => selection.count(),
            SheetScope::ActiveSheet => model.selection_on_active_sheet(selection).count(),
        };
        // Each follower as it drives, as its own panel and the canvas show it.
        let library = &model.workspace.content.stimulus_library;
        let rows = parts
            .iter()
            .map(|component| {
                let driven = library.driven(component);
                [
                    Cell::text(driven.name.clone())
                        .hint(format!("Reduce the selection to {}", driven.name)),
                    Cell::text(component_title_kind(&driven)),
                    instance_value(design, &driven),
                ]
            })
            .collect();
        let ids = parts.iter().map(|part| part.id).collect::<Vec<_>>();
        Self {
            total,
            excluded: exclusion_state(&model.schematic, &ids),
            ids,
            rows,
            shared: SharedParameters::of(design, model),
        }
    }
}

impl SharedParameters {
    /// What the selection shares: nothing unless every selected object is an
    /// instance the form can edit and they share a property it shows.
    fn of(design: &DesignState, model: &Model) -> Option<Self> {
        let registry = &design.property_registry;
        let ids = selected_instances(registry, model)?;
        let fields = shared_fields(registry, model, &ids);
        let parts = instances(model, &ids);
        let first = *parts.first()?;
        let sheet = shared_sheet(registry, model, first)?;
        let mut shared = crate::state::PropertySheet::new();
        for field in &fields {
            if let Some(definition) = sheet.get(&field.key) {
                shared.add(definition.clone());
            }
        }
        let values = rspice_design::properties::component::collect_properties_with_sheet(
            first,
            Some(&sheet),
        );
        let form = property_form(&shared, first.kind, &values, None);
        form.rows().next()?;
        let same_kind = parts.iter().all(|part| part.kind == first.kind);
        Some(Self {
            kind: first.kind,
            same_kind,
            fields,
            form,
            followers: followers(model, &parts),
            model: (same_kind
                && crate::properties::property_bridge::get_primary_property_name(first.kind)
                    == "model")
                .then(|| SharedModel::of(first.kind, &parts)),
            ids,
        })
    }
}

/// The followers among `parts` with what they follow, as one line says it.
fn followers(model: &Model, parts: &[&Component]) -> Option<(Vec<u64>, FollowerOf)> {
    let following = parts
        .iter()
        .filter_map(|part| Some((part.id, follower_of(model, part)?)))
        .collect::<Vec<_>>();
    let (_, first) = following.first()?;
    let mut follower = if following.iter().all(|(_, other)| other == first) {
        first.clone()
    } else {
        FollowerOf::Stimulus("several stimuli".to_owned())
    };
    if following.len() < parts.len()
        && let FollowerOf::Stimulus(name) = &mut follower
    {
        *name = format!("{name} ({} of {} parts)", following.len(), parts.len());
    }
    Some((following.iter().map(|(id, _)| *id).collect(), follower))
}

impl SharedModel {
    fn of(kind: ComponentType, parts: &[&Component]) -> Self {
        let unchosen = parts
            .iter()
            .map(|part| part.unchosen_model())
            .collect::<Vec<_>>();
        let requirement = match unchosen.first() {
            Some(first @ Some(UnchosenModel::MustBeChosen(requirement)))
                if unchosen.iter().all(|other| other == first) =>
            {
                Some(*requirement)
            }
            _ => None,
        };
        let libraries = parts
            .iter()
            .map(|part| crate::state::parse_params_string(&part.params).remove("model_library"))
            .collect::<Vec<_>>();
        Self {
            kind,
            requirement,
            standard_defaults: unchosen
                .iter()
                .all(|unchosen| matches!(unchosen, Some(UnchosenModel::StandardDefaults(_)))),
            library: libraries
                .first()
                .cloned()
                .flatten()
                .filter(|first| libraries.iter().all(|other| other.as_ref() == Some(first))),
        }
    }
}
