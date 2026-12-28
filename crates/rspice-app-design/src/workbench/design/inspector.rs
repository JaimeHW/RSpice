//! Selection-dispatched design inspector.
//!
//! The right panel inspects exactly one object class at a time, chosen from
//! the schematic selection: an instance, a conductor, a documentation
//! object, the whole selected set, or — when nothing is selected — the sheet
//! itself. Every row is backed by live document state; no panel narrates a
//! fact the open design cannot supply.

mod annotation;
pub mod component;
pub mod model_bin;
pub mod model_evidence;
mod selection;
/// Visible to the workbench so the library browser's own gate can render this
/// pane beside it: the two panels state the same counts about the same design,
/// and a review that only ever opened one of them would not see them disagree.
pub mod stimulus;
pub mod symbol;

use component::*;
use model_evidence::{ComponentModelEvidence, component_model_evidence};

use std::collections::{HashMap, HashSet};

use egui::Ui;

use crate::schematic::view::sheet_visibility::{self, SheetScope};
use crate::state::{
    AnalysisResultPayload, CellViewRef, Component, ComponentType, DisplayMode, PropertyDefinition,
    PropertyType, PropertyValue,
};
use crate::ui::icons::Icon;
use crate::ui::widgets::Button;
use crate::workbench::app::actions::workspace::{
    commit_inline_component_edit, commit_inline_session, commit_pending_inspector_edit,
    commit_shared_edit, inline_edit_authority, inline_edit_is_stale, is_of_the_drawing_in_front,
    leave_inline_field, sync_active_schematic,
};
use crate::workbench::app::dialogs::selection::shared_properties::selected_instances;
use crate::workbench::app_state::Model;
use crate::workbench::design::DesignFeature;
use crate::workbench::design_system::{
    Problem, PropertyRowCaption, problem_line, property_row, property_row_captioned,
    property_row_combo, property_row_combo_noted, property_row_input_captioned,
    property_row_input_with_hint, property_row_problem,
};
use crate::workbench::framework::feature::Cx;
use crate::workbench::framework::requests::{
    Drain, EditModel, Request, RevealModel, RevealUndefinedModel,
};
use crate::workbench::slots::DesignState;
use crate::workbench::state::{InlineEditField, WorkbenchSession, Workspace};
use rspice_design::connectivity::extract_with_hierarchy as extract;
use rspice_design::connectivity::summary::{DesignNet, NetClass};
use rspice_design::drc::{DrcLocation, DrcViolation};
use rspice_design::hierarchy::HierarchySource;

use crate::workbench::docks::inspector::shared::{
    checks_current, count_label, current_findings, findings_problem,
};
use crate::workbench::docks::inspector::soa::{ComponentSoaDisplay, component_soa_display};
use rspice_ui_kit::panels::inspector::muted_inspector_copy;
use rspice_ui_kit::panels::{
    section_block_gap, section_header, section_header_explained, section_header_words,
};

// =============================================================================
// Subject resolution
// =============================================================================

/// What the design inspector is inspecting this frame.
///
/// Resolution is most-specific-first: one object of a known class beats the
/// set, and the set beats the sheet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum DesignSubject {
    /// Exactly one component instance.
    Component(u64),
    /// Exactly one non-electrical design note.
    Note(u64),
    /// Exactly one non-electrical documentation shape.
    Shape(u64),
    /// Exactly one retained schematic probe marker.
    Probe(u64),
    /// Exactly one bus.
    Bus(u64),
    /// Exactly one bus tap.
    BusTap(u64),
    /// A conductor selection that resolves to exactly one named net.
    Net(String),
    /// Several objects, or conductors spanning several nets.
    Multi,
    /// Nothing is selected: the sheet is the object.
    Sheet,
}

