//! The status bar's Design segments: the pointer's coordinates in the open
//! view, what is selected, what the armed tool takes next, and the canvas
//! zoom behind the percentage chip.

use std::borrow::Cow;

use crate::state::{ComponentType, DocumentationShapeKind, SchematicArrayKind, Tool};
use crate::workbench::app::actions::workspace::symbol_document::SymbolUiState;
use crate::workbench::app::dialogs::selection::commands::floating::FloatingPasteOrigin;
use crate::workbench::app::in_place_session;
use crate::workbench::app_state::{Model, PlatformState};
use crate::workbench::slots::DesignState;
use crate::workbench::state::{WorkbenchSession, Workspace};
use rspice_design::schematic::value_label::own_value;
use rspice_schematic_editor::session::EditorSession;
use rspice_schematic_editor::symbol_editor::session::{label_name, shape_kind};

pub fn schematic_cursor_summary(model: &Model, grid_x: f64, grid_y: f64) -> String {
    let grid = f64::from(model.schematic.document().grid_size.max(1));
    let sheet = model.active_drawing_sheet();
    sheet.cursor_status(grid_x * grid, grid_y * grid)
}

fn empty_schematic_cursor_summary(model: &Model) -> String {
    let unit = model.active_drawing_sheet().format.display_unit;
    format!("x — · y — {}", unit.suffix())
}

/// The coordinate segment in Design: where the pointer is in the open view's
/// own units, or the view's empty form while the pointer is off its canvas
/// (`canvas_hover`, the point the Design canvas last reported). A symbol
/// reads in millimetres, as its inspector and the sheet a placed part
/// stands on do.
pub fn design_engineering_context(canvas_hover: Option<(f64, f64)>, model: &Model) -> String {
    // A deck project's Design page has no schematic to point into.
    if model.is_netlist_first_without_schematic() {
        return String::new();
    }
    let view_type = model.workspace.content.active_view_type();
    let symbol_mm = |units: f64| {
        units.round() / rspice_schematic_editor::view::drawing_sheet::DRAWING_SHEET_UNITS_PER_MM
    };
    canvas_hover.map_or_else(
        || match view_type {
            Some(crate::state::ViewType::Schematic | crate::state::ViewType::Testbench) => {
                empty_schematic_cursor_summary(model)
            }
            Some(crate::state::ViewType::Symbol) => "x — · y — mm".to_owned(),
            _ => String::new(),
        },
        |(x, y)| match view_type {
            Some(crate::state::ViewType::Schematic | crate::state::ViewType::Testbench) => {
                schematic_cursor_summary(model, x, y)
            }
            Some(crate::state::ViewType::Symbol) => {
                format!("x {} · y {} mm", symbol_mm(x), symbol_mm(y))
            }
            _ => String::new(),
        },
    )
}

/// What the status bar's selection segment says; empty where it has nothing
/// of its own to say.
pub fn selection_summary(
    model: &Model,
    wb: &WorkbenchSession,
    platform: &PlatformState,
    symbol: &SymbolUiState,
) -> String {
    if !platform.project_lifecycle.is_open() {
        return String::new();
    }
    if wb.workspace == Workspace::Results {
        // The run segment at the bar's right states the run; saying it here
        // again would print it twice.
        return String::new();
    }
    // The Netlist page says where its caret stands in the cell before this
    // one, in place of the workspace's name, which its tab already says.
    if wb.workspace == Workspace::Netlist {
        return String::new();
    }
    // Outside Design, and on a deck project's Design page, there is no
    // schematic selection to summarize: the segment names the workspace.
    if wb.workspace != Workspace::Design || model.is_netlist_first_without_schematic() {
        return wb.workspace.label().to_owned();
    }
    match model.workspace.content.active_view_type() {
        Some(crate::state::ViewType::Symbol) => return symbol_selection_summary(symbol, model),
        Some(crate::state::ViewType::Schematic | crate::state::ViewType::Testbench) | None => {}
        // A source or document view has no drawing objects to select, as
        // the coordinate segment beside it stays empty.
        Some(_) => return String::new(),
    }
    let selection = &model.schematic.session.editor.selection;
    if let Some(id) = selection.single_component() {
        model
            .schematic
            .document()
            .components
            .iter()
            .find(|component| component.id == id)
            .map(|component| {
                // A part without a name or a value (a ground, a port) reads
                // by what it has, with no separator left hanging.
                let kind = component.kind_name();
                let name = if component.name.trim().is_empty() {
                    kind.as_ref()
                } else {
                    component.name.as_str()
                };
                let value = own_value(component);
                if value.trim().is_empty() {
                    name.to_owned()
                } else {
                    format!("{name} · {value}")
                }
            })
            .unwrap_or_else(|| "Selected object unavailable".to_owned())
    } else if selection.count() > 0 {
        items_selected(selection.count())
    } else {
        "No object selected".to_owned()
    }
}

