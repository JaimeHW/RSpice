//! Symbol cellview navigator.
//!
//! A symbol is a design document, so its structure lives in the shared left
//! panel exactly as a schematic's hierarchy does. It is three pick lists:
//! the pins in the interface's order, the body geometry, and the labels.

use egui::{ScrollArea, Ui};
use rspice_schematic_editor::symbol_editor::session::shape_summary;
use rspice_ui_kit::arranged::Noted as _;

use crate::state::{
    Point, PortSpec, SymbolAttributeKind, SymbolDocument, SymbolEditorMetadata, SymbolPin,
    SymbolShape,
};
use crate::ui::widgets::TreeRow;
use crate::workbench::app::actions::workspace::symbol_document::{
    active_symbol_ports, apply_generated_layout, load_active_symbol_editor_metadata,
    symbol_editor_request_source,
};
use crate::workbench::design::{DesignFeature, own_command_available};
use crate::workbench::docks::navigator::empty_navigator_row;
use crate::workbench::framework::feature::Cx;
use crate::workbench::slots::DesignState;

use super::super::super::design_system::{Problem, WorkbenchIcon, section_header};

pub fn show(ui: &mut Ui, cx: &mut Cx<'_, DesignFeature>) {
    let ports = active_symbol_ports(cx.model);
    // A document that will not load says why. The navigator must not invent
    // a structure for one it cannot read.
    let document = match cx.model.load_active_symbol_document() {
        Ok(document) => document,
        Err(reason) => {
            empty_navigator_row(ui, &format!("Symbol file is corrupt: {reason}"));
            return;
        }
    };
    let metadata = match load_active_symbol_editor_metadata(cx.model, &document) {
        Ok(metadata) => metadata,
        Err(reason) => {
            empty_navigator_row(ui, &format!("Symbol layout data is corrupt: {reason}"));
            return;
        }
    };

    // No path line: the document tab names the view, and a symbol has no
    // hierarchy to ascend, so the line carried no click either.
    ScrollArea::vertical()
        .id_salt("workbench.symbol.navigator")
        .auto_shrink([false, true])
        .show(ui, |ui| {
            pins_section(ui, cx, &document, &ports);
            body_section(ui, cx.state, &document);
            labels_section(ui, cx.state, &document, &metadata);
        })
        .noted(ui.ctx());
}

/// The pins, in the order the interface declares its ports: the order a
/// placed part's terminals are written in, which the symbol does not set.
fn pins_section(
    ui: &mut Ui,
    cx: &mut Cx<'_, DesignFeature>,
    document: &SymbolDocument,
    ports: &[PortSpec],
) {
    // The interface the symbol answers to is stated here, on the list of
    // pins that would have to change, rather than in a section of its own
    // restating the inspector's pin contract.
    let interface = cx
        .model
        .symbol_interface(&cx.model.workspace.content.active_view);
    let source = cx
        .model
        .symbol_contract_source(&cx.model.workspace.content.active_view);
    let mismatched = !document.pin_summary(&interface).matches();
    let count = document.pins.len();
    section_header(
        ui,
        "Pins",
        Some(&if mismatched {
            format!("{count} · mismatch")
        } else {
            count.to_string()
        }),
    );
    if !mismatched && !ports.is_empty() && !document.pins.is_empty() {
        generated_layout(ui, cx, document, ports);
    }
    // The contract is the authority on which pins exist; reconciling against
    // it belongs beside the list it rewrites, not in a menu two surfaces
    // away. It is offered only when there is an interface to reconcile with.
    let contract_command =
        crate::workbench::design::commands::DesignCommand::SymbolUpdatePinsFromContract;
    if own_command_available(cx, contract_command) {
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            let width = (ui.available_width() - 8.0).max(1.0);
            if super::super::super::design_system::labeled_icon_button(
                ui,
                WorkbenchIcon::Refresh,
                crate::workbench::design::commands::update_pins_label(source),
                false,
                width,
            )
            .clicked()
            {
                // The command runs once the navigator has drawn, so the
                // rows list the pins it produced from the next frame,
                // which the click's own input repaints at once.
                cx.execute(contract_command.key());
            }
        });
    }
    // The other direction of the same fix: the schematic takes the pins
    // only the symbol has. Offered while the schematic lacks one.
    let schematic_command =
        crate::workbench::design::commands::DesignCommand::SymbolCreateSchematicPins;
    if own_command_available(cx, schematic_command) {
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            let width = (ui.available_width() - 8.0).max(1.0);
            if super::super::super::design_system::labeled_icon_button(
                ui,
                WorkbenchIcon::Pin,
                "Create schematic pins from symbol",
                false,
                width,
            )
            .clicked()
            {
                cx.execute(schematic_command.key());
            }
        });
    }
    ui.add_space(4.0);
    if document.pins.is_empty() && ports.is_empty() {
        // The Pin tool places the first one.
        empty_navigator_row(ui, "No pins.");
        return;
    }
    let mut select: Option<String> = None;
    for listed in listed_pins(document, ports) {
        match listed {
            ListedPin::Drawn(pin) => {
                let (meta, problem) = pin_meta(pin, document.origin, ports, source);
                let row = TreeRow::new(&pin.name)
                    .mono()
                    .indent(1)
                    .meta(&meta)
                    .problem(problem)
                    .selected(cx.state.symbol.editor.selection.pins.contains(&pin.name))
                    .show(ui);
                if row.response.clicked() {
                    select = Some(pin.name.clone());
                }
            }
            // The other half of a mismatch: a port the interface declares
            // that this symbol places no pin for. It is invisible in a list
            // of the pins that do exist, so it is listed where its pin would
            // stand.
            ListedPin::Missing(port) => {
                TreeRow::new(&port.name)
                    .mono()
                    .indent(1)
                    .meta("no pin")
                    .problem(Some(Problem::Warning))
                    .show(ui);
            }
        }
    }
    if let Some(name) = select {
        cx.state.symbol.editor.select_pin(name);
    }
}