/// Wire IDs implied by the selection, including wires that merely own a
/// selected segment or vertex.
fn selected_wire_ids(model: &Model) -> Vec<u64> {
    let selection = &model.schematic.session.editor.selection;
    let mut ids: Vec<u64> = selection.wires.iter().copied().collect();
    ids.extend(
        selection
            .wire_segments
            .iter()
            .map(|segment| segment.wire_id),
    );
    ids.extend(selection.wire_vertices.iter().map(|vertex| vertex.wire_id));
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// `true` when the selection holds conductors only — wires, their segments
/// and vertices, and net labels — and at least one of them.
fn conductors_only(model: &Model) -> bool {
    let selection = &model.schematic.session.editor.selection;
    let empty = selection.wires.is_empty()
        && selection.wire_segments.is_empty()
        && selection.wire_vertices.is_empty()
        && selection.junctions.is_empty()
        && selection.net_labels.is_empty();
    !empty
        && selection.components.is_empty()
        && selection.buses.is_empty()
        && selection.bus_taps.is_empty()
        && selection.design_notes.is_empty()
        && selection.documentation_shapes.is_empty()
        && selection.probes.is_empty()
}

pub(super) fn subject(model: &Model, nets: &[DesignNet]) -> DesignSubject {
    let selection = &model.schematic.session.editor.selection;
    if let Some(name) = navigator_selected_net_name(model, nets) {
        return DesignSubject::Net(name);
    }
    if let Some(id) = selection.single_component() {
        if let Some(port) = model
            .schematic
            .document()
            .components
            .iter()
            .find(|component| component.id == id)
            .and_then(Component::port_spec)
            && nets
                .iter()
                .any(|net| net.name.eq_ignore_ascii_case(&port.name))
        {
            // Interface ports are named conductors with a direction contract,
            // not ordinary instances. Route them through the same net
            // inspector so identity, terminals, OP evidence and actions stay
            // consistent whether the user selected a wire, label, or port.
            return DesignSubject::Net(port.name);
        }
        return DesignSubject::Component(id);
    }
    if let Some(id) = selection.single_design_note() {
        return DesignSubject::Note(id);
    }
    if let Some(id) = selection.single_documentation_shape() {
        return DesignSubject::Shape(id);
    }
    if let Some(id) = selection.single_probe() {
        return DesignSubject::Probe(id);
    }
    if let Some(id) = selection.single_bus() {
        return DesignSubject::Bus(id);
    }
    if let Some(id) = selection.single_bus_tap() {
        return DesignSubject::BusTap(id);
    }
    if conductors_only(model)
        && let Some(name) = selected_net_name(model, nets)
    {
        return DesignSubject::Net(name);
    }
    if selection.is_empty() {
        return DesignSubject::Sheet;
    }
    DesignSubject::Multi
}

/// The Navigator can select a legal semantic net that has no drawn wire or
/// label. Accept that runtime authority only while both the current net
/// projection and the concrete schematic selection still match exactly.
fn navigator_selected_net_name(model: &Model, nets: &[DesignNet]) -> Option<String> {
    let authority = model
        .schematic
        .session
        .editor
        .net_highlight
        .selected_net_name
        .as_deref()?;
    let net = nets
        .iter()
        .find(|net| net.name.eq_ignore_ascii_case(authority))?;
    let mut wire_ids = net.wire_ids.clone();
    wire_ids.sort_unstable();
    wire_ids.dedup();
    let mut component_ids = net
        .terminals
        .iter()
        .map(|terminal| terminal.component_id)
        .collect::<Vec<_>>();
    component_ids.sort_unstable();
    component_ids.dedup();
    if model
        .schematic
        .session
        .editor
        .net_highlight
        .highlighted_wires
        != wire_ids.iter().copied().collect()
    {
        return None;
    }

    let selection = &model.schematic.session.editor.selection;
    let no_other_classes = selection.wire_segments.is_empty()
        && selection.wire_vertices.is_empty()
        && selection.junctions.is_empty()
        && selection.buses.is_empty()
        && selection.bus_taps.is_empty()
        && selection.net_labels.is_empty()
        && selection.design_notes.is_empty()
        && selection.documentation_shapes.is_empty()
        && selection.probes.is_empty();
    let exact_wires = selection.wires.iter().copied().collect::<HashSet<_>>()
        == wire_ids.iter().copied().collect();
    let exact_components = if wire_ids.is_empty() {
        selection.components.iter().copied().collect::<HashSet<_>>()
            == component_ids.iter().copied().collect()
    } else {
        selection.components.is_empty()
    };
    (no_other_classes && exact_wires && exact_components).then(|| net.name.clone())
}

/// The single net a conductor selection resolves to, or `None` when the
/// selection spans several nets or resolves to none.
fn selected_net_name(model: &Model, nets: &[DesignNet]) -> Option<String> {
    let mut resolved: Option<String> = None;
    let mut accept = |candidate: &str| -> bool {
        match resolved.as_deref() {
            Some(existing) => existing.eq_ignore_ascii_case(candidate),
            None => {
                resolved = Some(candidate.to_owned());
                true
            }
        }
    };
    let selection = &model.schematic.session.editor.selection;
    // The one extraction says which net a drawn point is on, as the deck
    // emits it; traced once, and only when a label or a junction asks.
    let connectivity = (!selection.net_labels.is_empty() || !selection.junctions.is_empty())
        .then(|| extract(&model.schematic, None));
    // A selected label stands for the net its point joins, whatever its own
    // text: an OUT label on the ground net is on net 0, and a second label
    // on a net another name already leads is on that net. Only a label on
    // no conductor names its net by its text.
    for label in &model.schematic.document().net_labels {
        if !selection.net_labels.contains(&label.id) {
            continue;
        }
        let joined = connectivity
            .as_ref()
            .and_then(|connectivity| connectivity.net_at(label.pos))
            .map(|extracted| {
                extracted
                    .wires
                    .iter()
                    .filter_map(|wire_id| nets.iter().find(|net| net.wire_ids.contains(wire_id)))
                    .map(|net| net.name.as_str())
                    .collect::<Vec<_>>()
            })
            .filter(|names| !names.is_empty())
            .unwrap_or_else(|| vec![label.name.as_str()]);
        for name in joined {
            if !accept(name) {
                return None;
            }
        }
    }
    for wire_id in selected_wire_ids(model) {
        let Some(net) = nets.iter().find(|net| net.wire_ids.contains(&wire_id)) else {
            continue;
        };
        if !accept(&net.name) {
            return None;
        }
    }
    if let Some(connectivity) = &connectivity {
        // A junction marker names the conductors the one extraction puts on
        // its node, so the inspector resolves the same net the deck emits. A
        // marker standing mid-conductor is not itself a node of the traced
        // graph: geometry says which conductor lies under it and the extraction
        // still says which net that conductor is on, so membership is never
        // re-derived here. An ambiguous crossing takes one stable seed rather
        // than joining two electrical nets.
        for junction in &selection.junctions {
            let Some(extracted) = connectivity.net_at(junction.pos).or_else(|| {
                model
                    .schematic
                    .document()
                    .wires
                    .iter()
                    .filter(|wire| wire.contains_point(junction.pos))
                    .min_by_key(|wire| wire.id)
                    .and_then(|wire| connectivity.net_of_wire(wire.id))
            }) else {
                continue;
            };
            for wire_id in &extracted.wires {
                let Some(net) = nets.iter().find(|net| net.wire_ids.contains(wire_id)) else {
                    continue;
                };
                if !accept(&net.name) {
                    return None;
                }
            }
        }
    }
    resolved
}

// =============================================================================
// Entry point
// =============================================================================

/// Settle the inline edit before the shell lends the inspector its context,
/// so the dispatcher's answers it reads are taken for the selection it then
/// shows. An edit whose instance changed under it ends silently when nothing
/// typed would be lost; one the selection has moved off is committed, and
/// when that fails its instance is selected again and held in the inspector
/// so the edit can be corrected. A refused draft the reader moved on from
/// holds its instance the same way, and goes only with its instance or its
/// document. A symbol's inspector holds no inline edit.
pub fn prepare(cx: &mut Cx<'_, DesignFeature>) {
    cx.state.inspector_holds_failed_edit = None;
    if cx.model.workspace.content.active_view_type() == Some(crate::state::ViewType::Symbol) {
        return;
    }
    let authority = inline_edit_authority(cx.model);
    let read_only = cx.model.schematic_edit_read_only();
    let components = &cx.model.schematic.document().components;
    cx.wb.inline_edit.retain_refused(|refused| {
        refused.authority == authority
            && !read_only
            && components
                .iter()
                .any(|component| component.id == refused.expected.id)
    });
    settle_left_shared_values(cx);
    let editing = match cx.wb.inline_edit.session() {
        Some(session) if inline_edit_is_stale(cx.model, session) => {
            if session.candidate.as_ref() == Some(&session.expected) {
                cx.wb.inline_edit.end();
            }
            return;
        }
        Some(session) => session.expected.id,
        None => match cx.wb.inline_edit.refused().first() {
            Some(refused) => refused.expected.id,
            None => return,
        },
    };
    let sheet = sheet_connectivity(cx.model);
    if subject(cx.model, &sheet.nets) == DesignSubject::Component(editing) {
        return;
    }
    if commit_inline_component_edit(cx.model, cx.wb).is_err() {
        cx.model
            .schematic
            .session
            .editor
            .selection
            .select_only_component(editing);
        cx.state.inspector_holds_failed_edit = Some(editing);
    }
}

/// Write what was typed for several parts to them once other parts are
/// selected, and select them again when they refuse it, so it can be put
/// right in the field that holds it. What was typed goes with the drawing or
/// a part it was typed for.
fn settle_left_shared_values(cx: &mut Cx<'_, DesignFeature>) {
    if cx.wb.inline_edit.shared().is_empty() {
        return;
    }
    let read_only = cx.model.schematic_edit_read_only();
    let components = &cx.model.schematic.document().components;
    cx.wb.inline_edit.retain_shared(|edit| {
        !read_only
            && is_of_the_drawing_in_front(cx.model, &edit.authority)
            && edit
                .parts
                .iter()
                .all(|part| components.iter().any(|component| component.id == *part))
    });
    let selected = selected_instances(&cx.state.property_registry, cx.model);
    let left = cx
        .wb
        .inline_edit
        .shared()
        .iter()
        .filter(|edit| selected.as_ref() != Some(&edit.parts))
        .cloned()
        .collect::<Vec<_>>();
    let mut refused = None;
    for edit in left {
        let parts = edit.parts.clone();
        match commit_shared_edit(cx.model, cx.wb, edit) {
            Ok(true) => rspice_app_runs::workbench::preflight::invalidate(
                &mut cx.runs.preflight,
                &mut *cx.handles.run_controller,
            ),
            Ok(false) => {}
            Err(_) => {
                refused.get_or_insert(parts);
            }
        }
    }
    if let Some(parts) = refused {
        let selection = &mut cx.model.schematic.session.editor.selection;
        selection.clear();
        for part in parts {
            selection.select_component(part);
        }
    }
}

/// The request that commits what the sheet's section holds typed, raised
/// by a pass of the design inspector that shows something other than the
/// sheet. The shell answers it once the inspector has drawn.
#[derive(Clone, Debug)]
pub struct CommitSheetSection(pub egui::Context);

impl Request for CommitSheetSection {
    const DRAIN: Drain = Drain::AfterContribution;
}

pub fn show(ui: &mut Ui, cx: &mut Cx<'_, DesignFeature>) {
    cx.state.inspector_yields_to_sheet = false;
    // prepare() ended a stale edit with nothing typed; one with a draft
    // says so and offers to discard it.
    if let Some(session) = cx.wb.inline_edit.session()
        && inline_edit_is_stale(cx.model, session)
        && session.candidate.as_ref() != Some(&session.expected)
    {
        muted_inspector_copy(
            ui,
            "The design changed under your edit. Your text was not applied.",
        );
        // Wrapped rather than elided: the draft is the reader's own unsaved
        // text, and all of it has to stay readable until it is discarded.
        crate::workbench::design_system::property_row_wrapped(
            ui,
            &session.expected.name,
            &session.buffer,
        );
        if ui.button("Discard inspector draft").clicked() {
            cx.wb.inline_edit.end();
        }
        return;
    }
    let sheet = sheet_connectivity(cx.model);
    if let Some(reason) = sheet.unresolved.as_deref() {
        unresolved_projection_note(ui, reason);
    }
    let inspected = match cx.state.inspector_holds_failed_edit {
        Some(editing) => DesignSubject::Component(editing),
        None => subject(cx.model, &sheet.nets),
    };

    if inspected != DesignSubject::Sheet {
        cx.wb.outbox.push(CommitSheetSection(ui.ctx().clone()));
    }

    match inspected {
        DesignSubject::Component(id) => component_panel(ui, cx, id, &sheet),
        DesignSubject::Net(name) => net_panel(ui, cx, &name, &sheet.nets),
        DesignSubject::Note(id) => note_panel(ui, cx, id),
        DesignSubject::Shape(id) => shape_panel(ui, cx, id),
        DesignSubject::Probe(id) => probe_panel(ui, cx, id),
        DesignSubject::Bus(id) => bus_panel(ui, cx.model, id),
        DesignSubject::BusTap(id) => bus_tap_panel(ui, cx.model, id),
        DesignSubject::Multi => multi_panel(ui, cx),
        DesignSubject::Sheet => cx.state.inspector_yields_to_sheet = true,
    }
}

/// Connectivity for the open sheet as the configured design resolves it: its
/// nets, and every instance's declared terminals paired with the net each one
/// binds.
pub struct SheetConnectivity {
    pub nets: std::sync::Arc<Vec<DesignNet>>,
    /// Instance ID → declared terminals in symbol order, each with the net
    /// it binds or `None` when the pin is open.
    pub terminals: HashMap<u64, Vec<(String, Option<String>)>>,
    /// Why the design projection could not be built, when it could not.
    /// Present means the two collections above are empty by refusal rather
    /// than because the sheet has nothing on it.
    pub unresolved: Option<String>,
}

/// Resolve the open sheet's connectivity from the design projection.
///
/// The projection is memoized on the content it derives from, so reading it
/// per frame costs a digest rather than a hierarchy walk — and reading it is
/// what keeps the inspector's net names identical to the ones netlisting
/// emits. A version-keyed cache here would be wrong anyway: net identity
/// depends on instance values and port parameters, which do not advance the
/// schematic topology version.
pub fn sheet_connectivity(model: &Model) -> SheetConnectivity {
    let projection = match model.design_projection_through_gesture() {
        Ok(projection) => projection,
        Err(error) => {
            return SheetConnectivity {
                nets: std::sync::Arc::new(Vec::new()),
                terminals: HashMap::new(),
                unresolved: Some(error.to_string()),
            };
        }
    };
    let hierarchy =
        HierarchySource::from_design_projection(model.library_manager.catalog(), &projection);
    let nets = viewed_nets(model, &projection);
    let bus_pins = (!model.schematic.document().buses.is_empty()).then(|| {
        rspice_design::connectivity::summary::projection_bus_pins(
            model.library_manager.catalog(),
            &projection,
            &model.workspace.content.active_view.key(),
        )
    });

    let mut bound: HashMap<(u64, &str), &str> = HashMap::new();
    for net in nets.iter() {
        let is_isolated_terminal = net.terminals.len() == 1
            && net.wire_ids.is_empty()
            && net.port.is_none()
            && !net.authored_name;
        if is_isolated_terminal {
            continue;
        }
        for terminal in &net.terminals {
            bound.insert(
                (terminal.component_id, terminal.pin.as_str()),
                net.name.as_str(),
            );
        }
    }

    let terminals = model
        .schematic
        .document()
        .components
        .iter()
        .map(|component| {
            let resolved = component
                .library_cell
                .as_ref()
                .and_then(|binding| hierarchy.resolved_symbol_for(binding));
            let mut pins: Vec<(String, Option<String>)> = component
                .terminal_positions_resolved(resolved.as_ref())
                .into_iter()
                .map(|(pin, position)| {
                    // The net list spells a vector pin as separate bits. The
                    // component has one terminal for the entire matched bus.
                    if let Some((port, bus)) = bus_pins
                        .as_ref()
                        .and_then(|pins| pins.at(component.id, position))
                    {
                        return (port.clone(), Some(bus.clone()));
                    }
                    let net = bound
                        .get(&(component.id, pin.as_str()))
                        .map(|name| (*name).to_owned());
                    (pin, net)
                })
                .collect();
            if let Some(order) = component
                .library_cell
                .as_ref()
                .and_then(|binding| port_order(&hierarchy, binding))
            {
                // A pin the order does not name keeps its place after the
                // ones it does.
                pins.sort_by_key(|(pin, _)| {
                    order
                        .iter()
                        .position(|port| port.eq_ignore_ascii_case(pin))
                        .unwrap_or(order.len())
                });
            }
            (component.id, pins)
        })
        .collect();

    SheetConnectivity {
        nets,
        terminals,
        unresolved: None,
    }
}

/// The order a cell instance's ports are read in, as its card lists its
/// nodes: the order a module or a template-bound cell states, else its
/// master's interface; `None` where neither says, and the symbol's order
/// stands.
fn port_order(
    hierarchy: &HierarchySource<'_>,
    binding: &crate::state::LibraryCellInstance,
) -> Option<Vec<String>> {
    if !binding.terminal_order.is_empty() {
        return Some(binding.terminal_order.clone());
    }
    hierarchy
        .schematic_master_for_binding(binding)
        .map(|master| {
            master
                .interface_ports()
                .into_iter()
                .map(|port| port.name)
                .collect::<Vec<_>>()
        })
        .filter(|ports| !ports.is_empty())
}

/// The open sheet's nets as the occurrence it is open at joins them: below
/// the root, an interface port's net reads the kind of the net it joins
/// through the instance pins above it, as the run does.
pub fn viewed_nets(
    model: &Model,
    projection: &rspice_design::projection::DesignProjection,
) -> std::sync::Arc<Vec<DesignNet>> {
    let content = &model.workspace.content;
    match content.active_occurrence() {
        Some(occurrence) if occurrence.terminal_master() == &content.active_view => {
            rspice_design::connectivity::summary::occurrence_nets(
                model.library_manager.catalog(),
                projection,
                occurrence,
            )
        }
        _ => rspice_design::connectivity::summary::projection_nets(
            model.library_manager.catalog(),
            projection,
            &content.active_view.key(),
        ),
    }
}

/// State the reason the configured design did not resolve where the sheet's
/// connectivity rows would have been. An inspector that silently showed the
/// editor buffer's nets instead would name conductors the run will not have.
fn unresolved_projection_note(ui: &mut Ui, reason: &str) {
    problem_line(ui, Problem::Warning, reason);
}

// =============================================================================
// Title
// =============================================================================

/// The inspected object, named on one row: its name, then what it is, then —
/// below the design root — the occurrence it sits in. A line too long for the
/// panel is cut at its end, so the name always stays readable.
fn object_title(ui: &mut Ui, name: &str, kind: Option<&str>, occurrence: Option<&str>) {
    let _ = object_title_with(ui, name, kind, occurrence, Vec::new());
}

/// [`object_title`] as the panel's title band, with the object's actions at
/// its trailing edge. Returns each button's response, in the order given.
fn object_title_with(
    ui: &mut Ui,
    name: &str,
    kind: Option<&str>,
    occurrence: Option<&str>,
    buttons: Vec<Button<'_>>,
) -> Vec<egui::Response> {
    crate::workbench::design_system::inspector_title(ui, name, kind, occurrence, buttons)
}

// =============================================================================
// Shared section pieces
// =============================================================================

/// How wide the inspector's label column is, shared with the sheet's panel:
/// see [`inspector_label_width`].
pub(super) use rspice_schematic_editor::component_properties::inspector_label_width;

/// The sheet one inspected object lives on, stated where the object's own
/// identity is.
///
/// It appears only above one sheet: in a single-sheet cell view the sheet and
/// the drawing are the same object, so a row repeating the document's name
/// says nothing. The catalog answers for both the page number and the name,
/// which is what keeps this row, the strip's chip and the status bar's page
/// segment from disagreeing.
fn sheet_row(ui: &mut Ui, model: &Model, object_id: u64) {
    let Some(catalog) = sheet_visibility::multi_sheet_catalog(model) else {
        return;
    };
    let key = model.workspace.content.active_schematic_reference().key();
    let Some(id) = model
        .workspace
        .content
        .design_management
        .sheet_for_object_or_active(&key, object_id)
    else {
        return;
    };
    let Some((page, _)) = catalog.page_number_and_count(id) else {
        return;
    };
    let shown = match catalog.name_beside_page(id) {
        Some(name) => format!("Sheet {page} \u{00b7} {name}"),
        None => format!("Sheet {page}"),
    };
    property_row(ui, "Sheet", &shown);
}

// =============================================================================
// Inline instance editing lives in `design/inline_instance.rs`.
pub mod inline_instance;
use inline_instance::*;

// =============================================================================
// Multi-selection inspector
// =============================================================================

fn multi_panel(ui: &mut Ui, cx: &mut Cx<'_, DesignFeature>) {
    // The docks share one reading position, so a selection reaching across a
    // sheet boundary — which a navigator net row can produce — is reported
    // here exactly as the navigator lists it.
    let scope = sheet_visibility::sheet_scope(ui.ctx());
    let selected: Vec<Component> = cx
        .model
        .schematic
        .document()
        .components
        .iter()
        .filter(|component| {
            cx.model
                .schematic
                .session
                .editor
                .selection
                .has_component(component.id)
        })
        .filter(|component| sheet_visibility::object_is_in_scope(cx.model, scope, component.id))
        .cloned()
        .collect();
    let total = match scope {
        SheetScope::AllSheets => cx.model.schematic.session.editor.selection.count(),
        SheetScope::ActiveSheet => cx
            .model
            .selection_on_active_sheet(&cx.model.schematic.session.editor.selection)
            .count(),
    };
    // The instances are named only when the set holds something else too: a
    // set of instances alone is counted once, by the title itself.
    let instances = (!selected.is_empty() && selected.len() < total).then(|| {
        format!(
            "{} instance{}",
            selected.len(),
            if selected.len() == 1 { "" } else { "s" }
        )
    });
    // The set's own action, Properties, brings the Parameters its instances
    // share into view with the caret in the first, as Q does; the toolbar,
    // the context menu and the keys act on the set too. Refused, it says why
    // on hover.
    let availability = crate::workbench::design::own_command_availability(
        cx,
        crate::workbench::design::commands::DesignCommand::ObjectProperties,
    );
    let refusal = match availability {
        crate::workbench::framework::command_registry::CommandAvailability::Disabled(reason) => {
            Some(reason)
        }
        _ => None,
    };
    let properties = object_title_with(
        ui,
        &format!("{total} selected"),
        instances.as_deref(),
        None,
        vec![
            Button::new("Properties\u{2026}")
                .enabled(availability.is_available())
                .unavailable(refusal),
        ],
    );
    if properties.first().is_some_and(egui::Response::clicked) {
        cx.execute(crate::workbench::design::commands::DesignCommand::ObjectProperties.key());
    }
    // The label column stands where a single part's does, so the fields do
    // not move as the selection grows or shrinks.
    let labels = inspector_label_width(ui, std::iter::empty());
    crate::workbench::design_system::label_column(ui, labels, |ui| {
        // The set's instances, one row each: a press picks that one out of
        // the set.
        section_header(ui, "Instances", Some(&selected.len().to_string()));
        if selected.is_empty() {
            muted_inspector_copy(ui, "No instances selected.");
            return;
        }
        selection::instance_table(ui, cx, &selected.iter().collect::<Vec<_>>());
        // Whether they are left out of simulation, for every one at once,
        // set off from the table so it does not read as one of its rows.
        crate::workbench::design_system::section_block_gap(ui);
        component::simulation_exclusion_row(
            ui,
            cx,
            &selected
                .iter()
                .map(|component| component.id)
                .collect::<Vec<_>>(),
        );
        // Then what they all have, edited for every one at once.
        selection::shared_form(ui, cx);
    });
}

// =============================================================================
// Documentation objects
// =============================================================================

fn note_panel(ui: &mut Ui, cx: &mut Cx<'_, DesignFeature>, id: u64) {
    let Some(note) = cx
        .model
        .schematic
        .document()
        .design_notes
        .iter()
        .find(|note| note.id == id)
        .cloned()
    else {
        return;
    };
    object_title(ui, "Note", Some(note.kind.label()), None);
    // Every panel's fields start on one line, a part's, a net's and the
    // sheet's alike, so a change of selection moves no field.
    let labels = inspector_label_width(ui, std::iter::empty());
    crate::workbench::design_system::label_column(ui, labels, |ui| {
        section_block_gap(ui);
        property_row(ui, "Text", &note.text);
        annotation::note_lettering_rows(ui, cx, &note);
        property_row(ui, "Layer", note.layer.label());
        sheet_row(ui, cx.model, id);
    });
}

fn shape_panel(ui: &mut Ui, cx: &mut Cx<'_, DesignFeature>, id: u64) {
    let Some(shape) = cx
        .model
        .schematic
        .document()
        .documentation_shapes
        .iter()
        .find(|shape| shape.id == id)
        .cloned()
    else {
        return;
    };
    object_title(ui, "Shape", Some(shape.kind().label()), None);
    let labels = inspector_label_width(ui, std::iter::empty());
    crate::workbench::design_system::label_column(ui, labels, |ui| {
        section_block_gap(ui);
        annotation::shape_style_rows(ui, cx, &shape);
        property_row(ui, "Layer", shape.layer.label());
        sheet_row(ui, cx.model, id);
    });
}

/// One bus: what it is declared as, how many bits it carries and how many
/// taps leave it. Its declaration is edited through Properties, as a
/// label's name is.
fn bus_panel(ui: &mut Ui, model: &Model, id: u64) {
    let document = model.schematic.document();
    let Some(bus) = document.buses.iter().find(|bus| bus.id == id) else {
        return;
    };
    let declaration = bus.declaration.as_ref();
    object_title(
        ui,
        declaration.map_or("Bus", |declaration| declaration.name.as_str()),
        Some("Bus"),
        None,
    );
    let taps = document
        .bus_taps
        .iter()
        .filter(|tap| tap.bus_id == id)
        .count();
    let labels = inspector_label_width(ui, std::iter::empty());
    crate::workbench::design_system::label_column(ui, labels, |ui| {
        section_block_gap(ui);
        property_row(
            ui,
            "Name",
            &declaration.map_or_else(|| "Not declared".to_owned(), ToString::to_string),
        );
        if let Some(declaration) = declaration {
            property_row(ui, "Width", &bit_count(declaration.width()));
        }
        property_row(ui, "Taps", &taps.to_string());
        sheet_row(ui, model, id);
    });
}

/// One bus tap: the bits it takes, the bus it takes them from, and which
/// way it leaves the bus.
fn bus_tap_panel(ui: &mut Ui, model: &Model, id: u64) {
    let document = model.schematic.document();
    let Some(tap) = document.bus_taps.iter().find(|tap| tap.id == id) else {
        return;
    };
    let slice = tap.slice.to_string();
    object_title(ui, &slice, Some("Bus tap"), None);
    let source = document
        .buses
        .iter()
        .find(|bus| bus.id == tap.bus_id)
        .and_then(|bus| bus.declaration.as_ref())
        .map_or_else(|| "Not declared".to_owned(), ToString::to_string);
    let labels = inspector_label_width(ui, std::iter::empty());
    crate::workbench::design_system::label_column(ui, labels, |ui| {
        section_block_gap(ui);
        property_row(ui, "Bus", &source);
        property_row(ui, "Bits", &slice);
        property_row(ui, "Width", &bit_count(tap.slice.width()));
        property_row(ui, "Orientation", tap_orientation_label(tap.orientation));
        sheet_row(ui, model, id);
    });
}

fn bit_count(width: usize) -> String {
    format!("{width} bit{}", if width == 1 { "" } else { "s" })
}

/// The orientation as Properties names it.
const fn tap_orientation_label(orientation: crate::state::BusTapOrientation) -> &'static str {
    use crate::state::BusTapOrientation;
    match orientation {
        BusTapOrientation::Automatic => "Automatic",
        BusTapOrientation::Left => "Left",
        BusTapOrientation::Right => "Right",
        BusTapOrientation::Up => "Up",
        BusTapOrientation::Down => "Down",
    }
}

