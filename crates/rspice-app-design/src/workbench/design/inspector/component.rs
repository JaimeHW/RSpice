//! The component inspector: identity, model binding, parameters, terminals.
//!
//! Every editable field validates before it commits and reports the rejection
//! in place, so an invalid value is never written and never silently reverted
//! either. Operating-point and SoA rows are shown only when the retained run
//! actually matches the current design — a stale result is reported as stale
//! rather than displayed as this component's state.

use super::*;
use crate::schematic::view::scene::device_engine_name;
use crate::workbench::framework::command_registry::ids;
pub use rspice_design::schematic::component::pin_as_drawn;
pub use rspice_schematic_editor::component_properties::{
    SOURCE_FUNCTION, function_keyword, source_functions,
};

pub fn component_panel(
    ui: &mut Ui,
    cx: &mut Cx<'_, DesignFeature>,
    id: u64,
    sheet: &SheetConnectivity,
) {
    // A follower is shown as it drives: its stimulus's type, level and shape
    // beside its own fields, which is the line it writes.
    let Some(component) = cx
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == id)
        .map(|component| {
            cx.model
                .workspace
                .content
                .stimulus_library
                .driven(component)
                .into_owned()
        })
    else {
        cx.state.inspector_yields_to_sheet = true;
        return;
    };
    let evidence = component_model_evidence(cx.model, &component);
    // The design root is implicit: on the top sheet the path says nothing.
    let occurrence = containing_occurrence_path(cx.model);
    let routes = component_routes(cx, &component);
    let mut buttons = vec![Button::new("Properties\u{2026}")];
    if !routes.is_empty() {
        buttons.push(crate::workbench::design_system::title_menu_button());
    }
    // A part with no name of its own, a ground, is titled by what it is.
    let kind = component_title_kind(&component);
    let (title, kind) = if component.name.trim().is_empty() {
        (kind.as_str(), None)
    } else {
        (component.name.as_str(), Some(kind.as_str()))
    };
    let pressed = object_title_with(
        ui,
        title,
        kind,
        (occurrence != "/").then_some(occurrence.as_str()),
        buttons,
    );
    // On a read-only document the editor opens with every field read-only.
    let mut action = pressed
        .first()
        .is_some_and(egui::Response::clicked)
        .then_some(ComponentAction::Properties);
    if let Some(more) = pressed.get(1) {
        let rows = routes
            .iter()
            .map(|(label, _)| (label.as_str(), None))
            .collect::<Vec<_>>();
        if let Some(index) = crate::workbench::design_system::title_menu(more, &rows) {
            action = Some(routes[index].1.clone());
        }
    }
    if let Some(action) = action {
        take_component_action(cx, &component, action);
    }

    let declared = crate::state::parse_params_string(&component.params);
    let contract = inline_parameter_contract(cx.state, cx.model, &component, &declared);
    // One label column down the whole panel, at the x every part's panel
    // puts it, so the fields start on one edge whichever part is selected.
    let labels = super::inspector_label_width(ui, contract.iter().map(|row| row.label.as_str()));
    crate::workbench::design_system::label_column(ui, labels, |ui| {
        identity_section_with(ui, cx, &component, &contract);
        let excluded = rspice_ui_kit::widgets::CheckState::of(
            usize::from(component.is_excluded_from_simulation()),
            1,
        );
        simulation_exclusion_row(ui, cx, &[component.id], excluded);
        terminals_section(ui, cx, &component, sheet);
        parameters_section_with(ui, cx, &component, &evidence, &contract);
        operating_point(ui, cx, &component);
        component_checks(ui, cx, &component);
    });
}

/// The occurrence the inspected component sits in.
///
/// The title names the component beside this, so the path carries the
/// enclosing instances and stops there — and the design root is implicit, so an
/// inspected component on the top sheet reports `/`.
pub(super) fn containing_occurrence_path(model: &Model) -> String {
    model.workspace.content.occurrence_path().to_string()
}

/// What a component is, for its title and wherever a part's kind is named:
/// a built-in's catalog name ("BSIM-BULK"), a cell instance's cell, else the
/// name of the palette row that places its device in its drawing ("Zener
/// Diode").
pub fn component_title_kind(component: &Component) -> String {
    component.library_cell.as_ref().map_or_else(
        || {
            rspice_schematic_editor::part_kind_name(
                component.kind,
                component.symbol_variant.as_deref(),
            )
            .into_owned()
        },
        |binding| binding.master_name().to_owned(),
    )
}

/// The view a cell instance binds, by its name. A primitive binds none: its
/// symbol is the device's own.
pub(super) fn instance_view(component: &Component) -> Option<&str> {
    component
        .library_cell
        .as_ref()
        .map(|binding| binding.view.trim())
        .filter(|view| !view.is_empty())
}

/// The instance's own rows, under the title band with no heading of their
/// own: its name, what it is an instance of, and what it is drawn as.
pub fn identity_section(ui: &mut Ui, cx: &mut Cx<'_, DesignFeature>, component: &Component) {
    let declared = crate::state::parse_params_string(&component.params);
    let contract = inline_parameter_contract(cx.state, cx.model, component, &declared);
    identity_section_with(ui, cx, component, &contract);
}

/// [`identity_section`] over the part's parameter rows, read once for the
/// whole panel.
fn identity_section_with(
    ui: &mut Ui,
    cx: &mut Cx<'_, DesignFeature>,
    component: &Component,
    contract: &[InlineParameterContract],
) {
    crate::workbench::design_system::section_block_gap(ui);
    let instance_rejection = edit_row(ui, cx, component, InlineEditField::Instance, "Name");
    field_rejection_slot(
        ui,
        cx.wb,
        component.id,
        &InlineEditField::Instance,
        instance_rejection.as_deref(),
    );
    // A built-in or a generated module runs the model its contract names, and
    // the Model row under Parameters states it; it has no value. The value of
    // any part but a cell is a property of its sheet, and that property's row,
    // under its own name, stands among the parameters.
    let runs_contract = component
        .library_cell
        .as_ref()
        .is_some_and(|binding| binding.is_executable_builtin());
    // An instance of a module is its cell, which the Cell row names: its
    // value is that name, not a value of its own.
    let module_cell = cx
        .model
        .module_instance_cell(component)
        .map(|(cell, library, view)| (cell.to_owned(), library.to_owned(), view.to_owned()));
    if component.kind == ComponentType::CellInstance
        && !runs_contract
        && module_cell.is_none()
        && !component.value.trim().is_empty()
    {
        // What a cell letters in place of its own name.
        let rejection = edit_row(ui, cx, component, InlineEditField::Value, "Caption");
        field_rejection_slot(
            ui,
            cx.wb,
            component.id,
            &InlineEditField::Value,
            rejection.as_deref(),
        );
    }
    if let Some((cell, library, view)) = module_cell {
        crate::workbench::design_system::property_row_noted(
            ui,
            "Cell",
            &cell,
            &format!("\u{b7} {library}"),
        );
        property_row(ui, "View", &view);
    } else {
        if let Some(binding) = component.library_cell.as_ref() {
            property_row(
                ui,
                "Library cell",
                &format!("{}/{}", binding.library, binding.master_name()),
            );
        }
        if let Some(view) = instance_view(component) {
            property_row(ui, "View", view);
        }
    }
    sheet_row(ui, cx.model, component.id);
    // The symbol it is drawn with says what the part is, not how it
    // behaves, and stands with its name rather than among its parameters.
    // Its rows are the sheet's own, never an undeclared value to remove.
    for row in contract.iter().filter(|row| row.is_identity()) {
        parameter_row(ui, cx, component, row, &ModuleRows::default());
    }
}

/// Whether the parts `ids` names are left out of simulation, `state`, as a switch:
/// on when every one is, off when none is, and off with "Mixed" after it when
/// they differ. A press is one step of the history; on a mixed set it leaves
/// every part out, as a first press would one part.
pub(super) fn simulation_exclusion_row(
    ui: &mut Ui,
    cx: &mut Cx<'_, DesignFeature>,
    ids: &[u64],
    state: rspice_ui_kit::widgets::CheckState,
) {
    use crate::schematic::view::simulation_exclusion::{
        EXCLUDE_FROM_SIMULATION, set_excluded_from_simulation,
    };
    use rspice_ui_kit::widgets::CheckState;
    let editable = !cx.model.schematic_edit_read_only();
    let response = ui
        .push_id(("design-inspector-exclude-from-simulation", ids), |ui| {
            crate::workbench::design_system::property_row_switch_noted(
                ui,
                EXCLUDE_FROM_SIMULATION,
                state == CheckState::On,
                editable,
                (state == CheckState::Mixed)
                    .then_some(crate::workbench::app::dialogs::selection::shared_properties::MIXED),
            )
        })
        .inner;
    if response.changed()
        && commit_pending_inspector_edit(cx.model, cx.wb)
        && set_excluded_from_simulation(&mut cx.model.schematic, ids, state.pressed()).is_some()
    {
        rspice_app_runs::workbench::preflight::invalidate(
            &mut cx.runs.preflight,
            &mut *cx.handles.run_controller,
        );
    }
}

/// What the title band's buttons and menu can do for one instance.
#[derive(Debug, Clone)]
pub(super) enum ComponentAction {
    Properties,
    OpenSymbol(CellViewRef),
    Descend,
    ShowInNetlist,
    OpenModelSource(ComponentModelSourceTarget),
    /// Edit the model the instance runs in the Models workspace's editor,
    /// whose Back returns here.
    EditModel {
        library: String,
        model: String,
    },
    /// Choose an op-amp subcircuit to take the ideal op-amp's place.
    ChooseModel,
}

/// The routes the design can take from one instance, for the title band's
/// menu beside Properties: its symbol, its master, its netlist card and its
/// model's source, each listed only where the design can follow it.
pub(super) fn component_routes(
    cx: &Cx<'_, DesignFeature>,
    component: &Component,
) -> Vec<(String, ComponentAction)> {
    let symbol_view = component
        .library_cell
        .as_ref()
        .map(|binding| {
            CellViewRef::new(
                binding.library.clone(),
                binding.cell.clone(),
                "symbol".to_owned(),
            )
        })
        .filter(|reference| {
            cx.model
                .library_manager
                .get_library(&reference.library)
                .and_then(|library| library.get_cell(&reference.cell))
                .and_then(|cell| cell.get_view(&reference.view))
                .is_some()
        });
    let symbol_writable = symbol_view.as_ref().is_some_and(|reference| {
        cx.model
            .library_manager
            .get_library(&reference.library)
            .is_some_and(|library| !library.read_only)
    });
    let model_source = component_model_source_target(cx.model, component);
    let hierarchy_master =
        crate::workbench::app::hierarchy_master_for_component(cx.model, component.id)
            .map(|(_, reference)| reference);
    let mut routes: Vec<(String, ComponentAction)> = Vec::new();
    if let Some(reference) = symbol_view {
        let label = if symbol_writable {
            "Edit symbol\u{2026}"
        } else {
            "Open symbol\u{2026}"
        };
        routes.push((label.to_owned(), ComponentAction::OpenSymbol(reference)));
    }
    if let Some(reference) = hierarchy_master.as_ref() {
        routes.push((
            format!("Descend into {}", reference.cell),
            ComponentAction::Descend,
        ));
    }
    // The deck the instance emits is part of its identity; the jump
    // generates the deck first and says so when it states no card.
    if cx.foreign_available(ids::SHOW_IN_NETLIST) {
        routes.push(("Show in netlist".to_owned(), ComponentAction::ShowInNetlist));
    }
    // The ideal op-amp has no Model row to put Choose model… beside: a
    // subcircuit chosen for it takes its place.
    if component.kind == ComponentType::OpAmp && !cx.model.schematic_edit_read_only() {
        routes.push((CHOOSE_MODEL.to_owned(), ComponentAction::ChooseModel));
    }
    if let Some(target) = model_source {
        // A card a model file holds is edited in the Models workspace.
        let edit = match &target {
            ComponentModelSourceTarget::Catalog { library, model } => {
                Some(ComponentAction::EditModel {
                    library: library.clone(),
                    model: model.clone(),
                })
            }
            ComponentModelSourceTarget::VerilogA(_) | ComponentModelSourceTarget::Undefined(_) => {
                None
            }
        };
        // A module's source is its cell view, which opens as a tab, so the
        // row says so in the canvas menu's words.
        let label = match &target {
            ComponentModelSourceTarget::Catalog { .. }
            | ComponentModelSourceTarget::Undefined(_) => SHOW_IN_MODELS,
            ComponentModelSourceTarget::VerilogA(_) => "Open Verilog-A view",
        };
        routes.push((label.to_owned(), ComponentAction::OpenModelSource(target)));
        if let Some(edit) = edit {
            routes.push((EDIT_MODEL.to_owned(), edit));
        }
    }
    routes
}

