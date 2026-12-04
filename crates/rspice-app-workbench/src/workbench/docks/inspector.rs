//! Context inspector with authoritative object and provenance details.

pub mod shared;
pub mod soa;

use rspice_ui_kit::panels::{PANEL_INSET, panel_body};
use rspice_ui_kit::widgets::{DockStrip, StripTab};

use egui::{ScrollArea, Ui};

use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::workbench::framework::host::Point;
use crate::workbench::framework::workbench_host::WorkbenchHost;

use super::super::state::{DesignDockPage, Workspace};

pub const INSPECTOR_SCROLL_HISTORY_LIMIT: usize = 64;

#[derive(Clone, Debug, Default)]
pub struct InspectorScrollMemory {
    active: Option<String>,
    /// Recent `(subject identity, vertical offset)` entries, oldest first.
    pub offsets: Vec<(String, f32)>,
}

impl InspectorScrollMemory {
    pub fn begin_subject(&mut self, identity: &str) -> Option<f32> {
        if self.active.as_deref() == Some(identity) {
            return None;
        }
        self.active = Some(identity.to_owned());
        Some(
            self.offsets
                .iter()
                .find(|(subject, _)| subject == identity)
                .map_or(0.0, |(_, offset)| *offset),
        )
    }

    pub fn record(&mut self, identity: String, offset: f32) {
        if let Some(index) = self
            .offsets
            .iter()
            .position(|(subject, _)| subject == &identity)
        {
            self.offsets.remove(index);
        }
        self.offsets.push((identity, offset.max(0.0)));
        if self.offsets.len() > INSPECTOR_SCROLL_HISTORY_LIMIT {
            self.offsets.remove(0);
        }
    }
}

fn inspector_scroll_memory_id() -> egui::Id {
    egui::Id::new("workbench.inspector.scroll-memory")
}

/// Validate the exact catalog binding without changing the schematic.
///
/// The Models workspace uses this to enable its action and the transaction
/// repeats it immediately before mutation, so presentation and execution
/// cannot disagree about model family, polarity, or provider authority.
pub fn validate_component_model_catalog_binding(
    model: &rspice_app_state::workbench::app_state::model::Model,
    component_id: u64,
    library_name: &str,
    model_name: &str,
) -> Result<(), String> {
    let component = model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == component_id)
        .ok_or_else(|| "The selected instance no longer exists.".to_owned())?;
    let library = model
        .model_library_manager
        .get_library(library_name)
        .ok_or_else(|| format!("Model library '{library_name}' is no longer loaded."))?;
    // The card of that name, or every bin of the family it names: an instance
    // naming a binned family can run any of them, so each must suit it.
    let candidates = library.executable_cards(model_name);
    if candidates.is_empty() {
        return Err(format!(
            "Model '{model_name}' is no longer present in library '{library_name}'."
        ));
    }

    if let Some(binding) = component.library_cell.as_ref() {
        if !binding.library.eq_ignore_ascii_case(library_name) {
            return Err(format!(
                "The selected cell instance is bound to library '{}'; cross-library rebinding requires the Library Manager.",
                binding.library
            ));
        }
        let current_name = binding
            .module_name
            .as_deref()
            .unwrap_or(binding.cell.as_str());
        let current = library
            .executable_cards(current_name)
            .into_iter()
            .next()
            .ok_or_else(|| {
                format!(
                    "The selected cell's current model '{current_name}' no longer resolves in library '{library_name}'."
                )
            })?;
        if !candidates.iter().all(|candidate| {
            crate::state::model_library::models_have_compatible_device_family(current, candidate)
        }) {
            return Err(format!(
                "Model '{model_name}' is incompatible with the selected cell's current model family."
            ));
        }
        return Ok(());
    }

    for candidate in &candidates {
        crate::state::model_library::validate_component_model_compatibility(
            component.kind,
            candidate,
        )?;
    }
    let effective = model
        .model_library_manager
        .effective_plan_definition_provider(
            &model.sim_setup.model_bindings,
            crate::state::model_library::ModelConsumerScope::PrimitiveModel,
            model_name,
        )?;
    let effective = effective
        .ok_or_else(|| format!("Model '{model_name}' has no executable catalog provider."))?;
    if !effective.library.eq_ignore_ascii_case(library_name) {
        return Err(format!(
            "Model '{model_name}' executes from project-global provider '{}', not selected library '{library_name}'. Resolve the project-global provider before binding.",
            effective.library
        ));
    }
    Ok(())
}