fn items_selected(count: usize) -> String {
    format!("{count} item{} selected", if count == 1 { "" } else { "s" })
}

/// What the symbol editor has selected: one pin by its name ("PIN1"), one
/// shape by its kind ("Rectangle"), one label by its name ("Value"), or how
/// many items.
fn symbol_selection_summary(symbol: &SymbolUiState, model: &Model) -> String {
    let selection = symbol.editor.effective_selection();
    if selection.len() > 1 {
        return items_selected(selection.len());
    }
    if let Some(name) = selection.pins.first() {
        return name.clone();
    }
    if let Some(index) = selection.shapes.first() {
        return model
            .load_active_symbol_document()
            .ok()
            .and_then(|document| document.body.get(*index).map(shape_kind))
            .unwrap_or("Selected object unavailable")
            .to_owned();
    }
    selection.attributes.first().map_or_else(
        || "No object selected".to_owned(),
        |kind| label_name(*kind).to_owned(),
    )
}

/// The canvas zoom behind the percentage chip, while a drawn canvas is in
/// front in the Design workspace: a schematic, a testbench or a symbol,
/// where a symbol edited in place reads the in-place view, which frames its
/// parent sheet. A page with no canvas, or a source editor in
/// front (whose text the zoom keys size), has no chip. The Results
/// workspace never reaches here: its chip reports plot magnification.
pub fn zoom_factor(symbol: &SymbolUiState, model: &Model, wb: &WorkbenchSession) -> Option<f64> {
    if wb.active_source_editor.is_some() {
        return None;
    }
    match (wb.workspace, model.workspace.content.active_view_type()) {
        (Workspace::Design, Some(crate::state::ViewType::Symbol)) => Some(
            in_place_session(&symbol.in_place, model)
                .map_or(f64::from(symbol.editor.zoom), |session| session.zoom),
        ),
        (
            Workspace::Design,
            Some(crate::state::ViewType::Schematic | crate::state::ViewType::Testbench),
        ) => Some(model.schematic.session.editor.zoom),
        _ => None,
    }
}

/// What the zoom box asks for while its command has it armed.
const ZOOM_BOX_HINT: &str = "Drag a box to zoom to it";

/// What the armed symbol drawing tool takes next, while a symbol is the
/// document in front: "Line: click the next point, Enter to finish". An armed
/// zoom box asks for its box, on a read-only symbol too.
pub fn symbol_tool_hint(
    symbol: &SymbolUiState,
    model: &Model,
    wb: &WorkbenchSession,
) -> Option<&'static str> {
    if wb.workspace != Workspace::Design
        || model.workspace.content.active_view_type() != Some(crate::state::ViewType::Symbol)
    {
        return None;
    }
    if symbol.editor.zoom_box.armed {
        return Some(ZOOM_BOX_HINT);
    }
    (!model.active_view_read_only())
        .then(|| symbol.editor.next_step())
        .flatten()
}

/// What the armed schematic tool takes next, while a schematic or testbench
/// is the document in front: "Place resistor: click to place, R rotate, M
/// mirror, Esc to stop". The status bar shows it whenever no prompt is
/// showing, so the step stays written for as long as the tool is armed.
pub fn schematic_tool_hint(
    design: &DesignState,
    model: &Model,
    wb: &WorkbenchSession,
) -> Option<Cow<'static, str>> {
    let schematic_in_front = wb.workspace == Workspace::Design
        && matches!(
            model.workspace.content.active_view_type(),
            Some(crate::state::ViewType::Schematic | crate::state::ViewType::Testbench)
        );
    schematic_in_front
        .then(|| {
            tool_hint(
                &model.schematic.session.editor,
                design,
                model.active_view_read_only(),
            )
        })
        .flatten()
}