/// What the title band's menu offers for one instance, in its words.
pub fn component_route_labels(cx: &Cx<'_, DesignFeature>, component: &Component) -> Vec<String> {
    component_routes(cx, component)
        .into_iter()
        .map(|(label, _)| label)
        .collect()
}

fn take_component_action(
    cx: &mut Cx<'_, DesignFeature>,
    component: &Component,
    action: ComponentAction,
) {
    match action {
        ComponentAction::Properties => {
            crate::workbench::app::actions::property_edit::open_property_editor_in(
                &mut cx.state.property_form_parts(),
                cx.model,
                cx.wb,
                component.id,
            );
        }
        ComponentAction::OpenSymbol(reference) => {
            // Edited from its instance, the symbol is a descent from it, as
            // Virtuoso's Descend Edit is: the breadcrumb names the instance
            // and Return comes back to the sheet. A symbol that cannot be
            // edited there opens to read.
            let in_place = crate::workbench::app::actions::workspace::symbol_in_place::selected_symbol_in_place_target(cx.model)
                .is_ok_and(|(id, symbol)| id == component.id && symbol == reference);
            let mut navigation = cx.state.navigation_parts(cx.model, cx.wb, cx.runs);
            if in_place {
                navigation.edit_selected_symbol_in_place();
            } else {
                navigation.open_workspace_view(reference);
            }
        }
        ComponentAction::Descend => {
            cx.state
                .navigation_parts(cx.model, cx.wb, cx.runs)
                .open_selected_instance_master();
        }
        ComponentAction::ShowInNetlist => cx.execute(ids::SHOW_IN_NETLIST),
        ComponentAction::OpenModelSource(target) => {
            if !commit_pending_inspector_edit(cx.model, cx.wb) {
                return;
            }
            match target {
                ComponentModelSourceTarget::Catalog { library, model } => {
                    cx.wb.outbox.push(RevealModel { library, model });
                }
                ComponentModelSourceTarget::Undefined(model) => {
                    cx.wb.outbox.push(RevealUndefinedModel { model });
                }
                ComponentModelSourceTarget::VerilogA(reference) => {
                    cx.state
                        .navigation_parts(cx.model, cx.wb, cx.runs)
                        .open_workspace_view(reference);
                    cx.wb.activate(Workspace::Design);
                }
            }
        }
        ComponentAction::EditModel { library, model } => {
            if commit_pending_inspector_edit(cx.model, cx.wb) {
                cx.wb.outbox.push(EditModel { library, model });
            }
        }
        ComponentAction::ChooseModel => choose_component_model(cx, component),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ComponentModelSourceTarget {
    Catalog {
        library: String,
        model: String,
    },
    VerilogA(CellViewRef),
    /// A name no model file defines: shown under Used in this design.
    Undefined(String),
}

pub(super) fn component_model_source_target(
    model: &Model,
    component: &Component,
) -> Option<ComponentModelSourceTarget> {
    if let Some(binding) = component.library_cell.as_ref() {
        let reference = CellViewRef::new(
            binding.library.clone(),
            binding.cell.clone(),
            binding.view.clone(),
        );
        let is_veriloga = model
            .library_manager
            .get_library(&reference.library)
            .and_then(|library| library.get_cell(&reference.cell))
            .and_then(|cell| cell.get_view(&reference.view))
            .is_some_and(|view| view.view_type.is_hdl_source());
        if is_veriloga {
            return Some(ComponentModelSourceTarget::VerilogA(reference));
        }
    }
    catalog_model_location(model, component)
        .map(|(library, model)| ComponentModelSourceTarget::Catalog { library, model })
        .or_else(|| undefined_model(model, component).map(ComponentModelSourceTarget::Undefined))
}

/// The model `component` names, where no model file of the project
/// defines it: the name the Models page lists under Used in this design.
pub fn undefined_model(model: &Model, component: &Component) -> Option<String> {
    let name = component.named_definition()?.name;
    model
        .parts_index()
        .undefined
        .iter()
        .find(|part| part.name.eq_ignore_ascii_case(&name))
        .map(|part| part.name.clone())
}

/// The model file that holds what `component` runs, and the card or
/// subcircuit it is there, when one does.
pub fn catalog_model_location(model: &Model, component: &Component) -> Option<(String, String)> {
    if model.defined_on_a_sheet(component) {
        return None;
    }
    if let Some(binding) = component.library_cell.as_ref()
        && let Some(library) = model.model_library_manager.get_library(&binding.library)
    {
        let candidates = [
            binding.module_name.as_deref(),
            Some(binding.cell.as_str()),
            (!component.value.trim().is_empty()).then_some(component.value.trim()),
        ];
        // A binned family opens at its first bin, as below.
        if let Some(model) = candidates
            .into_iter()
            .flatten()
            .find_map(|candidate| library.executable_cards(candidate).into_iter().next())
        {
            return Some((library.name.clone(), model.name.clone()));
        }
    }

    // The jump follows the copy a run would read, so a name two libraries
    // define still has a source to open: the first in lookup order.
    let definition = model.part_definition(component)?;
    let library = model.library_defining(&definition)?;
    if let Some(subcircuit) = model.subcircuit_defining(&definition) {
        return Some((library.name.clone(), subcircuit.name.clone()));
    }
    // A binned family opens at its first bin; which bin runs is the
    // simulator's choice from the instance's geometry.
    let model = library
        .executable_cards(&definition.name)
        .into_iter()
        .next()?;
    Some((library.name.clone(), model.name.clone()))
}

/// The instance parameters a classic SPICE MOSFET reads: the geometry, the
/// diffusion parasitics it sizes the junctions from, the instance
/// temperature and the `UIC` initial conditions.
///
/// LEVELs 1 to 6 — Shichman-Hodges through the legacy BSIM1/BSIM2 cards —
/// all reach the same builder and read the same instance set.
const CLASSIC_MOS_INSTANCE_PARAMETERS: &[&str] = &[
    "w", "l", "m", "ad", "as", "pd", "ps", "nrd", "nrs", "temp", "dtemp", "ic_vds", "ic_vgs",
    "ic_vbs",
];

/// The instance parameters of a LEVEL 9 MOSFET, which its card makes a MOS9,
/// built as the classic levels are, or a BSIM3: what either of them reads.
const LEVEL_9_INSTANCE_PARAMETERS: &[&str] = &[
    "w", "l", "m", "ad", "as", "pd", "ps", "nrd", "nrs", "temp", "dtemp", "ic_vds", "ic_vgs",
    "ic_vbs", "delvto", "mulu0",
];

/// The instance parameters a BSIM3 reads, those of [`INSTANCE_TEMPERATURE`]
/// last. It has no fingers.
const BSIM3_INSTANCE_PARAMETERS: &[&str] = &[
    "w", "l", "m", "ad", "as", "pd", "ps", "nrd", "nrs", "delvto", "mulu0", "temp", "dtemp",
];

/// The instance parameters a partially or dynamically depleted BSIM-SOI
/// reads, those of [`INSTANCE_TEMPERATURE`] last.
const SOI_INSTANCE_PARAMETERS: &[&str] = &[
    "w", "l", "m", "ad", "as", "pd", "ps", "nrd", "nrs", "nrb", "rth0", "cth0", "ic_vds", "ic_vgs",
    "ic_vbs", "ic_ves", "ic_vps", "nseg", "frbody", "temp", "dtemp",
];

/// The instance parameters a fully depleted BSIM-SOI reads: it has no body
/// segments.
const FULLY_DEPLETED_SOI_INSTANCE_PARAMETERS: &[&str] = &[
    "w", "l", "m", "ad", "as", "pd", "ps", "nrd", "nrs", "nrb", "rth0", "cth0", "ic_vds", "ic_vgs",
    "ic_vbs", "ic_ves", "ic_vps",
];

/// The instance's own temperature, which a BSIM3 of LEVEL 49 and a BSIM-SOI
/// of LEVEL 10 read in a run with Xyce's behaviour and in no other.
const INSTANCE_TEMPERATURE: [&str; 2] = ["temp", "dtemp"];

/// The SPICE `LEVEL` of the model this instance runs.
///
/// The card it binds, or — for a bare placement, which runs its family's
/// generic card — the level that card runs.
fn bound_model_spice_level(model: &Model, component: &Component) -> Option<u32> {
    let Some((library, name)) = catalog_model_location(model, component) else {
        return generic_model_spice_level(component);
    };
    let model = model
        .model_library_manager
        .get_library(&library)?
        .models
        .values()
        .find(|candidate| candidate.name == name)?;
    model.spice_level.or(match model.level {
        crate::state::model_library::ModelLevel::SpiceLevel1 => Some(1),
        crate::state::model_library::ModelLevel::SpiceLevel3 => Some(3),
        _ => None,
    })
}

/// The level a bare bulk MOSFET runs. Its generic card names none, so the
/// engine's default applies: LEVEL 1, Shichman-Hodges.
fn generic_model_spice_level(component: &Component) -> Option<u32> {
    use rspice_core::library::GenericDeviceFamily;
    use rspice_design::schematic::component::UnchosenModel;
    match component.unchosen_model()? {
        UnchosenModel::StandardDefaults(GenericDeviceFamily::Nmos | GenericDeviceFamily::Pmos) => {
            Some(1)
        }
        _ => None,
    }
}

/// The instance parameters the bound model's level reads, or `None` when the
/// level is unknown or reads the sheet whole.
///
/// The MOSFET property sheet is the union of every MOS level's instance set,
/// so without this a LEVEL=1 inverter offers BSIM4 geometry modes, stress
/// distances, mismatch terms and body squares that nothing in its deck reads,
/// and a BSIM3 one offers a finger count.
pub fn level_supported_instance_parameters(
    model: &Model,
    component: &Component,
) -> Option<&'static [&'static str]> {
    if !matches!(
        component.kind,
        ComponentType::Nmos | ComponentType::Pmos | ComponentType::NmosSoi | ComponentType::PmosSoi
    ) {
        return None;
    }
    let level = bound_model_spice_level(model, component)?;
    let read = match level {
        1..=6 => return Some(CLASSIC_MOS_INSTANCE_PARAMETERS),
        9 => return Some(LEVEL_9_INSTANCE_PARAMETERS),
        55 => return Some(FULLY_DEPLETED_SOI_INSTANCE_PARAMETERS),
        7 | 8 | 49 => BSIM3_INSTANCE_PARAMETERS,
        10 | 56 | 57 => SOI_INSTANCE_PARAMETERS,
        _ => return None,
    };
    let reads_temperature = matches!(level, 10 | 49)
        && model.sim_setup.options.compatibility
            == rspice_simulation_contract::options::SimulationCompatibility::Xyce;
    Some(if reads_temperature {
        read
    } else {
        &read[..read.len() - INSTANCE_TEMPERATURE.len()]
    })
}

/// The model cards the project's libraries state for `module`, by name.
pub fn model_cards_of_module(model: &Model, module: &str) -> Vec<String> {
    let mut cards = model
        .model_library_manager
        .libraries_sorted()
        .into_iter()
        .flat_map(|library| library.bindable_models())
        .filter(|model| {
            model.cards().iter().all(|card| {
                card.spice_type
                    .as_deref()
                    .is_some_and(|name| name.eq_ignore_ascii_case(module))
            })
        })
        .map(|model| model.name().to_owned())
        .collect::<Vec<_>>();
    cards.sort_unstable_by_key(|card| card.to_ascii_lowercase());
    cards.dedup_by(|left, right| left.eq_ignore_ascii_case(right));
    cards
}

pub fn bound_model_choices(
    model: &Model,
    component: &Component,
    current: &str,
) -> Vec<(String, String)> {
    let Some(binding) = component
        .library_cell
        .as_ref()
        .filter(|binding| binding.netlist_template.is_some())
    else {
        return Vec::new();
    };
    let Some(library) = model.model_library_manager.get_library(&binding.library) else {
        return Vec::new();
    };
    let Some(current_model) = library.executable_cards(current).into_iter().next() else {
        return Vec::new();
    };
    // A binned family is one choice, by the name an instance binds; its bins
    // are what the simulator picks from by L and W, not choices beside it.
    let mut models = library
        .bindable_models()
        .into_iter()
        .filter(|model| {
            model.cards().iter().all(|card| {
                crate::state::model_library::models_have_compatible_device_family(
                    current_model,
                    card,
                )
            })
        })
        .map(|model| {
            use crate::state::model_library::BindableModel;
            let label = match &model {
                BindableModel::Card(card) => card.name.clone(),
                BindableModel::Family(family) if family.bins.len() == 1 => {
                    format!("{} · 1 bin", family.name)
                }
                BindableModel::Family(family) => {
                    format!("{} · {} bins", family.name, family.bins.len())
                }
            };
            (model.name().to_owned(), label)
        })
        .collect::<Vec<_>>();
    // An instance already pinned to one bin keeps that bin as its current
    // choice, so the row says what it runs; choosing the family unpins it.
    if !models
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case(current))
        && let Some(family) = crate::state::model_library::model_bin_family(&current_model.name)
            .and_then(|family| library.bin_family(family))
    {
        models.push((
            current_model.name.clone(),
            format!("{} · bin of {}", current_model.name, family.name),
        ));
    }
    models.sort_by_key(|(name, _)| name.to_ascii_lowercase());
    models.dedup_by(|left, right| left.0.eq_ignore_ascii_case(&right.0));
    models
}