/// `header_height` is the document bar's height, so the dock's header and
/// the bar across the document beside it are one row.
pub fn show(ui: &mut Ui, app: &mut impl WorkbenchHost, header_height: f32) {
    ui.spacing_mut().item_spacing.y = 0.0;
    header(ui, app, header_height);
    let scroll_identity = inspector_scroll_identity(app);
    let mut scroll_memory = ui
        .ctx()
        .data_mut(|data| data.get_temp::<InspectorScrollMemory>(inspector_scroll_memory_id()))
        .unwrap_or_default();
    let requested_offset = scroll_memory.begin_subject(&scroll_identity);
    // The ScrollArea widget ID must remain stable across egui's sizing and
    // paint passes. Subject-specific IDs can change after a pointer selection
    // inside the same frame, assigning two IDs to one scrollbar rectangle.
    // Preserve per-subject positions in the bounded cache above instead.
    let scroll_area = ScrollArea::vertical()
        .id_salt("workbench.inspector.scroll")
        .auto_shrink([false, false]);
    let scroll_area = if let Some(offset) = requested_offset {
        scroll_area.vertical_scroll_offset(offset)
    } else {
        scroll_area
    };
    let output = scroll_area.show(ui, |ui| {
        panel_body(ui, |ui| inspector_body(ui, app));
    });
    scroll_memory.record(scroll_identity, output.state.offset.y);
    ui.ctx().data_mut(|data| {
        data.insert_temp(inspector_scroll_memory_id(), scroll_memory);
    });
}

/// The inspected subject's sections, laid out on the panel body.
fn inspector_body(ui: &mut Ui, app: &mut impl WorkbenchHost) {
    let scope = app.inspector_scope(app.workbench().workspace);
    app.contribute(Point::Inspector(scope), ui);
}

pub fn inspector_scroll_identity(app: &impl WorkbenchHost) -> String {
    let route = app.workbench().current_route();
    if app.workbench().workspace != Workspace::Design {
        return route.to_string();
    }
    // The Setup page keeps its own place, whatever the drawing selects.
    if app.workbench().design_dock_page == DesignDockPage::Setup {
        return format!("{route}|setup");
    }

    format!(
        "{}|{}|{:?}",
        route,
        app.model().workspace.content.active_display_path(),
        app.model().schematic.session.editor.selection
    )
}

pub fn header(ui: &mut Ui, app: &mut impl WorkbenchHost, height: f32) {
    if app.workbench().workspace == Workspace::Design {
        design_pages(ui, app, height);
        return;
    }
    let t = Tokens::get(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), height),
        egui::Sense::hover(),
    );
    // The rule is the band's last row of pixels, as the document bar draws
    // its own, so the two rules are one line.
    ui.painter().hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        egui::Stroke::new(1.0, t.color.border),
    );
    let scope = app.inspector_scope(app.workbench().workspace);
    let title = app.inspector_title(scope);
    let kind = app.inspector_kind(scope);
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), &title)
    });
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_role(egui::accesskit::Role::Heading);
        node.set_label(title.as_str());
        node.set_level(2);
    });
    let size = if app.workbench().workspace == Workspace::Design {
        tokens::FS_2
    } else {
        tokens::FS_0
    };
    // The kind stands muted at the trailing edge; the title takes the rest,
    // elided where the two would meet.
    let kind_w = kind.as_deref().map_or(0.0, |kind| {
        let galley = ui.painter().layout_no_wrap(
            kind.to_owned(),
            theme::sans(tokens::FS_0, FontWeight::Regular),
            t.color.text_dim,
        );
        let width = galley.size().x;
        ui.painter().galley(
            egui::pos2(
                rect.right() - PANEL_INSET - width,
                rect.center().y - galley.size().y * 0.5,
            ),
            galley,
            t.color.text_dim,
        );
        width + PANEL_INSET
    });
    let title_font = theme::sans(size, FontWeight::SemiBold);
    let title_room = (rect.width() - 2.0 * PANEL_INSET - kind_w).max(0.0);
    ui.painter().text(
        egui::pos2(rect.left() + PANEL_INSET, rect.center().y),
        egui::Align2::LEFT_CENTER,
        rspice_ui_kit::panels::elide_text(ui, &title, &title_font, title_room),
        title_font,
        t.color.text,
    );
}

/// Design's dock header: its two pages as strip tabs, the selection's
/// inspector and the active test's setup, sharing the dock's width edge to
/// edge. The strip spans the document bar's rows beside it, so both strips'
/// tabs reach the same top and their two rules are one line.
fn design_pages(ui: &mut Ui, app: &mut impl WorkbenchHost, height: f32) {
    let pages = [DesignDockPage::Inspector, DesignDockPage::Setup];
    let tabs = [StripTab::new("Inspector"), StripTab::new("Setup")];
    let current = pages
        .iter()
        .position(|page| *page == app.workbench().design_dock_page)
        .unwrap_or(0);
    let asked = DockStrip::new("workbench.design-dock", "Design dock pages", &tabs)
        .height(height)
        .fill(true)
        .current(current, true)
        .show(ui)
        .tab;
    if let Some(page) = asked.and_then(|index| pages.get(index)) {
        app.workbench_mut().design_dock_page = *page;
    }
}

/// The significant digits a compact panel readout holds: an operating-point
/// row, a node voltage, a trace's statistics. Four, as an annotated operating
/// point reads in Spectre — the reader's own precision belongs to the result
/// tables, which have the width to spend it.
const COMPACT_SIGNIFICANT_DIGITS: usize = 4;

/// `value` in engineering notation with its unit, at the precision a compact
/// panel row reads at: `96.86 µA`, not `96.86112 µA`.
pub fn compact_readout(value: f64, unit: &str) -> String {
    rspice_results::number_format::fmt_si_significant(value, unit, COMPACT_SIGNIFICANT_DIGITS)
}