/// The hint for what the pointer carries or the tool armed. An armed zoom
/// box speaks first, since it takes the next drag, then a paste or a
/// duplicate floating on the pointer, since the next click places it
/// whatever the tool. A read-only view arms nothing but the probe.
fn tool_hint(
    editor: &EditorSession,
    design: &DesignState,
    read_only: bool,
) -> Option<Cow<'static, str>> {
    if editor.zoom_box.armed {
        return Some(Cow::Borrowed(ZOOM_BOX_HINT));
    }
    if let Some(floating) = &design.floating_paste {
        return Some(Cow::Borrowed(match floating.origin {
            FloatingPasteOrigin::Paste => {
                "Paste: click to place, R rotate, M mirror, Esc to cancel"
            }
            FloatingPasteOrigin::Duplicate { .. } => {
                "Duplicate: click to place, R rotate, M mirror, Esc to cancel"
            }
        }));
    }
    if read_only && editor.tool != Tool::Probe {
        return None;
    }
    Some(match editor.tool {
        Tool::Select => return None,
        Tool::MoveSelection | Tool::StretchSelection => {
            Cow::Borrowed(crate::schematic::view::move_interaction::START_FROM_THE_SELECTION)
        }
        Tool::ArraySelection => Cow::Borrowed(
            match (
                design.array_selection.kind,
                design.array_selection.canvas.anchor,
            ) {
                (SchematicArrayKind::RadialDocumentation, _) => {
                    "Create array: click the centre, Esc to cancel"
                }
                (_, None) => "Create array: click a start point, or type dx dy, Esc to cancel",
                (_, Some(_)) => {
                    "Create array: click where the next copy goes, or type dx dy, Esc to cancel"
                }
            },
        ),
        Tool::Wire if editor.wire_drawing.active => Cow::Borrowed(
            "Wire: click to add a corner, double-click or Enter to finish, Backspace undo corner",
        ),
        Tool::Wire => Cow::Borrowed("Wire: click to start, / flip corner, Esc to stop"),
        Tool::Bus if editor.bus_drawing.active => Cow::Borrowed(
            "Bus: click to add a corner, double-click or Enter to finish, Backspace undo corner",
        ),
        Tool::Bus => Cow::Borrowed("Bus: click to start, / flip corner, Esc to stop"),
        Tool::BusTap => Cow::Borrowed("Bus tap: click a bus to place the tap, Esc to stop"),
        Tool::Junction => Cow::Borrowed("Junction: click where wires cross, Esc to stop"),
        Tool::DesignNote => Cow::Owned(format!(
            "Place {}: click where it goes, Esc to cancel",
            editor.pending_design_note.as_ref().map_or_else(
                || "note".to_owned(),
                |note| in_running_text(note.kind.label())
            )
        )),
        Tool::DocumentationShape => Cow::Borrowed(shape_hint(editor)),
        Tool::Place(kind) => Cow::Owned(format!(
            "Place {}: click to place, R rotate, M mirror, Esc to stop",
            placed_name(editor, kind)
        )),
        Tool::Probe => {
            Cow::Borrowed("Probe: click a wire, a pin or a part to probe it, Esc to stop")
        }
        Tool::Label => match editor
            .pending_net_label_sequence
            .as_ref()
            .and_then(|sequence| {
                sequence
                    .next_name()
                    .map(|name| (name, sequence.kind.supply_glyph().is_some()))
            }) {
            None => {
                Cow::Borrowed("Label: click a wire, a bus or a pin to name its net, Esc to stop")
            }
            // A supply rail is a symbol a wire is drawn to afterwards.
            Some((name, true)) => {
                Cow::Owned(format!("Place {name}: click where it goes, Esc to stop"))
            }
            Some((name, false)) => Cow::Owned(format!(
                "Label {name}: click a wire, a bus or a pin, Esc to stop"
            )),
        },
        Tool::OffSheetConnector => {
            Cow::Borrowed("Off-sheet connector: click a wire, a bus or a pin, Esc to stop")
        }
        Tool::NoConnect => {
            Cow::Borrowed("No-connect: click a pin's end to mark or clear it, Esc to stop")
        }
    })
}