pub fn apply_bound_model_choice(
    cx: &mut Cx<'_, DesignFeature>,
    component_id: u64,
    selected_model: &str,
) -> Result<bool, String> {
    commit_inline_component_edit(cx.model, cx.wb)?;
    let component = cx
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == component_id)
        .ok_or_else(|| "The selected instance no longer exists.".to_owned())?;
    let library_name = component
        .library_cell
        .as_ref()
        .ok_or_else(|| "The selected instance is not bound to a library cell.".to_owned())?
        .library
        .clone();

    crate::workbench::docks::inspector::validate_component_model_catalog_binding(
        cx.model,
        component_id,
        &library_name,
        selected_model,
    )?;

    let library = cx
        .model
        .model_library_manager
        .get_library(&library_name)
        .ok_or_else(|| format!("Model library '{library_name}' is no longer loaded."))?;
    let candidate = library.bindable_model(selected_model).ok_or_else(|| {
        format!("Model '{selected_model}' is no longer present in library '{library_name}'.")
    })?;
    let candidate_name = candidate.name().to_owned();
    // The file holding every card the name can run, or the library's root
    // when a family's bins are spread over more than one.
    let cards = candidate.cards();
    let candidate_source = cards
        .iter()
        .all(|card| card.file_path == cards[0].file_path)
        .then(|| cards[0].file_path.clone())
        .flatten()
        .or_else(|| library.root_path.clone());
    let changed =
        cx.model
            .schematic
            .select_instance_model(component_id, candidate_name, candidate_source);
    if changed {
        rspice_app_runs::workbench::preflight::invalidate(
            &mut cx.runs.preflight,
            &mut *cx.handles.run_controller,
        );
    }
    Ok(changed)
}

pub fn parameters_section(
    ui: &mut Ui,
    cx: &mut Cx<'_, DesignFeature>,
    component: &Component,
    evidence: &ComponentModelEvidence,
) {
    let declared = crate::state::parse_params_string(&component.params);
    let contract = inline_parameter_contract(cx.state, cx.model, component, &declared);
    parameters_section_with(ui, cx, component, evidence, &contract);
}

/// The heading of the section that holds the instance's parameters.
const PARAMETERS_SECTION: &str = "Parameters";

/// [`parameters_section`] over the part's parameter rows, read once for the
/// whole panel.
fn parameters_section_with(
    ui: &mut Ui,
    cx: &mut Cx<'_, DesignFeature>,
    component: &Component,
    evidence: &ComponentModelEvidence,
    contract: &[InlineParameterContract],
) {
    let editable = !cx.model.schematic_edit_read_only();
    // Every parameter the component editor offers is present, in its groups,
    // even on a freshly placed instance whose parameter string is still
    // empty. Values the sheet does not declare follow, and are never hidden.
    // The rows that say what the part is drawn as stand with its name.
    let parameter_contract = contract
        .iter()
        .filter(|row| !row.is_identity())
        .cloned()
        .collect::<Vec<_>>();
    let raw_field = InlineEditField::Parameters;
    let raw_editor_active = cx
        .wb
        .inline_edit
        .buffer_for(component.id, &raw_field)
        .is_some();
    // A ground, and a schematic block that declares no parameter, has nothing
    // to set: no section, rather than a box of raw text it does not hold.
    let holds_raw_text = !component.params.trim().is_empty() || raw_editor_active;
    // A module that declares no parameter an instance sets has none to show
    // either.
    let parameterless_module = cx.model.has_compiled_parameter_sheet(component)
        && !crate::workbench::app_state::model::binds_model_card(component);
    if parameter_contract.is_empty()
        && !holds_raw_text
        && (component.kind == ComponentType::Ground
            || parameterless_module
            || cx.model.instantiates_schematic_view(component))
    {
        return;
    }
    // A module's rows, read once for the section; its header counts the
    // values its instance changes from the module's defaults.
    let module_rows = ModuleRows::of(ui, cx.model, component);
    let changed = module_rows.looks.iter().filter(|look| look.changed).count();
    let changed = (changed > 0).then(|| format!("{changed} changed"));
    section_header_words(
        ui,
        PARAMETERS_SECTION,
        if editable {
            changed.as_deref()
        } else {
            Some("read-only")
        },
    );
    // A follower's drive is its stimulus's: the row that says so leads, and
    // the function and every field the stimulus sets read as facts.
    let follows = follower_of(cx.model, component);
    if let Some(follower) = &follows {
        follows_row(ui, cx, &[component.id], follower, editable);
    }
    source_function_row(ui, cx, component, editable && follows.is_none());
    let parameter_contract = if follows.is_some() {
        // A follower of a deleted stimulus drives nothing, so its driven
        // fields are blank, as Component Properties shows them, never a
        // default the source does not write.
        let deleted = follows == Some(FollowerOf::Deleted);
        parameter_contract
            .into_iter()
            .map(|mut row| {
                if set_by_stimulus(&row.key) {
                    row.editable = false;
                    if deleted {
                        row.hint.clear();
                        row.unit = None;
                    }
                }
                row
            })
            .collect()
    } else {
        parameter_contract
    };
    // Where the sheet has a model row, it binds the model in its group, with
    // Choose model… beside it; otherwise the binding is stated above the
    // rows.
    let model_row = (!cx.model.instantiates_veriloga_view(component))
        .then(|| {
            parameter_contract
                .iter()
                .position(|row| !row.undeclared && row.key.eq_ignore_ascii_case("model"))
        })
        .flatten();
    if model_row.is_none() {
        model_binding(ui, cx, component, evidence, None);
    }

    if parameter_contract.is_empty() || raw_editor_active {
        let rejection = edit_row_with_hint(
            ui,
            cx,
            component,
            raw_field.clone(),
            "Parameters",
            "instance value",
            PropertyRowCaption::default(),
        );
        field_rejection_slot(ui, cx.wb, component.id, &raw_field, rejection.as_deref());
        return;
    }

    // The open groups and the values beside them, then the fold, as the
    // component editor lays them out: opening the fold moves nothing above
    // it. Each headed group folds; a group a part rarely sets is folded while
    // the instance sets none of it, and the reader's choice is remembered.
    // A module's parameters, and those of a part that has the one group, stand
    // straight under the section's header: no group folds them again.
    let grouped = module_rows.looks.is_empty()
        && (parameter_contract.iter())
            .any(|row| !row.group.is_empty() && row.group != PARAMETERS_SECTION);
    let (open, folded): (Vec<_>, Vec<_>) = parameter_contract
        .iter()
        .enumerate()
        .partition(|(_, row)| !row.advanced);
    let mut removed = None;
    let mut rows = |ui: &mut Ui,
                    cx: &mut Cx<'_, DesignFeature>,
                    rows: &[(usize, &InlineParameterContract)],
                    headed: bool| {
        let mut group = None;
        let mut shown = true;
        for (index, row) in rows {
            if group != Some(row.group.as_str()) {
                group = Some(row.group.as_str());
                shown = true;
                if grouped && !row.group.is_empty() {
                    let members = rows
                        .iter()
                        .filter(|(_, member)| member.group == row.group)
                        .map(|(_, member)| *member)
                        .collect::<Vec<_>>();
                    if headed {
                        shown = group_fold_row(ui, cx, component, &row.group, &members);
                    } else {
                        crate::workbench::design_system::subsection_header(ui, &row.group);
                    }
                }
            }
            if !shown {
                continue;
            }
            if model_row == Some(*index) {
                model_binding(ui, cx, component, evidence, Some(row));
            } else if let Some(key) = parameter_row(ui, cx, component, row, &module_rows) {
                removed = Some(key);
            }
        }
    };
    rows(ui, cx, &open, true);
    if !folded.is_empty() && advanced_fold(ui, cx, component, &folded) {
        rows(ui, cx, &folded, false);
    }

    if let Some(key) = removed
        && commit_pending_inspector_edit(cx.model, cx.wb)
    {
        match cx
            .model
            .remove_undeclared_instance_parameter(component.id, &key)
        {
            Ok(true) => rspice_app_runs::workbench::preflight::invalidate(
                &mut cx.runs.preflight,
                &mut *cx.handles.run_controller,
            ),
            Ok(false) => {}
            Err(error) => cx.wb.prompt_warning(format!(
                "{key} was not removed from {}: {error}",
                component.name
            )),
        }
    }
}

/// What a placed source's drive is set by, read from the sheet's own
/// record: `None` for a source that holds its own drive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum FollowerOf {
    /// The stimulus of this name.
    Stimulus(String),
    /// A stimulus the project no longer has.
    Deleted,
}

pub(super) fn follower_of(model: &Model, placed: &Component) -> Option<FollowerOf> {
    use crate::state::stimulus_library::follow::Drive;
    match model.workspace.content.stimulus_library.drive_of(placed) {
        Drive::Local => None,
        Drive::Follows(stimulus) => Some(FollowerOf::Stimulus(stimulus.name().to_owned())),
        Drive::Missing(_) => Some(FollowerOf::Deleted),
    }
}

/// Whether a follower reads `key` from its stimulus rather than holding it,
/// by the one ownership table the netlister reads.
pub(super) fn set_by_stimulus(key: &str) -> bool {
    use crate::state::stimulus_library::ownership::{Owner, owner};
    owner(key) == Owner::Stimulus
}