pub fn probe_panel(ui: &mut Ui, cx: &mut Cx<'_, DesignFeature>, id: u64) {
    let Some(probe) = cx
        .model
        .schematic
        .document()
        .probes
        .iter()
        .find(|probe| probe.id == id)
        .cloned()
    else {
        return;
    };
    let bound = probe.source_expression.as_deref();
    let kind = match probe.difference_end {
        None => "Probe",
        Some(crate::state::DifferenceEnd::Plus) => "Two-net probe, plus end",
        Some(crate::state::DifferenceEnd::Minus) => "Two-net probe, minus end",
    };
    // Showing the signal is the panel's one action, in the title band where
    // a part's Properties and a net's Plot V stand.
    let pressed = object_title_with(
        ui,
        &probe.reference,
        Some(kind),
        None,
        bound
            .map(|_| Button::new("Show in results").icon(Icon::Results))
            .into_iter()
            .collect(),
    );
    let show = pressed.first().is_some_and(egui::Response::clicked);

    let writable = !cx.model.schematic_edit_read_only();
    let mut enabled = probe.enabled;
    let mut plot_on_materialization = probe.plot_on_materialization;
    let labels = inspector_label_width(ui, std::iter::empty());
    crate::workbench::design_system::label_column(ui, labels, |ui| {
        section_block_gap(ui);
        // A probe that names no signal saves nothing; that is the one thing
        // about it to act on.
        property_row_problem(
            ui,
            "Signal",
            bound.unwrap_or("not bound"),
            bound.is_none().then_some(Problem::Warning),
        );
        sheet_row(ui, cx.model, id);
        // Whether each run saves the signal, and plots it once saved, as
        // the Save and Plot columns of ADE's outputs say.
        let save =
            crate::workbench::design_system::property_row_switch(ui, "Save", enabled, writable);
        if save.changed() {
            enabled = !enabled;
        }
        if !writable {
            save.on_hover_text("The active schematic is read-only.");
        }
        let plot = crate::workbench::design_system::property_row_switch(
            ui,
            "Plot",
            plot_on_materialization,
            writable && enabled,
        );
        if plot.changed() {
            plot_on_materialization = !plot_on_materialization;
        }
        if !writable {
            plot.on_hover_text("The active schematic is read-only.");
        } else if !enabled {
            plot.on_hover_text("Save the signal before choosing to plot it.");
        }
    });
    if enabled != probe.enabled || plot_on_materialization != probe.plot_on_materialization {
        let changed = cx
            .model
            .schematic
            .edit_probe_intent(id, enabled, plot_on_materialization);
        if changed {
            sync_active_schematic(cx.model, cx.wb);
            rspice_app_runs::workbench::preflight::invalidate(
                &mut cx.runs.preflight,
                &mut *cx.handles.run_controller,
            );
        }
    }

    if let Some(expression) = bound.filter(|_| show) {
        if writable {
            let changed = crate::schematic::view::ensure_probe_visible_with_feedback(
                &mut crate::schematic::view::canvas_parts_in(cx),
                expression,
                expression,
            );
            if changed {
                rspice_app_runs::workbench::preflight::invalidate(
                    &mut cx.runs.preflight,
                    &mut *cx.handles.run_controller,
                );
            }
        } else {
            crate::schematic::view::ensure_retained_probe_visible_with_feedback(
                &mut crate::schematic::view::canvas_parts_in(cx),
                expression,
                expression,
            );
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod tests;