/// A generated symbol may have been fitted to an earlier interface. Show
/// its replacement as an instance and keep the full layout off the idle path.
fn generated_layout(
    ui: &mut Ui,
    cx: &mut Cx<'_, DesignFeature>,
    document: &SymbolDocument,
    ports: &[PortSpec],
) {
    use super::super::super::design_system::labeled_icon_button;
    use rspice_design::symbol_generation::BlockSpacing;
    use rspice_schematic_editor::symbol_editor::{
        draw_document_preview, interaction::SymbolRequestSource,
    };
    use std::sync::Arc;

    let reference = &cx.model.workspace.content.active_view;
    let Some(view) = cx
        .model
        .library_manager
        .get_library(&reference.library)
        .and_then(|library| library.get_cell(&reference.cell))
        .and_then(|cell| cell.get_view(&reference.view))
        .filter(|view| rspice_design::symbol::generated::is_generated_symbol(view))
    else {
        return;
    };
    type Preview = (SymbolRequestSource, BlockSpacing, Arc<SymbolDocument>);
    let id = ui.make_persistent_id("generated-symbol-layout");
    let mut preview = ui.data(|data| data.get_temp::<Preview>(id));
    if preview
        .as_ref()
        .is_some_and(|(source, ..)| *source != symbol_editor_request_source(cx.model, cx.wb))
    {
        ui.data_mut(|data| data.remove::<Preview>(id));
        preview = None;
    }
    let open = preview.is_some();
    let caret = if open {
        WorkbenchIcon::ChevronDown
    } else {
        WorkbenchIcon::ChevronRight
    };
    let button = |ui: &mut Ui, icon, text, selected| {
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            let width = (ui.available_width() - 8.0).max(1.0);
            labeled_icon_button(ui, icon, text, selected, width)
        })
        .inner
    };
    let response = button(ui, caret, "Auto-layout symbol", open);
    let layout = |spacing| {
        let mut fitted = cx.model.spaced_symbol_document(reference, ports, spacing);
        fitted.keep_instance_lettering(document);
        Arc::new(fitted)
    };
    ui.ctx()
        .accesskit_node_builder(response.id, |node| node.set_expanded(open));
    if response.clicked() {
        if open {
            ui.data_mut(|data| data.remove::<Preview>(id));
        } else {
            let source = symbol_editor_request_source(cx.model, cx.wb);
            let spacing = BlockSpacing::from_view(view);
            let fitted = layout(spacing);
            ui.data_mut(|data| data.insert_temp(id, (source, spacing, fitted)));
        }
        ui.ctx().request_repaint();
        return;
    }
    let Some((source, mut spacing, mut fitted)) = preview else {
        return;
    };
    if matches!(fitted.body.first(), Some(SymbolShape::Rectangle { .. })) {
        let mut pitch = (spacing.pitch / 20 - 1) as usize;
        let mut padding = (spacing.padding / 10) as usize;
        let mut choice = |label: &'static str, options: &[&str], selected: &mut usize| {
            use crate::ui::widgets::{SegmentedWidth, segmented};
            ui.horizontal(|ui| {
                ui.add_space(8.0);
                ui.add_sized([64.0, 22.0], egui::Label::new(label));
                segmented(ui, label, options, selected, SegmentedWidth::Equal)
            })
            .inner
        };
        let changed = choice("Pin pitch", &["20", "40", "60"], &mut pitch);
        if choice("Padding", &["0", "10", "20"], &mut padding) || changed {
            spacing = BlockSpacing {
                pitch: 20 * (pitch as i32 + 1),
                padding: 10 * padding as i32,
            };
            fitted = layout(spacing);
            ui.data_mut(|data| data.insert_temp(id, (source, spacing, fitted.clone())));
        }
    }
    let t = crate::ui::tokens::Tokens::get(ui.ctx());
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), 150.0),
        egui::Sense::hover(),
    );
    draw_document_preview(
        ui.painter(),
        rect,
        &fitted,
        ports,
        &reference.cell,
        t.color.symbol,
    );
    if &*fitted == document && BlockSpacing::from_view(view) == spacing {
        empty_navigator_row(ui, "Layout is up to date.");
        return;
    }
    let enabled = !cx.model.schematic_edit_read_only() && !cx.application_modal_open();
    if ui
        .add_enabled_ui(enabled, |ui| {
            button(ui, WorkbenchIcon::Check, "Apply layout", false)
        })
        .inner
        .on_hover_text(
            "Fit the body and centre the pins. Connected wires follow in the same undo step.",
        )
        .clicked()
    {
        match apply_generated_layout(&mut cx.state.symbol, cx.model, spacing, &fitted) {
            Ok(()) => ui.data_mut(|data| data.remove::<Preview>(id)),
            Err(reason) => cx.wb.prompt_warning(reason),
        }
    }
}