/// The row saying what the followers among `ids` follow, with the action
/// that gives them values of their own: the stimulus's for a live one, their
/// type's defaults for one whose stimulus was deleted. One undo step for all.
pub(super) fn follows_row(
    ui: &mut Ui,
    cx: &mut Cx<'_, DesignFeature>,
    ids: &[u64],
    follower: &FollowerOf,
    editable: bool,
) {
    let (value, problem) = match follower {
        FollowerOf::Stimulus(name) => (name.as_str(), None),
        FollowerOf::Deleted => ("deleted stimulus", Some(Problem::Failure)),
    };
    if !editable {
        property_row_problem(ui, "Follows", value, problem);
        return;
    }
    let refusal = cx.model.source_edit_refusal();
    let pressed = rspice_ui_kit::panels::property_row_action(
        ui,
        "Follows",
        value,
        problem,
        crate::workbench::design_system::PropertyRowAction {
            icon: crate::workbench::design_system::WorkbenchIcon::Unlink,
            label: "Make local copy",
            enabled: refusal.is_none(),
            disabled_reason: refusal,
        },
    )
    .clicked();
    if pressed && commit_pending_inspector_edit(cx.model, cx.wb) {
        match cx.model.make_local_copies(ids) {
            Ok(line) => {
                rspice_app_runs::workbench::preflight::invalidate(
                    &mut cx.runs.preflight,
                    &mut *cx.handles.run_controller,
                );
                cx.wb.prompt(line);
            }
            Err(refusal) => cx.model.report_failure(
                crate::workbench::app::actions::stimulus::on_source::LOCAL_COPY_NOT_MADE,
                refusal,
            ),
        }
    }
}

/// An independent source's function, as a choice that swaps it in place.
fn source_function_row(
    ui: &mut Ui,
    cx: &mut Cx<'_, DesignFeature>,
    component: &Component,
    editable: bool,
) {
    let Some(functions) = source_functions(component.kind) else {
        return;
    };
    let mut selected = format!("{:?}", component.kind);
    let choices = functions
        .iter()
        .map(|(kind, name)| {
            (
                format!("{kind:?}"),
                (*name).to_owned(),
                function_keyword(*kind).map(str::to_owned),
            )
        })
        .collect::<Vec<_>>();
    if property_row_combo_noted(
        ui,
        SOURCE_FUNCTION,
        ("design-inspector-source-function", component.id),
        &mut selected,
        &choices,
        editable,
    ) && let Some((target, _)) = functions
        .iter()
        .find(|(kind, _)| format!("{kind:?}") == selected)
    {
        change_source_function(cx, component, *target);
    }
}

/// Whether a source of the type `source` keeps its main value as one of the
/// type `target`: the new function has a property of its name.
pub fn keeps_main_value(
    registry: &crate::properties::PropertyEditorSchema,
    source: ComponentType,
    target: ComponentType,
) -> bool {
    use crate::properties::property_bridge::get_primary_property_name;
    let primary = get_primary_property_name(source);
    primary == get_primary_property_name(target)
        || (registry.get(target)).is_some_and(|sheet| sheet.get(primary).is_some())
}