/// The next point the armed documentation shape takes, by how many it holds.
fn shape_hint(editor: &EditorSession) -> &'static str {
    let Some(pending) = &editor.pending_documentation_shape else {
        return "Shape: click where it starts, Esc to cancel";
    };
    let placed = editor.documentation_shape_drawing.points.len();
    match (pending.kind, placed) {
        (DocumentationShapeKind::Rectangle, 0) => {
            "Rectangle: click a corner, or drag to the opposite one, Esc to cancel"
        }
        (DocumentationShapeKind::Rectangle, _) => {
            "Rectangle: click the opposite corner, Esc to cancel"
        }
        (DocumentationShapeKind::Line, 0) => {
            "Line: click where it starts, or drag to where it ends, Esc to cancel"
        }
        (DocumentationShapeKind::Line, _) => "Line: click where it ends, Esc to cancel",
        (DocumentationShapeKind::Polygon, 0) => "Polygon: click the first corner, Esc to cancel",
        (DocumentationShapeKind::Polygon, 1 | 2) => {
            "Polygon: click the next corner, Backspace undo corner"
        }
        (DocumentationShapeKind::Polygon, _) => {
            "Polygon: click the next corner, double-click or Enter to close"
        }
        (DocumentationShapeKind::Arc, 0) => "Arc: click where it starts, Esc to cancel",
        (DocumentationShapeKind::Arc, 1) => "Arc: click a point it passes through",
        (DocumentationShapeKind::Arc, _) => "Arc: click where it ends",
    }
}

/// What an armed placement places, as the hint names it: the library cell,
/// the model card or the port name armed with it, else the kind of part by
/// the palette row it was armed from.
fn placed_name(editor: &EditorSession, kind: ComponentType) -> String {
    let armed_part = editor
        .pending_part_model
        .as_ref()
        .filter(|pending| pending.tool == Tool::Place(kind));
    let part = in_running_text(&rspice_schematic_editor::part_kind_name(
        kind,
        armed_part.and_then(|pending| pending.variant.as_deref()),
    ));
    let armed = match kind {
        ComponentType::CellInstance => editor.pending_library_cell.as_ref().map(|pending| {
            if let Some(block) = &pending.binding.builtin_nport {
                let part =
                    in_running_text(rspice_design::schematic::nport_catalog::NPORT_DISPLAY_NAME);
                return match &block.armed_file {
                    Some(file) => format!("{part} {file}"),
                    None => part,
                };
            }
            if let Some(device) = pending.binding.functional_device() {
                return device.to_owned();
            }
            // A built-in part reads by its name, as its shelf row and its
            // inspector title do, not by the subcircuit or code model it
            // binds. A compact model's name is its own, as written.
            match pending.binding.part_name() {
                Some(part) if !pending.binding.is_generated_veriloga() => in_running_text(part),
                _ => pending.binding.master_name().to_owned(),
            }
        }),
        ComponentType::Port => editor
            .pending_port_sequence
            .as_ref()
            .and_then(|sequence| sequence.names.front())
            .map(|name| format!("port {name}")),
        _ => armed_part.map(|pending| format!("{part} {}", pending.model)),
    };
    armed.unwrap_or(part)
}