/// One row of the pin list: a pin the symbol draws, or a port the interface
/// declares that it draws no pin for.
#[derive(Debug, PartialEq)]
enum ListedPin<'a> {
    Drawn(&'a SymbolPin),
    Missing(&'a PortSpec),
}

/// The pin list in the interface's order: each declared port's pin, or the
/// port itself where no pin is drawn for it, then the pins the interface
/// does not declare. A symbol with no interface lists its pins as drawn.
fn listed_pins<'a>(document: &'a SymbolDocument, ports: &'a [PortSpec]) -> Vec<ListedPin<'a>> {
    let drawn = |name: &str| {
        document
            .pins
            .iter()
            .find(|pin| pin.name.eq_ignore_ascii_case(name))
    };
    let declared = |pin: &SymbolPin| {
        ports
            .iter()
            .any(|port| port.name.eq_ignore_ascii_case(&pin.name))
    };
    ports
        .iter()
        .map(|port| drawn(&port.name).map_or(ListedPin::Missing(port), ListedPin::Drawn))
        .chain(
            document
                .pins
                .iter()
                .filter(|pin| !declared(pin))
                .map(ListedPin::Drawn),
        )
        .collect()
}

/// What one pin row says after its name, and whether that is a problem:
/// the direction the interface gives the pin while nothing is wrong.
/// `source` names what the interface is read from: the schematic, the
/// compiled module or the bound model.
///
/// A pin is normal when it is placed on the grid and the interface declares
/// it. With no schematic, no Verilog-A module and no generated ports there
/// is no interface for a pin to be missing from, so a hand-drawn symbol's
/// pins are not all of them orphans — which is how every one of them used to
/// read.
fn pin_meta(
    pin: &SymbolPin,
    origin: Point,
    ports: &[PortSpec],
    source: &str,
) -> (String, Option<Problem>) {
    let port = ports
        .iter()
        .find(|port| port.name.eq_ignore_ascii_case(&pin.name));
    match (pin.position.is_some(), port.is_some() || ports.is_empty()) {
        (false, _) => ("unplaced".to_owned(), Some(Problem::Warning)),
        (true, false) => (format!("not in {source}"), Some(Problem::Warning)),
        (true, true) if !pin.terminal_on_grid(origin) => {
            ("off grid".to_owned(), Some(Problem::Warning))
        }
        (true, true) => (
            port.map_or(pin.direction, |port| port.direction)
                .keyword()
                .to_owned(),
            None,
        ),
    }
}

/// The drawing's shapes. A parameter label is listed with the other labels.
fn body_section(ui: &mut Ui, design: &mut DesignState, document: &SymbolDocument) {
    let shapes = document
        .body
        .iter()
        .enumerate()
        .filter(|(_, shape)| !matches!(shape, SymbolShape::Label { .. }))
        .collect::<Vec<_>>();
    // A new symbol's empty list says so with the "0" on its header.
    section_header(ui, "Body geometry", Some(&shapes.len().to_string()));
    let mut select: Option<usize> = None;
    for (index, shape) in shapes {
        // A pick list: each row tells its shape from the next one by the
        // measure that sets it apart.
        let row = TreeRow::new(&shape_summary(shape))
            .indent(1)
            .selected(design.symbol.editor.selection.shapes.contains(&index))
            .show(ui);
        if row.response.clicked() {
            select = Some(index);
        }
    }
    if let Some(index) = select {
        design.symbol.editor.select_shape(index);
    }
}

/// Every label a placed part letters: its name, its value and its model,
/// then each parameter label by the parameter it letters. One list, one
/// noun, in the panel's own type.
fn labels_section(
    ui: &mut Ui,
    design: &mut DesignState,
    document: &SymbolDocument,
    metadata: &SymbolEditorMetadata,
) {
    section_header(ui, "Labels", None);
    for kind in SymbolAttributeKind::ALL {
        let Some(attribute) = metadata.attribute(kind) else {
            continue;
        };
        // A shown label is the normal case.
        let row = TreeRow::new(kind.name())
            .indent(1)
            .meta(if attribute.shown { "" } else { "hidden" })
            .selected(design.symbol.editor.selection.attributes.contains(&kind))
            .show(ui);
        if row.response.clicked() {
            design.symbol.editor.select_attribute(kind);
        }
    }
    let mut select = None;
    for (index, shape) in document.body.iter().enumerate() {
        let SymbolShape::Label {
            parameter, shown, ..
        } = shape
        else {
            continue;
        };
        let row = TreeRow::new(parameter)
            .indent(1)
            .meta(if *shown { "" } else { "hidden" })
            .selected(design.symbol.editor.selection.shapes.contains(&index))
            .show(ui);
        if row.response.clicked() {
            select = Some(index);
        }
    }
    if let Some(index) = select {
        design.symbol.editor.select_shape(index);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{Point, PortDirection};

    /// A pin the interface does not declare is flagged — but only when there
    /// is an interface. A hand-drawn symbol whose cell has no schematic, no
    /// Verilog-A module and no generated ports read every one of its pins as
    /// "orphaned", in warning tone, with nothing the reader could do.
    #[test]
    fn a_symbol_with_no_interface_does_not_orphan_its_own_pins() {
        let on_grid = SymbolPin::new("IN", PortDirection::In, Some(Point::new(-40, 0)));

        assert_eq!(
            pin_meta(&on_grid, Point::origin(), &[], "schematic"),
            ("in".to_owned(), None)
        );

        let declared = [PortSpec {
            name: "in".to_owned(),
            direction: PortDirection::In,
        }];
        assert_eq!(
            pin_meta(&on_grid, Point::origin(), &declared, "schematic"),
            ("in".to_owned(), None)
        );

        let other = [PortSpec {
            name: "OUT".to_owned(),
            direction: PortDirection::Out,
        }];
        assert_eq!(
            pin_meta(&on_grid, Point::origin(), &other, "schematic"),
            ("not in schematic".to_owned(), Some(Problem::Warning))
        );

        let unplaced = SymbolPin::new("IN", PortDirection::In, None);
        assert_eq!(
            pin_meta(&unplaced, Point::origin(), &[], "schematic"),
            ("unplaced".to_owned(), Some(Problem::Warning))
        );

        let off_grid = SymbolPin::new("IN", PortDirection::In, Some(Point::new(-43, 0)));
        assert_eq!(
            pin_meta(&off_grid, Point::origin(), &[], "schematic"),
            ("off grid".to_owned(), Some(Problem::Warning))
        );
        // A placed copy stands by the symbol's origin.
        assert_eq!(
            pin_meta(&on_grid, Point::new(5, 0), &[], "schematic"),
            ("off grid".to_owned(), Some(Problem::Warning))
        );
        assert_eq!(
            pin_meta(&off_grid, Point::new(7, 0), &[], "schematic"),
            ("in".to_owned(), None)
        );
    }

    /// A pin the interface does not declare is said not to be in whatever
    /// the interface is read from: a compiled module's or a bound model's
    /// symbol has no schematic for it to be missing from.
    #[test]
    fn a_stray_pin_is_named_against_the_interface_it_answers_to() {
        let pin = SymbolPin::new("EN", PortDirection::In, Some(Point::new(-40, 0)));
        let declared = [PortSpec {
            name: "OUT".to_owned(),
            direction: PortDirection::Out,
        }];
        for source in ["module", "model"] {
            assert_eq!(
                pin_meta(&pin, Point::origin(), &declared, source),
                (format!("not in {source}"), Some(Problem::Warning))
            );
        }
    }

    /// The list follows the interface's order, whatever order the symbol
    /// drew its pins in. A port the interface declares and the symbol never
    /// placed is listed where its pin would stand, since a reader who cannot
    /// see the missing port cannot see half of a mismatch; a pin the
    /// interface does not declare comes last.
    #[test]
    fn the_pin_list_follows_the_interface_and_names_a_port_with_no_pin() {
        let mut document = SymbolDocument {
            pins: vec![SymbolPin::new(
                "IN",
                PortDirection::In,
                Some(Point::new(-40, 0)),
            )],
            ..SymbolDocument::default()
        };
        let declared = [
            PortSpec {
                name: "in".to_owned(),
                direction: PortDirection::In,
            },
            PortSpec {
                name: "OUT".to_owned(),
                direction: PortDirection::Out,
            },
        ];

        let names = |document: &SymbolDocument| {
            listed_pins(document, &declared)
                .into_iter()
                .map(|listed| match listed {
                    ListedPin::Drawn(pin) => pin.name.clone(),
                    ListedPin::Missing(port) => format!("{} (no pin)", port.name),
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&document), ["IN", "OUT (no pin)"]);

        document
            .pins
            .insert(0, SymbolPin::new("out", PortDirection::Out, None));
        document
            .pins
            .push(SymbolPin::new("EN", PortDirection::In, None));
        assert_eq!(
            names(&document),
            ["IN", "out", "EN"],
            "an unplaced pin is a pin, not a missing port"
        );
        let own = listed_pins(&document, &[]);
        assert_eq!(
            own.len(),
            3,
            "a symbol with no interface lists its pins as drawn"
        );
    }

    /// The body list is a pick list: two rectangles of different sizes, or a
    /// line and a polygon, read differently, and a text row carries its words.
    #[test]
    fn a_body_row_tells_its_shape_apart_from_the_next() {
        assert_eq!(
            shape_summary(&SymbolShape::Polyline {
                points: vec![Point::origin(), Point::new(10, 0), Point::new(10, 10)],
                closed: true,
                style: Default::default(),
            }),
            "Polygon, 3 points"
        );
        assert_eq!(
            shape_summary(&SymbolShape::Rectangle {
                min: Point::origin(),
                max: Point::new(60, 40),
                style: Default::default(),
            }),
            "Rectangle 60 \u{00d7} 40"
        );
        // A drawing's box comes in as a closed outline and reads as one.
        assert_eq!(
            shape_summary(&SymbolShape::Polyline {
                points: vec![
                    Point::origin(),
                    Point::new(60, 0),
                    Point::new(60, 40),
                    Point::new(0, 40)
                ],
                closed: true,
                style: Default::default(),
            }),
            "Polygon, 4 points"
        );
        assert_eq!(
            shape_summary(&SymbolShape::Text {
                anchor: Point::new(120, -40),
                text: "VDD".to_owned(),
                size: rspice_design::symbol::SymbolTextSize::Normal,
                align: rspice_design::symbol::SymbolTextAlign::Center,
                rotation: Default::default(),
            }),
            "Text \"VDD\""
        );
    }
}