/// The part `component` becomes when its function changes to `target`.
///
/// A value carries over where the new function takes a property of the
/// same name, since a SPICE source card names a quantity the same way in
/// every function that has it: the AC magnitude and phase, the parasitics,
/// the noise switch and the delay `TD` a pulse and a sine share, and a
/// pulse's `V1` into an exponential's. The part's value is the new
/// function's primary property, taken from the old value when the two
/// share it and from a parameter of that name otherwise, so a DC source's
/// level becomes an AC source's DC bias and back. Anything the new function
/// does not take is dropped, which the change reports and an undo restores.
/// This is how Virtuoso's source cell keeps its common fields when its
/// source type changes. The name, position and wiring are the instance's
/// and stay.
pub fn source_function_target(
    registry: &crate::properties::PropertyEditorSchema,
    component: &Component,
    target: ComponentType,
) -> crate::state::SchematicReplacementTargetSpec {
    use crate::properties::property_bridge::get_primary_property_name;
    let source_primary = get_primary_property_name(component.kind);
    let target_primary = get_primary_property_name(target);
    let declared = crate::state::parse_params_string(&component.params);
    let sheet = registry.get(target);
    let declares = |name: &str| sheet.is_some_and(|sheet| sheet.get(name).is_some());
    let value = if source_primary == target_primary && !component.value.trim().is_empty() {
        component.value.clone()
    } else {
        declared
            .get(target_primary)
            .filter(|value| !value.trim().is_empty())
            .cloned()
            .unwrap_or_else(|| target.default_value().to_owned())
    };
    let parameters = sheet
        .map(|sheet| {
            sheet
                .iter()
                .filter(|definition| {
                    definition.name != "name"
                        && definition.name != "symbol"
                        && !definition.name.eq_ignore_ascii_case(target_primary)
                })
                .map(|definition| {
                    let parameter =
                        crate::state::SchematicReplacementParameter::new(definition.name.clone());
                    let default = definition.default_value.display_string();
                    if definition.required && !default.is_empty() {
                        parameter.required().with_default(default)
                    } else {
                        parameter
                    }
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    // What a new source of the target type is made with (a multi-tone sine's
    // added tone) unless the part already states it, and the old primary
    // value where the target declares it as a parameter.
    let mut carried = rspice_design::stimulus_library::defaults::created_params(target);
    carried.retain(|name, _| {
        declared
            .get(name)
            .is_none_or(|value| value.trim().is_empty())
    });
    if source_primary != target_primary
        && declares(source_primary)
        && !component.value.trim().is_empty()
        && !declared.contains_key(source_primary)
    {
        carried.insert(source_primary.to_owned(), component.value.trim().to_owned());
    }
    let carried_value = if carried.is_empty() {
        String::new()
    } else {
        rspice_design::schematic::replacement::format_replacement_parameters(&carried)
    };
    let symbol = component.symbol_variant.clone().filter(|variant| {
        sheet
            .and_then(|sheet| sheet.get("symbol"))
            .is_some_and(|definition| {
                matches!(&definition.default_value, PropertyValue::Enum { options, .. }
                    if options.contains(variant))
            })
    });
    crate::state::SchematicReplacementTargetSpec::primitive(target)
        .with_value(value)
        .with_default_params(carried_value)
        .with_symbol_variant(symbol)
        .with_parameters(parameters)
}

/// Change a source's function in place, as one undo step: the same part on
/// the same wires, now with the new function's card.
pub fn change_source_function(
    cx: &mut Cx<'_, DesignFeature>,
    component: &Component,
    target: ComponentType,
) {
    if target == component.kind || !commit_pending_inspector_edit(cx.model, cx.wb) {
        return;
    }
    let spec = source_function_target(&cx.state.property_registry, component, target);
    // The old value goes when the new function has no property of its name.
    let value_kept = component.value.trim().is_empty()
        || keeps_main_value(&cx.state.property_registry, component.kind, target);
    cx.model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(component.id);
    let symbols = crate::state::SymbolResolver::new(
        &cx.model.library_manager,
        &cx.model.workspace.content.schematic_buffers,
    );
    let authority = cx
        .model
        .schematic
        .replacement_authority(&cx.model.sheet_documents());
    let sheets = cx.model.open_sheet_membership();
    let changed = authority.and_then(|authority| {
        cx.model
            .schematic
            .replace_selected_instance(&authority, &spec, &sheets, &|cell| {
                symbols.resolve_binding(cell)
            })
    });
    match changed {
        Ok(impact) => {
            rspice_app_runs::workbench::preflight::invalidate(
                &mut cx.runs.preflight,
                &mut *cx.handles.run_controller,
            );
            let function = source_functions(target)
                .and_then(|functions| {
                    functions
                        .into_iter()
                        .find(|(kind, _)| *kind == target)
                        .map(|(_, label)| label)
                })
                .unwrap_or_default();
            let dropped = impact.dropped_parameters + usize::from(!value_kept);
            if dropped > 0 {
                let (values, were) = if dropped == 1 {
                    ("value", "was")
                } else {
                    ("values", "were")
                };
                cx.wb.prompt(format!(
                    "{} is now {} {function} source. {dropped} {values} that {function} does not take {were} dropped.",
                    component.name,
                    rspice_schematic_editor::indefinite_article(function),
                ));
            }
        }
        Err(error) => cx.wb.prompt_warning(format!(
            "The function of {} was not changed: {error}",
            component.name
        )),
    }
}

/// The model the instance runs, and what is wrong with it.
///
/// A Verilog-A instance names its module and binds a card typed for it.
/// Otherwise the instance binds a card: chosen from the cards that fit when
/// its library offers several; typed, with Choose model… beside it, where
/// the sheet has a model row (`row`, in its group); and stated where nothing
/// here can change it. The binding's problem is said under it.
fn model_binding(
    ui: &mut Ui,
    cx: &mut Cx<'_, DesignFeature>,
    component: &Component,
    evidence: &ComponentModelEvidence,
    row: Option<&InlineParameterContract>,
) {
    let editable = !cx.model.schematic_edit_read_only();
    // A Verilog-A instance runs its view's module, named here only when it is
    // not the cell the Library cell row already names. Its Model row binds a
    // card from the project's libraries; a library section is a model-library
    // idea the deck does not give a module.
    let runs_module = cx.model.instantiates_veriloga_view(component);
    let model_choices = evidence.model.as_deref().map_or_else(Vec::new, |model| {
        bound_model_choices(cx.model, component, model)
    });
    let mut selected_model = component
        .library_cell
        .as_ref()
        .and_then(|binding| binding.module_name.clone())
        .or_else(|| evidence.model.clone())
        .unwrap_or_default();
    let label = row.map_or("Model", |row| row.label.as_str());
    if runs_module {
        if let Some(module) = evidence.model.as_deref().filter(|module| {
            component
                .library_cell
                .as_ref()
                .is_none_or(|binding| !binding.cell.eq_ignore_ascii_case(module))
        }) {
            property_row(ui, "Module", module);
        }
        let mut bound_card = component
            .library_cell
            .as_ref()
            .and_then(|binding| binding.model_card.clone())
            .unwrap_or_default();
        let cards = evidence
            .model
            .as_deref()
            .map_or_else(Vec::new, |module| model_cards_of_module(cx.model, module));
        let listed = |name: &str| cards.iter().any(|card| card.eq_ignore_ascii_case(name));
        if !cards.is_empty() || !bound_card.is_empty() {
            let choices = std::iter::once((String::new(), "None".to_owned()))
                .chain(cards.iter().map(|card| (card.clone(), card.clone())))
                .chain(
                    (!bound_card.is_empty() && !listed(&bound_card))
                        .then(|| (bound_card.clone(), bound_card.clone())),
                )
                .collect::<Vec<_>>();
            if property_row_combo(
                ui,
                "Model",
                ("design-inspector-model", component.id),
                &mut bound_card,
                &choices,
                editable,
            ) && commit_pending_inspector_edit(cx.model, cx.wb)
                && cx.model.schematic.select_instance_model_card(
                    component.id,
                    (!bound_card.is_empty()).then(|| bound_card.clone()),
                )
            {
                rspice_app_runs::workbench::preflight::invalidate(
                    &mut cx.runs.preflight,
                    &mut *cx.handles.run_controller,
                );
            }
            if !bound_card.is_empty() && !listed(&bound_card) {
                crate::workbench::design_system::problem_line(
                    ui,
                    Problem::Failure,
                    &format!("Model {bound_card} not found in the loaded libraries"),
                );
            }
        }
    } else if model_choices.len() > 1 {
        if property_row_combo(
            ui,
            label,
            ("design-inspector-model", component.id),
            &mut selected_model,
            &model_choices,
            editable,
        ) && let Err(error) = apply_bound_model_choice(cx, component.id, &selected_model)
        {
            cx.wb.prompt_warning(error);
        }
    } else if let Some(row) = row {
        let field = row.field();
        // The library the model is bound from stands muted after its name,
        // as the binding recorded it, else the one a run would read it from;
        // the picker beside the row changes both.
        let library = crate::state::parse_params_string(&component.params)
            .remove("model_library")
            .or_else(|| catalog_model_location(cx.model, component).map(|(library, _)| library));
        // An empty field says what the device runs without a model: its
        // family's standard defaults, or nothing until one is chosen. The
        // component editor's model field says the same, from the same call.
        let empty = match rspice_schematic_editor::property_values::empty_model_stand_in(component)
        {
            Some(rspice_ui_kit::widgets::EmptyStandIn::Default(text)) => {
                super::inline_instance::EmptyValue::Default(text)
            }
            Some(rspice_ui_kit::widgets::EmptyStandIn::Prompt(text)) => {
                super::inline_instance::EmptyValue::Prompt(text)
            }
            None => super::inline_instance::EmptyValue::Blank,
        };
        let (rejection, browse) = edit_row_with_action(
            ui,
            cx,
            component,
            field.clone(),
            &row.label,
            library.as_deref(),
            empty,
            PropertyRowCaption::default(),
            crate::workbench::design_system::PropertyRowAction {
                icon: crate::workbench::design_system::WorkbenchIcon::Models,
                label: CHOOSE_MODEL,
                enabled: true,
                disabled_reason: None,
            },
        );
        if browse {
            choose_component_model(cx, component);
        }
        field_rejection_slot(ui, cx.wb, component.id, &field, rejection.as_deref());
    } else if let Some(model) = evidence
        .model
        .as_deref()
        .filter(|_| !cx.model.instantiates_schematic_view(component))
    {
        // A schematic block runs its own drawing, which its Library cell and
        // View rows name; it has no model.
        crate::workbench::design_system::property_row_name(ui, "Model", model);
    }
    if let Some((problem, text)) = evidence.problem.as_ref() {
        crate::workbench::design_system::problem_line(ui, *problem, text);
    }
    // A transistor that names no model runs its family's defaults, which no
    // bin divides.
    if !runs_module && let Some(model) = evidence.model.as_deref() {
        super::model_bin::bin_rows(ui, cx, component, model);
    }
}

/// What the button beside a model's name is called.
pub const CHOOSE_MODEL: &str = "Choose model\u{2026}";

/// What the button at the end of a data file's field is called.
pub const CHOOSE_DATA_FILE: &str = "Choose a data file\u{2026}";

/// What the route that shows a part's model on the Models page is called.
pub const SHOW_IN_MODELS: &str = "Show in Models";

/// What the route that edits a part's model is called.
pub const EDIT_MODEL: &str = "Edit model\u{2026}";

pub use rspice_schematic_editor::property_values::{CHOOSE_A_MODEL, STANDARD_SPICE_DEFAULTS};

/// What a table says of a device that names no model and cannot run
/// without one.
pub const NO_MODEL: &str = "No model";

/// Open Choose model… for `component`: the model chosen there is bound to
/// it as one undo step.
pub fn choose_component_model(cx: &mut Cx<'_, DesignFeature>, component: &Component) {
    if !commit_pending_inspector_edit(cx.model, cx.wb) {
        return;
    }
    crate::workbench::app::dialogs::selection::shared_properties::open_choose_model_for(
        &mut cx.state.selection_model,
        cx.model,
        &[component],
    );
}

/// One parameter row, edited as the component editor edits its property, with
/// the reason a refused value was turned away under it. Returns the key of an
/// undeclared value the reader chose to remove.
fn parameter_row(
    ui: &mut Ui,
    cx: &mut Cx<'_, DesignFeature>,
    component: &Component,
    row: &InlineParameterContract,
    module_rows: &ModuleRows,
) -> Option<String> {
    let editable = !cx.model.schematic_edit_read_only();
    let field = row.field();
    let caption = PropertyRowCaption {
        unit: row.unit.as_deref(),
        description: row.description.as_deref(),
    };
    if row.undeclared {
        let value = field_value(component, &field);
        let note = if cx.model.model_card_owns_parameter(component, &row.key) {
            MODEL_CARD_PARAMETER_NOTE
        } else {
            UNDECLARED_PARAMETER_NOTE
        };
        return leftover_row(ui, &row.label, &value, note, editable).then(|| row.key.clone());
    }
    // Where the drawing cannot be chosen, the row still names it, never
    // its key.
    if is_symbol_choice(component, &row.key) && !(row.editable && editable) {
        let skin = field_value(component, &field);
        let name = rspice_schematic_editor::part_kind_name(component.kind, Some(skin.as_str()));
        property_row(ui, &row.label, &name);
        return None;
    }
    if !row.editable {
        let value = field_value(component, &field);
        let shown = if value.is_empty() { &row.hint } else { &value };
        if caption.unit.is_some() || caption.description.is_some() {
            property_row_captioned(ui, &row.label, shown, caption);
        } else {
            property_row(ui, &row.label, shown);
        }
        return None;
    }
    // A numeric value the run set can sweep offers Sweep value on its
    // field's menu, as the part's menu on the canvas does.
    let parameter = if row.primary {
        rspice_simulation_contract::run_set::PRINCIPAL_VALUE.to_owned()
    } else {
        row.key.clone()
    };
    let sweepable = crate::schematic::view::part_sweep::sweepable(cx.model, component)
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case(&parameter));
    let module_look = matches!(row.editor, InlineEditor::Text)
        .then(|| {
            module_rows
                .looks
                .iter()
                .find(|look| look.facts.key.eq_ignore_ascii_case(&row.key))
        })
        .flatten();
    let rejection = match &row.editor {
        InlineEditor::Check if editable => check_row(ui, cx, component, row),
        InlineEditor::Choice(options) if editable => choice_row(ui, cx, component, row, options),
        _ if module_look.is_some() => {
            let look = module_look?;
            let (rejection, sweep, reset) = super::inline_instance::edit_module_parameter_row(
                ui,
                cx,
                component,
                field.clone(),
                &row.label,
                &row.hint,
                caption,
                look.row(
                    module_rows.name_width,
                    &row.hint,
                    row.description.as_deref(),
                ),
                sweepable.then_some("Sweep value\u{2026}"),
            );
            if sweep {
                crate::schematic::view::part_sweep::open(
                    &mut crate::schematic::view::canvas_parts_in(cx),
                    component.id,
                    Some(&parameter),
                );
            }
            if reset && commit_pending_inspector_edit(cx.model, cx.wb) {
                match cx.model.reset_module_parameter(component.id, &row.key) {
                    Ok(true) => rspice_app_runs::workbench::preflight::invalidate(
                        &mut cx.runs.preflight,
                        &mut *cx.handles.run_controller,
                    ),
                    Ok(false) => {}
                    Err(error) => cx.wb.prompt_warning(format!(
                        "{} was not reset on {}: {error}",
                        row.label, component.name
                    )),
                }
            }
            rejection
        }
        _ if row.data_file => {
            let empty = if row.hint.is_empty() {
                super::inline_instance::EmptyValue::Blank
            } else {
                super::inline_instance::EmptyValue::Prompt(&row.hint)
            };
            let (rejection, choose) = edit_row_with_action(
                ui,
                cx,
                component,
                field.clone(),
                &row.label,
                None,
                empty,
                caption,
                crate::workbench::design_system::PropertyRowAction {
                    icon: crate::workbench::design_system::WorkbenchIcon::Folder,
                    label: CHOOSE_DATA_FILE,
                    enabled: true,
                    disabled_reason: None,
                },
            );
            if choose && commit_pending_inspector_edit(cx.model, cx.wb) {
                let root = cx.model.workspace.content.project.data_root();
                let chosen =
                    crate::properties::tabbed_dialog::choose_data_file(Some(component), root);
                take_chosen_file(ui.ctx(), cx, component.id, &field, chosen);
            }
            rejection.or_else(|| {
                let typing = cx.wb.inline_edit.is_editing(component.id, &field);
                chosen_file_refusal(ui.ctx(), component.id, typing)
            })
        }
        _ if sweepable => {
            let (rejection, sweep) = super::inline_instance::edit_row_with_menu(
                ui,
                cx,
                component,
                field.clone(),
                &row.label,
                &row.hint,
                caption,
                "Sweep value\u{2026}",
            );
            if sweep {
                crate::schematic::view::part_sweep::open(
                    &mut crate::schematic::view::canvas_parts_in(cx),
                    component.id,
                    Some(&parameter),
                );
            }
            rejection
        }
        _ => edit_row_with_hint(
            ui,
            cx,
            component,
            field.clone(),
            &row.label,
            &row.hint,
            caption,
        ),
    };
    field_rejection_slot(ui, cx.wb, component.id, &field, rejection.as_deref());
    None
}

/// Give `component`'s `field` the data file `chosen` for it, as one undo step.
/// Why a file could not be taken stands under the field, where a value that
/// was typed and refused has its reason; it is no draft, so it holds nothing
/// up. A picker that was dismissed changes nothing.
pub fn take_chosen_file(
    ctx: &egui::Context,
    cx: &mut Cx<'_, DesignFeature>,
    component: u64,
    field: &InlineEditField,
    chosen: Result<Option<String>, String>,
) {
    let refusal = chosen_file_slot(component);
    match chosen {
        Ok(Some(file)) => {
            ctx.data_mut(|data| data.remove_temp::<(String, u64)>(refusal));
            super::inline_instance::commit_field_now(cx, component, field.clone(), file);
        }
        Ok(None) => {}
        Err(reason) => {
            let now = ctx.cumulative_frame_nr();
            ctx.data_mut(|data| data.insert_temp(refusal, (reason, now)));
        }
    }
}

fn chosen_file_slot(component: u64) -> egui::Id {
    egui::Id::new(("design-inspector-data-file", component))
}

/// Why the file last chosen for `component` could not be taken, until its
/// field is `typing` or the row leaves the panel.
fn chosen_file_refusal(ctx: &egui::Context, component: u64, typing: bool) -> Option<String> {
    let (slot, now) = (chosen_file_slot(component), ctx.cumulative_frame_nr());
    ctx.data_mut(|data| {
        let (reason, seen) = data.get_temp::<(String, u64)>(slot)?;
        if typing || seen + 1 < now {
            data.remove_temp::<(String, u64)>(slot);
            return None;
        }
        data.insert_temp(slot, (reason.clone(), now));
        Some(reason)
    })
}

/// The rows of a module's parameters, read once for the section, and the
/// width of their name column. Empty for any other part.
#[derive(Default)]
struct ModuleRows {
    looks: Vec<ModuleParameterLook>,
    name_width: f32,
}

impl ModuleRows {
    fn of(ui: &Ui, model: &Model, component: &Component) -> Self {
        let looks = module_parameter_looks(model, component);
        let name_width = crate::workbench::design_system::parameter_name_width(
            ui,
            looks.iter().map(|look| look.facts.name.as_str()),
        );
        Self { looks, name_width }
    }
}

/// How one module parameter's row reads: what the module says of it, and
/// what the value the instance writes is beside the module's default.
struct ModuleParameterLook {
    facts: crate::workbench::app_state::model::ModuleParameterFacts,
    /// The instance writes a value other than the module's default.
    changed: bool,
    /// Why the written text is no value a run reads.
    refusal: Option<&'static str>,
    /// `default 5`, for a changed value.
    default_note: Option<String>,
    /// `Default 5 V/V.` and the parameter's notes, for the card.
    default_line: String,
}

impl ModuleParameterLook {
    fn row<'a>(
        &'a self,
        name_width: f32,
        hint: &'a str,
        spoken: Option<&'a str>,
    ) -> crate::workbench::design_system::ParameterRow<'a> {
        use crate::workbench::design_system::{ParameterCard, ParameterNote, ParameterRow};
        let note = match (self.refusal, &self.default_note, &self.facts.units) {
            (Some(refusal), ..) => Some(ParameterNote::Refused(refusal)),
            (None, Some(default), _) if self.changed => Some(ParameterNote::Muted(default)),
            (None, _, Some(units)) => Some(ParameterNote::Muted(units)),
            _ => None,
        };
        ParameterRow {
            name_width,
            hint,
            invalid: false,
            changed: self.changed,
            unit: self.facts.units.as_deref(),
            spoken,
            note,
            card: ParameterCard {
                kind: &self.facts.kind,
                description: self.facts.description.as_deref(),
                default: Some(&self.default_line),
            },
        }
    }
}

/// The row of each parameter `component`'s compiled module declares, read
/// against the values the instance writes. Empty for any other part.
fn module_parameter_looks(model: &Model, component: &Component) -> Vec<ModuleParameterLook> {
    let written = crate::state::parse_params_string(&component.params);
    model
        .module_parameter_facts(component)
        .into_iter()
        .map(|facts| {
            let value = written
                .get(&facts.key)
                .map(|value| value.trim())
                .unwrap_or_default();
            let number = rspice_vocabulary::quantity::engineering::parse_engineering_value(value)
                .ok()
                .or_else(|| rspice_results::spice_value::parse_spice_value_checked(value).ok());
            // A string or a list is read as its module reads it.
            let refusal = (facts.numeric
                && number.is_none()
                && !value.is_empty()
                && !reads_as_a_value(model, value))
            .then_some(NOT_A_NUMBER_OR_PARAMETER);
            // A value no run reads changes nothing yet: its row says why
            // instead.
            let changed = !value.is_empty()
                && refusal.is_none()
                && match (number, facts.default_number) {
                    (Some(number), Some(default)) => {
                        (number - default).abs() > 1e-12 * default.abs().max(f64::MIN_POSITIVE)
                    }
                    _ => true,
                };
            let default_note = facts
                .default
                .as_deref()
                .map(|default| format!("default {default}"));
            let mut default_line = facts.default.as_deref().map_or_else(
                || "Its module computes the default from other parameters.".to_owned(),
                |default| match &facts.units {
                    Some(units) => format!("Default {default} {units}."),
                    None => format!("Default {default}."),
                },
            );
            for note in &facts.notes {
                default_line.push(' ');
                default_line.push_str(note);
            }
            ModuleParameterLook {
                facts,
                changed,
                refusal,
                default_note,
                default_line,
            }
        })
        .collect()
}

/// What a module parameter's row says of a value that is no number and
/// names a parameter no run of the open test defines.
const NOT_A_NUMBER_OR_PARAMETER: &str = "not a number or parameter";

/// Whether `text`, a value that is no number, is an expression a run reads:
/// one the deck parses, every parameter it names one the open test defines.
fn reads_as_a_value(model: &Model, text: &str) -> bool {
    let inner = text
        .strip_prefix('{')
        .and_then(|rest| rest.strip_suffix('}'))
        .or_else(|| {
            text.strip_prefix('\'')
                .and_then(|rest| rest.strip_suffix('\''))
        })
        .unwrap_or(text)
        .trim();
    rspice_core::netlist::expr::parse_expression(inner).is_ok()
        && rspice_simulation_contract::design_variable_resolution::parameters_named_in(inner)
            .iter()
            .all(|name| model.knows_parameter(name))
}

/// Whether a yes/no value's text says yes, in any spelling the gate takes.
pub(super) fn switch_is_on(text: &str) -> Option<bool> {
    match text.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// A yes/no parameter's row: the component editor's check box, which commits
/// when it is clicked.
fn check_row(
    ui: &mut Ui,
    cx: &mut Cx<'_, DesignFeature>,
    component: &Component,
    row: &InlineParameterContract,
) -> Option<String> {
    let field = row.field();
    let on = switch_is_on(&field_value(component, &field))
        .or_else(|| switch_is_on(&row.hint))
        .unwrap_or(false);
    let response = ui
        .push_id((component.id, &field), |ui| {
            crate::workbench::design_system::property_row_switch(ui, &row.label, on, true)
        })
        .inner;
    if response.changed() {
        commit_field_now(
            cx,
            component.id,
            field.clone(),
            if on { "0" } else { "1" }.to_owned(),
        );
    }
    cx.wb
        .inline_edit
        .error_for(component.id, &field)
        .map(str::to_owned)
}

/// A parameter with a fixed set of options: a drop-down of them, which
/// commits when one is chosen. A value outside the set stays the row's value,
/// so the row says what the instance holds. The symbol a part is drawn with
/// names each drawing as the palette names the part it draws ("Zener
/// Diode"), and stores its key.
fn choice_row(
    ui: &mut Ui,
    cx: &mut Cx<'_, DesignFeature>,
    component: &Component,
    row: &InlineParameterContract,
    options: &[String],
) -> Option<String> {
    let field = row.field();
    let current = field_value(component, &field);
    let current = if current.trim().is_empty() {
        row.hint.clone()
    } else {
        current
    };
    let mut selected = options
        .iter()
        .find(|option| option.eq_ignore_ascii_case(current.trim()))
        .cloned()
        .unwrap_or_else(|| current.trim().to_owned());
    let skins = is_symbol_choice(component, &row.key);
    // A drawing, a switch's initial state and a load's choices are named in
    // words, as the Properties dialog names them; any other option is the
    // netlist's token.
    let named = |option: &str| {
        if skins {
            rspice_schematic_editor::part_kind_name(component.kind, Some(option)).into_owned()
        } else if row.key == "state" {
            rspice_schematic_editor::property_values::initial_state_word(option)
                .unwrap_or(option)
                .to_owned()
        } else if component.kind == ComponentType::ElectronicLoad {
            rspice_design::schematic::electronic_load::option_words(&row.key, option)
                .unwrap_or(option)
                .to_owned()
        } else {
            option.to_owned()
        }
    };
    let mut choices = options
        .iter()
        .map(|option| (option.clone(), named(option)))
        .collect::<Vec<_>>();
    if !selected.is_empty() && !options.contains(&selected) {
        choices.push((selected.clone(), named(&selected)));
    }
    if property_row_combo(
        ui,
        &row.label,
        ("design-inspector-choice", component.id, &row.key),
        &mut selected,
        &choices,
        true,
    ) {
        commit_field_now(cx, component.id, field.clone(), selected);
    }
    cx.wb
        .inline_edit
        .error_for(component.id, &field)
        .map(str::to_owned)
}

/// The Advanced fold over `folded`, as the component editor folds them:
/// closed until opened, and open while one of its fields is being typed into
/// or holds a refused value, so a field that needs fixing is never folded
/// away. Its state is kept per kind of part. Returns whether it is open.
fn advanced_fold(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    component: &Component,
    folded: &[(usize, &InlineParameterContract)],
) -> bool {
    let id = rspice_schematic_editor::component_properties::advanced_fold_id(component.kind);
    let needs_open = folded.iter().any(|(_, row)| {
        let field = row.field();
        cx.wb.inline_edit.is_editing(component.id, &field)
            || cx.wb.inline_edit.error_for(component.id, &field).is_some()
    });
    let open = crate::workbench::design_system::fold_is_open(ui, id, false) || needs_open;
    let count = folded.len().to_string();
    let response = crate::workbench::design_system::group_fold(
        ui,
        "Advanced",
        (!open).then_some(count.as_str()),
        open,
    );
    if crate::workbench::design_system::fold_pressed(&response) && !needs_open {
        crate::workbench::design_system::remember_fold(ui, id, !open);
        return !open;
    }
    open
}

/// One group's fold row, and whether its rows show. The group is open
/// unless the part rarely sets it and the instance sets none of it; a
/// reader's press is remembered per kind of part, and a group holding a
/// field being typed into or a refused value is always open.
fn group_fold_row(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    component: &Component,
    group: &str,
    members: &[&InlineParameterContract],
) -> bool {
    let set = members
        .iter()
        .filter(|row| !field_value(component, &row.field()).trim().is_empty())
        .count();
    let needs_open = members.iter().any(|row| {
        let field = row.field();
        cx.wb.inline_edit.is_editing(component.id, &field)
            || cx.wb.inline_edit.error_for(component.id, &field).is_some()
    });
    let rarely = rspice_schematic_editor::component_properties::folds_when_unset(group);
    let id = rspice_schematic_editor::component_properties::fold_id(component.kind, group);
    let open =
        crate::workbench::design_system::fold_is_open(ui, id, !rarely || set > 0) || needs_open;
    let meta = (!open).then(|| {
        if set > 0 {
            format!("{set} of {} set", members.len())
        } else {
            members.len().to_string()
        }
    });
    let response = crate::workbench::design_system::group_fold(ui, group, meta.as_deref(), open);
    if crate::workbench::design_system::fold_pressed(&response) && !needs_open {
        crate::workbench::design_system::remember_fold(ui, id, !open);
        return !open;
    }
    open
}

/// The strip under one editable row that says why its value is refused:
/// while the row is being typed into, the reason the text is refused, and
/// after, the reason the value set aside in the row was. It is under the row
/// it speaks of, not at the foot of the section, and takes no room while
/// there is nothing to say.
fn field_rejection_slot(
    ui: &mut Ui,
    wb: &WorkbenchSession,
    component: u64,
    field: &InlineEditField,
    rejection: Option<&str>,
) {
    let live = wb
        .inline_edit
        .session()
        .filter(|_| wb.inline_edit.is_editing(component, field))
        .and_then(|session| session.error.as_deref());
    crate::workbench::design_system::field_refusal(ui, live.or(rejection));
}

/// What stands under the row of a parameter the module does not declare.
pub const UNDECLARED_PARAMETER_NOTE: &str = "The module has no such parameter.";
/// What stands under the row of a value the instance's model card owns.
pub const MODEL_CARD_PARAMETER_NOTE: &str = "Only the model card can set it.";
/// The action that takes a value the part has no field for off it.
pub const REMOVE_LEFTOVER: &str = "Remove";

/// The row of a value the part holds and has no field for: the value, the
/// button that takes it off where the drawing can be edited, and under them
/// why it is out of place. Returns whether the button was pressed.
fn leftover_row(ui: &mut Ui, label: &str, value: &str, note: &str, editable: bool) -> bool {
    let named = format!("{REMOVE_LEFTOVER} {label}");
    let button = || Button::new(REMOVE_LEFTOVER).accessible_label(&named);
    let buttons = editable.then(button).into_iter().collect();
    let pressed = rspice_ui_kit::panels::property_row_actions(ui, label, value, buttons);
    rspice_ui_kit::panels::field_warning(ui, note);
    pressed.first().is_some_and(egui::Response::clicked)
}

/// Whether `component` takes the SPICE instance temperature `temp`.
///
/// A built-in takes it when its compiled contract names it. An instance of a
/// Verilog-A view never does: a module reads `$temperature`, and takes `temp`
/// only as a parameter it declares, which its own typed row then offers.
pub fn supports_instance_temperature(model: &Model, component: &Component) -> bool {
    if model.instantiates_veriloga_view(component) {
        return false;
    }
    component
        .library_cell
        .as_ref()
        .filter(|binding| binding.is_executable_builtin())
        .is_none_or(|binding| {
            binding
                .parameter_order
                .iter()
                .any(|name| name.eq_ignore_ascii_case(TEMPERATURE_PARAM))
        })
}

/// SPICE instance-temperature parameter.
pub const TEMPERATURE_PARAM: &str = "temp";

/// The heading over the values an instance sets that its sheet does not
/// declare.
pub const OTHER_PARAMETERS: &str = "Other parameters";

/// Whether `key` is the editor's record of where a bound model came from,
/// which the netlist never writes: the Model row states the library beside
/// the model, and the model picker changes it, so it is not a row of its own.
pub(in crate::workbench) fn is_binding_record(key: &str) -> bool {
    key.eq_ignore_ascii_case("model_library")
}

/// How a parameter row is edited: as the component editor edits the same
/// property.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InlineEditor {
    /// Typed text, held to the property's type and range.
    Text,
    /// A yes/no property: a check box.
    Check,
    /// One of a fixed set of options: a drop-down.
    Choice(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineParameterContract {
    pub key: String,
    pub label: String,
    pub hint: String,
    pub editable: bool,
    /// The unit the sheet states the value in.
    pub unit: Option<String>,
    /// What the sheet says the parameter is, shown on the label's hover.
    pub description: Option<String>,
    /// A value the instance sets for a parameter its compiled module no
    /// longer declares: shown, flagged, and offered for removal, because the
    /// netlister refuses it rather than emitting or dropping it.
    pub undeclared: bool,
    /// The heading the row stands under: its category on the sheet, or
    /// [`OTHER_PARAMETERS`] for a value the sheet does not declare. Empty
    /// when the rows have no sheet to group them.
    pub group: String,
    /// Folded under Advanced, as the component editor folds it.
    pub advanced: bool,
    /// The row is the part's value: the sheet's primary property, which the
    /// part stores as its value rather than as a parameter.
    pub primary: bool,
    /// The value names a data file, which a button at the field's end picks.
    pub data_file: bool,
    pub editor: InlineEditor,
}

impl InlineParameterContract {
    /// Whether the row says what the part is drawn as rather than how it
    /// behaves, and so stands with its name.
    #[must_use]
    pub fn is_identity(&self) -> bool {
        !self.advanced
            && rspice_schematic_editor::component_properties::is_identity_category(&self.group)
    }

    /// The inline field the row edits.
    #[must_use]
    pub fn field(&self) -> InlineEditField {
        if self.primary {
            InlineEditField::Value
        } else {
            InlineEditField::Parameter(self.key.clone())
        }
    }
}

/// The property sheet the inspector reads for `component`: the family's, or
/// a cell instance's own contract. Borrowed where the registry holds it, as
/// it is read every frame.
fn inspector_property_sheet<'a>(
    design: &'a DesignState,
    model: &Model,
    component: &Component,
) -> Option<std::borrow::Cow<'a, crate::state::PropertySheet>> {
    crate::workbench::app::dialogs::selection::shared_properties::shared_sheet(
        &design.property_registry,
        model,
        component,
    )
}

/// The sheet property the part's value stands for, when the parameter rows
/// edit it under its own name and unit: a resistor's resistance, a sine
/// source's offset, a transistor's model. A cell instance's value, a
/// built-in's contract and a ground's name are not properties of a sheet,
/// and the Identity group keeps the plain Value row for them.
fn primary_value_definition<'a>(
    sheet: &'a crate::state::PropertySheet,
    component: &Component,
) -> Option<&'a PropertyDefinition> {
    let runs_contract = component
        .library_cell
        .as_ref()
        .is_some_and(|binding| binding.is_executable_builtin());
    if runs_contract || component.kind == ComponentType::CellInstance {
        return None;
    }
    let primary = crate::properties::property_bridge::get_primary_property_name(component.kind);
    if primary == "name" {
        return None;
    }
    sheet
        .get(primary)
        .filter(|definition| definition.display_mode != DisplayMode::Hidden)
}