/// `name` as it reads mid-sentence: a capitalised word reads in lower case
/// ("Voltage Source" becomes "voltage source"), an acronym or a single
/// letter keeps its case ("NPN BJT", "K coupling", "AND gate"), and so does
/// one before a hyphen ("S-Parameter Block" becomes "S-parameter block").
pub fn in_running_text(name: &str) -> String {
    name.split_inclusive([' ', '-'])
        .map(|word| {
            let mut characters = word.chars();
            let capitalised = characters.next().is_some_and(char::is_uppercase)
                && characters.next().is_some_and(char::is_lowercase);
            if capitalised {
                word.to_lowercase()
            } else {
                word.to_owned()
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workbench::app::dialogs::selection::commands::floating::FloatingPaste;
    use rspice_design::schematic::net_label::NetLabelKind;
    use rspice_design_model::Point;
    use rspice_schematic_editor::session::documentation_shape::PendingDocumentationShapePlacement;
    use rspice_schematic_editor::session::net_label_sequence::NetLabelSequence;

    fn hint_for(tool: Tool) -> Option<String> {
        let mut editor = EditorSession::default();
        editor.arm_tool(tool);
        tool_hint(&editor, &DesignState::default(), false).map(Cow::into_owned)
    }

    #[test]
    fn every_armed_tool_states_its_next_step() {
        let table: &[(Tool, Option<&str>)] = &[
            (Tool::Select, None),
            (
                Tool::Place(ComponentType::Resistor),
                Some("Place resistor: click to place, R rotate, M mirror, Esc to stop"),
            ),
            (
                Tool::Place(ComponentType::CoupledInductor),
                Some("Place K coupling: click to place, R rotate, M mirror, Esc to stop"),
            ),
            (
                Tool::Place(ComponentType::NpnBjt),
                Some("Place NPN BJT: click to place, R rotate, M mirror, Esc to stop"),
            ),
            (
                Tool::Place(ComponentType::VoltageSource),
                Some("Place voltage source: click to place, R rotate, M mirror, Esc to stop"),
            ),
            (
                Tool::Wire,
                Some("Wire: click to start, / flip corner, Esc to stop"),
            ),
            (
                Tool::Bus,
                Some("Bus: click to start, / flip corner, Esc to stop"),
            ),
            (
                Tool::BusTap,
                Some("Bus tap: click a bus to place the tap, Esc to stop"),
            ),
            (
                Tool::Junction,
                Some("Junction: click where wires cross, Esc to stop"),
            ),
            (
                Tool::DesignNote,
                Some("Place note: click where it goes, Esc to cancel"),
            ),
            (
                Tool::Probe,
                Some("Probe: click a wire, a pin or a part to probe it, Esc to stop"),
            ),
            (
                Tool::Label,
                Some("Label: click a wire, a bus or a pin to name its net, Esc to stop"),
            ),
            (
                Tool::OffSheetConnector,
                Some("Off-sheet connector: click a wire, a bus or a pin, Esc to stop"),
            ),
            (
                Tool::NoConnect,
                Some("No-connect: click a pin's end to mark or clear it, Esc to stop"),
            ),
            (
                Tool::MoveSelection,
                Some(crate::schematic::view::move_interaction::START_FROM_THE_SELECTION),
            ),
            (
                Tool::StretchSelection,
                Some(crate::schematic::view::move_interaction::START_FROM_THE_SELECTION),
            ),
            (
                Tool::ArraySelection,
                Some("Create array: click a start point, or type dx dy, Esc to cancel"),
            ),
        ];
        for (tool, expected) in table {
            assert_eq!(hint_for(*tool).as_deref(), *expected, "{tool:?}");
        }
    }

    /// An armed converter reads by its part, as its shelf row names it, not
    /// by the code model it binds.
    #[test]
    fn an_armed_converter_reads_by_its_part() {
        let mut host = crate::workbench::design::test_host::DesignTestHost::default();
        let descriptor =
            rspice_design::schematic::converter_catalog::converter_part("rspice.converter.adc")
                .expect("the ADC");
        rspice_app_state::workbench::app::schematic::placement::arm_cell_instance(
            &mut host.model,
            rspice_design::schematic::converter_catalog::converter_library_binding(descriptor),
        );
        assert_eq!(
            tool_hint(
                &host.model.schematic.session.editor,
                &DesignState::default(),
                false
            )
            .as_deref(),
            Some(
                "Place analog-to-digital converter: click to place, R rotate, M mirror, Esc to stop"
            )
        );
    }

    /// An S-parameter block reads by its part, with the file it is armed with
    /// where the row it was armed from names one.
    #[test]
    fn an_armed_s_parameter_block_reads_by_its_part_and_file() {
        use rspice_design::schematic::nport_catalog::{nport_file_binding, nport_library_binding};
        let mut host = crate::workbench::design::test_host::DesignTestHost::default();
        for (binding, expected) in [
            (nport_library_binding(), "Place S-parameter block: "),
            (
                nport_file_binding("bpf_2g4.s2p", 2),
                "Place S-parameter block bpf_2g4.s2p: ",
            ),
        ] {
            rspice_app_state::workbench::app::schematic::placement::arm_cell_instance(
                &mut host.model,
                binding,
            );
            let hint = tool_hint(
                &host.model.schematic.session.editor,
                &DesignState::default(),
                false,
            )
            .expect("a hint");
            assert!(hint.starts_with(expected), "{hint}");
        }
    }

    #[test]
    fn a_live_route_says_how_to_bend_and_finish_it() {
        let mut editor = EditorSession::default();
        editor.arm_tool(Tool::Wire);
        editor.wire_drawing.active = true;
        editor.wire_drawing.points.push(Point::origin());
        assert_eq!(
            tool_hint(&editor, &DesignState::default(), false).as_deref(),
            Some(
                "Wire: click to add a corner, double-click or Enter to finish, Backspace undo corner"
            )
        );
        editor.arm_tool(Tool::Bus);
        editor.bus_drawing.start(Point::origin(), None);
        assert_eq!(
            tool_hint(&editor, &DesignState::default(), false).as_deref(),
            Some(
                "Bus: click to add a corner, double-click or Enter to finish, Backspace undo corner"
            )
        );
    }

    #[test]
    fn a_shape_asks_for_each_point_in_turn() {
        let mut editor = EditorSession::default();
        editor.arm_tool(Tool::DocumentationShape);
        editor.pending_documentation_shape = Some(PendingDocumentationShapePlacement::new(
            DocumentationShapeKind::Rectangle,
            0,
            &[],
        ));
        let design = DesignState::default();
        assert_eq!(
            tool_hint(&editor, &design, false).as_deref(),
            Some("Rectangle: click a corner, or drag to the opposite one, Esc to cancel")
        );
        editor
            .documentation_shape_drawing
            .points
            .push(Point::origin());
        assert_eq!(
            tool_hint(&editor, &design, false).as_deref(),
            Some("Rectangle: click the opposite corner, Esc to cancel")
        );
    }

    #[test]
    fn an_armed_name_or_array_point_shows_in_the_hint() {
        let mut editor = EditorSession::default();
        editor.arm_tool(Tool::Label);
        editor.pending_net_label_sequence =
            Some(NetLabelSequence::repeating("VDD", NetLabelKind::Local));
        assert_eq!(
            tool_hint(&editor, &DesignState::default(), false).as_deref(),
            Some("Label VDD: click a wire, a bus or a pin, Esc to stop")
        );
        editor.pending_net_label_sequence = Some(NetLabelSequence::repeating(
            "VDD",
            NetLabelKind::supply(rspice_design::schematic::net_label::SupplyGlyph::Bar),
        ));
        assert_eq!(
            tool_hint(&editor, &DesignState::default(), false).as_deref(),
            Some("Place VDD: click where it goes, Esc to stop")
        );

        editor.arm_tool(Tool::ArraySelection);
        let mut design = DesignState::default();
        design.array_selection.canvas.anchor = Some(Point::origin());
        assert_eq!(
            tool_hint(&editor, &design, false).as_deref(),
            Some("Create array: click where the next copy goes, or type dx dy, Esc to cancel")
        );
        design.array_selection.kind = SchematicArrayKind::RadialDocumentation;
        assert_eq!(
            tool_hint(&editor, &design, false).as_deref(),
            Some("Create array: click the centre, Esc to cancel")
        );
    }

    #[test]
    fn a_floating_paste_speaks_before_the_tool() {
        let mut editor = EditorSession::default();
        editor.arm_tool(Tool::Wire);
        let mut design = DesignState::default();
        let floating = |origin| FloatingPaste {
            objects: Default::default(),
            copied: Default::default(),
            start: Point::origin(),
            grab: None,
            delta: Point::origin(),
            view_path: String::new(),
            sheet: None,
            origin,
            preview: None,
            pace: Default::default(),
            bringing: Vec::new(),
        };
        design.floating_paste = Some(floating(FloatingPasteOrigin::Paste));
        assert_eq!(
            tool_hint(&editor, &design, false).as_deref(),
            Some("Paste: click to place, R rotate, M mirror, Esc to cancel")
        );
        design.floating_paste = Some(floating(FloatingPasteOrigin::Duplicate {
            count: 1,
            kept: 0,
            unresolved_nets: false,
        }));
        assert_eq!(
            tool_hint(&editor, &design, false).as_deref(),
            Some("Duplicate: click to place, R rotate, M mirror, Esc to cancel")
        );
    }

    #[test]
    fn an_armed_zoom_box_asks_for_its_box_whatever_the_tool() {
        let mut editor = EditorSession::default();
        editor.arm_tool(Tool::Place(ComponentType::Resistor));
        editor.zoom_box.arm();
        assert_eq!(
            tool_hint(&editor, &DesignState::default(), true).as_deref(),
            Some("Drag a box to zoom to it")
        );
    }

    #[test]
    fn a_read_only_view_hints_only_the_probe() {
        let mut editor = EditorSession::default();
        editor.arm_tool(Tool::Place(ComponentType::Resistor));
        assert_eq!(tool_hint(&editor, &DesignState::default(), true), None);
        editor.arm_tool(Tool::Probe);
        assert!(tool_hint(&editor, &DesignState::default(), true).is_some());
    }
}