/// How the component editor edits `definition`.
pub(super) fn inline_editor(definition: &PropertyDefinition) -> InlineEditor {
    match (&definition.prop_type, &definition.default_value) {
        (PropertyType::Boolean, _) => InlineEditor::Check,
        (PropertyType::Enum, PropertyValue::Enum { options, .. }) if !options.is_empty() => {
            InlineEditor::Choice(options.clone())
        }
        _ => InlineEditor::Text,
    }
}

/// The inspector's parameter rows for `component`, in the order and groups
/// the component editor shows them.
///
/// The rows the sheet declares come from
/// [`property_form`](rspice_schematic_editor::component_properties::property_form),
/// the function the component editor's form is built by, so the two offer
/// the same fields under the same headings and fold the same ones under
/// Advanced: a field waiting on a model, or one the bound card's level does
/// not read, is in neither. The part's value is the row of its primary
/// property. A value the instance sets that the sheet does not declare, or
/// whose row the sheet keeps hidden, follows under [`OTHER_PARAMETERS`],
/// since it is the instance's own and is never hidden.
pub fn inline_parameter_contract(
    design: &DesignState,
    model: &Model,
    component: &Component,
    declared: &HashMap<String, String>,
) -> Vec<InlineParameterContract> {
    let primary = crate::properties::property_bridge::get_primary_property_name(component.kind);
    // Where the instance takes the SPICE instance temperature, an empty
    // `temp` inherits the reference PVT point, and its row says so.
    let temperature_row = supports_instance_temperature(model, component);
    let is_temperature = |key: &str| temperature_row && key.eq_ignore_ascii_case(TEMPERATURE_PARAM);
    let reference = model.sim_setup.reference_pvt.temperature_celsius;
    let inherited = || format!("inherit · {reference} °C");
    let compiled = model.has_compiled_parameter_sheet(component);
    let sheet = inspector_property_sheet(design, model, component);
    let value_definition = sheet
        .as_deref()
        .and_then(|sheet| primary_value_definition(sheet, component));
    let is_value = |name: &str| value_definition.is_some_and(|value| value.name == name);
    let key_of = |definition: &PropertyDefinition| {
        rspice_design::properties::component::parameter_key(component.kind, &definition.name)
            .to_owned()
    };
    let names_model = crate::state::parse_params_string(&component.params)
        .get("model")
        .is_some_and(|name| !name.trim().is_empty());
    let row = |definition: &PropertyDefinition, group: &str, advanced: bool| {
        let unit = definition.unit.clone().filter(|unit| !unit.is_empty());
        let hint = if is_temperature(&definition.name) {
            // A row that shows its unit says it once.
            if unit.is_some() {
                format!("inherit · {reference}")
            } else {
                inherited()
            }
        } else {
            rspice_design::properties::component::empty_reading(
                definition,
                component.kind,
                names_model,
            )
        };
        InlineParameterContract {
            key: key_of(definition),
            label: definition.display_name.clone(),
            hint,
            editable: !definition.read_only && definition.display_mode != DisplayMode::Readonly,
            unit,
            description: Some(definition.description.clone())
                .filter(|description| !description.trim().is_empty()),
            undeclared: false,
            group: group.to_owned(),
            advanced,
            primary: is_value(&definition.name),
            data_file: rspice_schematic_editor::component_properties::names_data_file(
                definition,
                component.kind,
            ),
            editor: inline_editor(definition),
        }
    };

    let mut rows = Vec::new();
    let mut seen = HashSet::new();
    if let Some(sheet) = sheet.as_deref() {
        let values = rspice_design::properties::component::collect_properties_with_sheet(
            component,
            Some(sheet),
        );
        let form = rspice_schematic_editor::component_properties::property_form(
            sheet,
            component.kind,
            &values,
            level_supported_instance_parameters(model, component),
        );
        for definition in &form.identity {
            seen.insert(definition.name.to_ascii_lowercase());
            rows.push(row(definition, &definition.category, false));
        }
        // A PWL source's points are a table of their own in the component
        // editor, so its form leaves them out; here they are the value row,
        // and lead the rows unheaded as every part's value does.
        if let Some(value) =
            value_definition.filter(|value| !form.rows().any(|row| row.name == value.name))
        {
            seen.insert(value.name.to_ascii_lowercase());
            rows.push(row(value, "", false));
        }
        for (groups, advanced) in [(&form.groups, false), (&form.advanced, true)] {
            for group in groups {
                for definition in &group.rows {
                    // A value that is not a sheet property has its own row
                    // in the Identity group.
                    if definition.name.eq_ignore_ascii_case(primary) && !is_value(&definition.name)
                    {
                        continue;
                    }
                    seen.insert(key_of(definition).to_ascii_lowercase());
                    rows.push(row(definition, &group.category, advanced));
                }
            }
        }
        // A setting that a functional part's other settings switch off is
        // read by nothing, and a preset may have filled it in: the component
        // editor leaves it out, and so does this list.
        if component
            .library_cell
            .as_ref()
            .is_some_and(|binding| binding.is_builtin_functional())
        {
            seen.extend(
                sheet
                    .iter()
                    .map(|definition| key_of(definition).to_ascii_lowercase()),
            );
        }
    }

    // A compiled module's sheet is its current contract; the placement's
    // copy of an older one names nothing the sheet does not.
    let mut others = Vec::new();
    if let Some(binding) = component.library_cell.as_ref().filter(|_| !compiled) {
        for key in &binding.parameter_order {
            let normalized = key.to_ascii_lowercase();
            if normalized == primary || !seen.insert(normalized) {
                continue;
            }
            let temperature = is_temperature(key);
            others.push(InlineParameterContract {
                key: key.clone(),
                label: if temperature {
                    "Temperature".to_owned()
                } else {
                    key.clone()
                },
                hint: if temperature {
                    inherited()
                } else {
                    "inherit".to_owned()
                },
                editable: true,
                unit: None,
                description: None,
                undeclared: false,
                group: String::new(),
                advanced: false,
                primary: false,
                data_file: false,
                editor: InlineEditor::Text,
            });
        }
    }

    let mut extensions = declared
        .keys()
        .filter(|key| {
            !key.eq_ignore_ascii_case(primary)
                && !seen.contains(&key.to_ascii_lowercase())
                && !is_binding_record(key)
        })
        .cloned()
        .collect::<Vec<_>>();
    extensions.sort_unstable_by_key(|key| key.to_ascii_lowercase());
    others.extend(extensions.into_iter().map(|key| {
        // A value the sheet declares but its form does not show keeps the
        // sheet's name for it.
        match sheet.as_deref().and_then(|sheet| sheet.get(&key)) {
            Some(definition) if !compiled => row(definition, "", false),
            _ => InlineParameterContract {
                label: if is_temperature(&key) {
                    "Temperature".to_owned()
                } else {
                    key.clone()
                },
                hint: if is_temperature(&key) {
                    inherited()
                } else {
                    "instance value".to_owned()
                },
                key,
                editable: !compiled,
                unit: None,
                description: None,
                undeclared: compiled,
                group: String::new(),
                advanced: false,
                primary: false,
                data_file: false,
                editor: InlineEditor::Text,
            },
        }
    }));
    // Values beside the sheet's groups are headed as their own group; with
    // no sheet they are the whole list and need no heading.
    if !rows.is_empty() {
        for other in &mut others {
            OTHER_PARAMETERS.clone_into(&mut other.group);
        }
    }
    rows.extend(others);
    rows
}

pub fn terminals_section(
    ui: &mut Ui,
    cx: &mut Cx<'_, DesignFeature>,
    component: &Component,
    sheet: &SheetConnectivity,
) {
    use rspice_ui_kit::widgets::table::{CELL_PAD, Cell, Column, DataTable, TableState, Tone};
    let empty = Vec::new();
    let bindings = sheet.terminals.get(&component.id).unwrap_or(&empty);
    if bindings.is_empty() {
        return;
    }
    // A pin marked no-connect is open on purpose, and not one to count; nor
    // is any pin of a part left out of simulation, which joins no net in a
    // run.
    let left_out = component.is_excluded_from_simulation();
    let unconnected = bindings
        .iter()
        .filter(|(pin, net)| net.is_none() && !component.is_no_connect(pin) && !left_out)
        .count();
    // The rows say which pins; the header counts the ones to fix.
    let count = (unconnected > 0).then(|| format!("{unconnected} unconnected"));
    section_header(ui, "Terminals", count.as_deref());
    // The nets start where the fields of the rows below start, so the table
    // and the form read down one edge.
    let pin_width =
        (crate::workbench::design_system::field_text_offset(ui) - CELL_PAD).max(TERMINAL_PIN_MIN_W);
    let columns = [
        Column::words("Pin", pin_width).unsortable(),
        Column::name("Net", 0.0).unsortable(),
    ];
    let rows = bindings
        .iter()
        .map(|(pin, net)| {
            let pin_cell = Cell::text(pin_as_drawn(pin));
            let net_cell = match net {
                Some(name) if component.pin_net(pin).is_some() => Cell::code(name).hint(format!(
                    "The part joins this pin to {name} without a wire. Click to select the net"
                )),
                Some(name) => Cell::code(name).hint(format!("Select net {name} on the sheet")),
                None if component.is_no_connect(pin) => {
                    Cell::faint("no connect").hint("Marked no-connect, meant to stay open")
                }
                None if left_out => Cell::faint("excluded").hint(
                    "The part is excluded from simulation, so this pin joins no net in a run",
                ),
                None => Cell::text("unconnected")
                    .toned(Tone::Caution)
                    .hint("Unconnected pin: wire it, or mark it no-connect"),
            };
            vec![pin_cell, net_cell]
        })
        .collect::<Vec<_>>();
    // A press picks a net, not a row: the table keeps no selection of its
    // own between frames.
    let mut state = TableState::default();
    let response = DataTable::new("design-inspector-terminals", &columns, rows.len())
        .state(&mut state)
        .standard_rows()
        .without_head_rules()
        .show(ui, |index| rows[index].clone());
    if let Some(name) = response
        .clicked
        .and_then(|index| bindings.get(index))
        .and_then(|(_, net)| net.as_deref())
    {
        if let Some(net) = sheet.nets.iter().find(|net| net.name == name) {
            select_net(cx, net);
        } else if let Some(declaration) = rspice_design::schematic::bus::declared_vector(name) {
            let segments = cx
                .model
                .schematic
                .document()
                .buses
                .iter()
                .filter(|bus| bus.declaration.as_ref() == Some(&declaration))
                .map(|bus| bus.id)
                .collect::<Vec<_>>();
            crate::workbench::design::navigator::select_navigator_bus(cx, &segments);
        }
    }
}

/// The narrowest the Pin column is drawn, for a panel too narrow to align
/// its nets with the form's fields.
const TERMINAL_PIN_MIN_W: f32 = 48.0;

/// A device class's designer set of operating-point quantities, in the order
/// a designer reads them: the reported parameter, its row label, its unit.
type OpQuantitySet = &'static [(&'static str, &'static str, &'static str)];

/// MOS-like devices, field-effect transistors of every model family: the bias
/// point, then the small-signal parameters.
const MOS_OP_SET: OpQuantitySet = &[
    ("id", "Id", "A"),
    ("vgs", "Vgs", "V"),
    ("vds", "Vds", "V"),
    ("vth", "Vth", "V"),
    ("vdsat", "Vdsat", "V"),
    ("gm", "gm", "S"),
    ("gds", "gds", "S"),
];
const BJT_OP_SET: OpQuantitySet = &[
    ("ic", "Ic", "A"),
    ("vbe", "Vbe", "V"),
    ("vce", "Vce", "V"),
    ("gm", "gm", "S"),
    ("beta", "β", ""),
];
const DIODE_OP_SET: OpQuantitySet = &[
    ("id", "Id", "A"),
    ("vd", "Vd", "V"),
    ("power", "Power", "W"),
];
/// An electronic load: what it sinks, across what, the power it takes, and
/// how its current moves with its voltage.
const LOAD_OP_SET: OpQuantitySet = &[
    ("i", "Current", "A"),
    ("v", "Voltage", "V"),
    ("power", "Power", "W"),
    ("g", "Conductance", "S"),
];

/// An S-parameter block: the power it takes in at all its ports.
const NPORT_OP_SET: OpQuantitySet = &[("power", "Power", "W")];

/// The designer set for a reported device family, or `None` for a family
/// without one, whose currents, terminal voltages and power are shown as the
/// report gives them.
fn op_quantity_set(device_kind: &str) -> Option<OpQuantitySet> {
    match device_kind {
        "MOSFET" | "MOS9" | "BSIM3" | "BSIM4" | "B3SOIFD" | "B3SOIDD" | "B3SOIPD" | "VDMOS"
        | "JFET" | "JFET2" | "JFET2_XYCE" | "MESFET" | "HFET1" | "HFET2" => Some(MOS_OP_SET),
        "BJT" => Some(BJT_OP_SET),
        "DIODE" => Some(DIODE_OP_SET),
        "ELECTRONIC_LOAD" => Some(LOAD_OP_SET),
        "NPORT" => Some(NPORT_OP_SET),
        _ => None,
    }
}

/// The rows an operating-point entry shows: its region, its class's designer
/// set in engineering notation with units, and the temperature the run
/// solved it at. A quantity the report does not carry has no row.
pub(super) fn operating_point_rows(
    entry: &rspice_core::circuit::DeviceOpEntry,
    policy: crate::quantity::QuantityPresentationPolicy,
) -> Vec<(String, String)> {
    use crate::workbench::docks::inspector::compact_readout;

    let value = |key: &str| {
        entry
            .params
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(key))
            .map(|(_, value)| *value)
    };
    let mut rows = Vec::new();
    if let Some(region) = entry.region {
        let mut region = region.to_owned();
        // A load's region is a phrase ("below the knee"), read as words from
        // its capital: "Regulating", "Current-limited".
        if entry.device_kind == "ELECTRONIC_LOAD"
            && let Some(first) = region.get_mut(..1)
        {
            first.make_ascii_uppercase();
        }
        rows.push(("Region".to_owned(), region));
    }
    match op_quantity_set(entry.device_kind) {
        Some(set) => {
            for (key, label, unit) in set {
                if let Some(value) = value(key) {
                    rows.push(((*label).to_owned(), compact_readout(value, unit)));
                }
            }
        }
        None => {
            for (name, value) in &entry.params {
                let unit = if *name == "power" {
                    "W"
                } else if name.starts_with('i') {
                    "A"
                } else if name.starts_with('v') && !name.ends_with("_intrinsic") {
                    "V"
                } else {
                    continue;
                };
                let mut label = (*name).to_owned();
                if let Some(first) = label.get_mut(..1) {
                    first.make_ascii_uppercase();
                }
                rows.push((label, compact_readout(*value, unit)));
            }
        }
    }
    // The device's own temperature, which is the run's: the setup may have
    // moved on since.
    if let Some(temperature) = value("temp") {
        rows.push((
            "Temperature".to_owned(),
            crate::quantity::temperature_label(temperature, policy),
        ));
    }
    rows
}

/// The active run's operating point for `component`, when the run solved one
/// for it. With none the section is absent.
pub(super) fn operating_point(ui: &mut Ui, cx: &Cx<'_, DesignFeature>, component: &Component) {
    let Some(engine_name) = device_engine_name(cx.model, component) else {
        return;
    };
    fn entry_of<'r>(
        analysis: &'r crate::state::AnalysisResult,
        name: &str,
    ) -> Option<&'r rspice_core::circuit::DeviceOpEntry> {
        analysis
            .device_op
            .as_ref()?
            .entries
            .iter()
            .find(|entry| entry.name.eq_ignore_ascii_case(name))
    }
    let Some(entry) = cx
        .model
        .simulation
        .beside_the_analysis_shown(|analysis| entry_of(analysis, &engine_name).is_some())
        .and_then(|analysis| entry_of(analysis, &engine_name))
    else {
        return;
    };
    // A module's operating point is its own quantities: the current into
    // each terminal and the variables it describes, as `.op` solved them.
    let module = entry
        .module
        .as_ref()
        .filter(|_| op_quantity_set(entry.device_kind).is_none());
    operating_point_header(ui, cx.model, module.map(|_| ".op"));
    if let Some(module) = module {
        for (label, value) in module_operating_point_rows(module) {
            crate::workbench::design_system::property_row_reading(ui, &label, &value);
        }
        return;
    }
    let policy = cx.model.preferences.quantity_presentation_policy();
    for (label, value) in operating_point_rows(entry, policy) {
        property_row(ui, &label, &value);
    }
}

/// A module instance's operating-point rows: `I(port)` for the current into
/// each terminal, then each variable the module describes, by its own name,
/// each with its value and units.
fn module_operating_point_rows(
    module: &rspice_core::circuit::ModuleOpReport,
) -> Vec<(String, String)> {
    use crate::workbench::docks::inspector::compact_readout;
    module
        .quantities
        .iter()
        .filter_map(|quantity| {
            let label = match &quantity.port {
                Some(port) => format!("I({port})"),
                // A named branch's current is read from the Results browser.
                None if quantity.description.starts_with("Current through branch ") => {
                    return None;
                }
                None => quantity.name.clone(),
            };
            Some((label, compact_readout(quantity.value, &quantity.units)))
        })
        .collect()
}

/// This instance's own findings from a check of the drawing as it stands,
/// and its stress against the safe operating area when a run measured it.
/// With neither, the section is absent: a clean or unchecked instance is the
/// normal state, and the sheet's Checks section owns the check itself.
pub fn component_checks(ui: &mut Ui, cx: &Cx<'_, DesignFeature>, component: &Component) {
    let findings = current_findings(cx.model, |violation| {
        violation_targets_component(violation, component)
    });
    let soa = device_engine_name(cx.model, component)
        .and_then(|device| retained_component_soa(cx.model, &device));
    if findings.is_empty() && soa.is_none() {
        return;
    }
    section_header(ui, "Checks", None);
    if !findings.is_empty() {
        property_row_problem(
            ui,
            "Connectivity",
            &count_label(findings.len(), "finding"),
            findings_problem(&findings),
        );
    }
    if let Some(soa) = soa {
        property_row_problem(ui, "Safe operating area", &soa.label, soa.problem);
    }
}

pub(super) fn violation_targets_component(violation: &DrcViolation, component: &Component) -> bool {
    // A finding inside an instantiated cellview names that cellview's
    // components, and `amp`'s `R1` is not this sheet's `R1` however alike the
    // two references read.
    if matches!(violation.location, DrcLocation::InsideInstance { .. }) {
        return false;
    }
    // A terminal finding belongs to the component that owns the terminal, and
    // so does a finding that involves the component or one of its terminals:
    // a loop through it, a name it shares, an output of it on a shorted net.
    // Each is matched by identity, never by name, so an instance with no
    // authored reference is found and two instances that share a name are
    // told apart.
    let this = |location: &DrcLocation| {
        matches!(
            location,
            DrcLocation::Component { id, .. } | DrcLocation::Terminal { component_id: id, .. }
                if *id == component.id
        )
    };
    this(&violation.location)
        || violation
            .related
            .iter()
            .any(|related| this(&related.location))
}

/// Resolve only current, source-attributed SOA evidence for the selected
/// instance, `device` as the engine names it. A run of the circuit before an
/// edit is deliberately ignored: its margin beside the changed schematic
/// would be unsafe.
pub(super) fn retained_component_soa(model: &Model, device: &str) -> Option<ComponentSoaDisplay> {
    let run = model.simulation.active_run()?;
    run.prepared_receipt()?;
    if model.shown_values_out_of_date().is_some() {
        return None;
    }

    let mut evaluations = Vec::new();
    for analysis in &run.analyses {
        if !analysis.success || analysis.provenance.is_none() {
            continue;
        }
        evaluations.extend(
            analysis
                .checks
                .soa
                .iter()
                .filter(|evaluation| evaluation.device_id.eq_ignore_ascii_case(device)),
        );
    }

    component_soa_display(&evaluations)
}
