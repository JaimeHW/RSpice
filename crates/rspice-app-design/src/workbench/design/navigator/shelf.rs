//! The Component shelf: the design panel's other tab, where a part is picked.
//!
//! A separate surface from the navigator beside it, and separated here for the
//! reason the two tabs exist at all: the navigator answers about the design in
//! front of the reader, and this answers about everything that could be added
//! to it. They share no matcher either: the navigator filters its tree by
//! substring, and the shelf ranks every placeable row with the search of
//! every list of parts ([`PartQuery`]).
//!
//! Almost nothing here takes the whole application. A shelf row arms a tool,
//! writes a pin, or credits a placement, and all three live in the model and
//! the session — so the handlers take those rather than the application that
//! holds them. The three that keep
//! the application are the pin placement, which runs the `PlacePin` command,
//! and the two that hand a row on to it.

mod hover;
mod library_parts;

use hover::{built_in_hover, cell_hover, row_hover};
pub(crate) use library_parts::copy_into_project;
pub use library_parts::{LibraryPartAction, LibraryPartRow, library_part_rows};
use library_parts::{
    LibraryParts, apply_library_part_row, library_part_drag, library_part_hover,
    library_parts_section, shelf_library_parts,
};

use std::collections::BTreeMap;

use egui::{Response, ScrollArea, Ui};
use rspice_design::schematic::converter_catalog::{
    ConverterDescriptor, converter_library_binding, converter_part,
};
use rspice_design::schematic::nport_catalog::{
    NPORT_DISPLAY_NAME, NPORT_KEYWORDS, nport_file_binding, nport_library_binding,
};
use rspice_ui_kit::arranged::Noted as _;

use super::cell_menu::CellMenu;
use crate::schematic::symbols::SymbolLibrary;
use crate::schematic::view::SchematicShelfDragPayload;
use crate::schematic::{
    ComponentCategory, ComponentPaletteEntry, PaletteRow, SupplyPaletteEntry, component_palette,
    palette_rows, supply_palette,
};
use crate::state::model_library::ModelLibraryManager;
use crate::state::part_placement::{PartPlacement, refusal_sentence};
use crate::state::{
    ComponentType, FunctionalPartDescriptor, LibraryCellInstance, LibraryCellPlacementCandidate,
    Tool, ViewType, functional_library_binding, functional_part, generated_veriloga_devices,
    generated_veriloga_library_binding, library_cell_placement_candidates,
};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::workbench::app_state::Model;
use crate::workbench::design::DesignFeature;
use crate::workbench::framework::feature::Cx;
use crate::workbench::framework::requests::FocusPlacementSearch;
use crate::workbench::slots::DesignState;
use crate::workbench::state::WorkbenchSession;
use rspice_app_state::veriloga_library::{
    BUILTIN_VERILOGA_LIBRARY, BUILTIN_VERILOGA_MODELS, builtin_veriloga_model,
};

use crate::workbench::design_system::{WorkbenchIcon, section_header as shelf_section_header};
use crate::workbench::docks::navigator::rail::{self, RailDisclosure, RailFold};
use crate::workbench::docks::navigator::{
    PanelSearchKeys, SCHEMATIC_NAV_LABEL_SIZE, SCHEMATIC_NAV_META_SIZE, SCHEMATIC_NAV_ROW_HEIGHT,
    empty_navigator_row, panel_search_keys, row_context_menu, schematic_nav_row_fitted_response,
    search_focus_requested,
};
use rspice_app_state::workbench::app::schematic::placement::arm_cell_instance;
use rspice_app_state::workbench::app_state::parts_index::{MatchRank, PartQuery, SearchTerms};

/// The family glyph a functional group's row carries.
///
/// The non-Latin marks are painted as vector geometry because the bundled
/// faces do not hold them (see [`ShelfGlyph`]).
pub(super) fn category_glyph(category: ComponentCategory) -> ShelfGlyph {
    match category {
        ComponentCategory::HierarchyConnectivity => ShelfGlyph::Icon(WorkbenchIcon::Pin),
        ComponentCategory::Passives => ShelfGlyph::Text("\u{2014}"),
        ComponentCategory::Sources => ShelfGlyph::Source,
        ComponentCategory::Semiconductors => ShelfGlyph::Text("Q"),
        ComponentCategory::AmplifiersComparators => ShelfGlyph::Amp,
        ComponentCategory::RegulatorsDrivers => ShelfGlyph::Text("U"),
        ComponentCategory::ControlledSourcesSwitches => ShelfGlyph::Text("E"),
        ComponentCategory::LogicTiming => ShelfGlyph::Gate,
        ComponentCategory::MixedSignal => ShelfGlyph::Staircase,
        ComponentCategory::BehavioralMath => ShelfGlyph::Text("B"),
        ComponentCategory::Magnetics => ShelfGlyph::Text("K"),
        ComponentCategory::LinesRf => ShelfGlyph::Text("T"),
        ComponentCategory::ProtectionElectromechanical => ShelfGlyph::Text("F"),
        ComponentCategory::ProbesMeters => ShelfGlyph::Icon(WorkbenchIcon::Probe),
    }
}

/// Passives is the one group open on first run, so a new install's shelf
/// leads with placeable rows instead of a column of folded groups. Every
/// position is the reader's own once moved: only the default behind the
/// persisted flag differs per group.
fn category_open_by_default(category: ComponentCategory) -> bool {
    category == ComponentCategory::Passives
}

/// The glyph a functional part's row carries: its group's, except in the
/// Passives, whose dash says nothing beside the letters of the parts there.
/// The potentiometer and the crystal take their reference designators, and
/// the ideal diode the letter of the diodes it stands with. A part that is a
/// Verilog-A module carries the mark of the shipped Verilog-A models.
pub(super) fn functional_shelf_glyph(descriptor: &FunctionalPartDescriptor) -> ShelfGlyph {
    if descriptor.module().is_some() {
        return ShelfGlyph::Text("VA");
    }
    match descriptor.stable_id {
        "rspice.functional.potentiometer" => ShelfGlyph::Text("RV"),
        "rspice.functional.crystal" => ShelfGlyph::Text("Y"),
        "rspice.functional.thermistor" => ShelfGlyph::Text("RT"),
        "rspice.functional.ideal_diode" => ShelfGlyph::Text("D"),
        "rspice.functional.triode" | "rspice.functional.pentode" => ShelfGlyph::Text("V"),
        _ => category_glyph(descriptor.category),
    }
}

/// The identity mark a Component-shelf row paints in its glyph column.
///
/// The rule: a placeable part's glyph is its SPICE card letter — the letter
/// its emitted element card starts with, straight from
/// [`ComponentType::spice_prefix`] — set in the mono face at the schematic
/// symbol tint, exactly the mockup's `PART_CATALOG` glyph column. Identities a
/// card letter cannot state take a mark instead: the op-amp triangle (its `E`
/// card would file it as a plain VCVS), ground and the interface pin
/// (structural objects with no card of their own), and `VA` for the shipped
/// Verilog-A models.
///
/// The bundled faces do not hold every candidate in the mockup vocabulary
/// (◯ ▷ ⊳ among them), and a character they lack rasterizes as a tofu box,
/// which is why the family marks are vector geometry rather than text.
/// `every_shelf_glyph_paints_ink_and_no_text_glyph_is_a_tofu_box` walks the
/// table and fails on any glyph the faces lack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ShelfGlyph {
    /// A mono-face string: a SPICE card letter (`R`, `Q`, `M`), a family
    /// abbreviation (`MR`, `VA`), or the Passives em dash.
    Text(&'static str),
    /// A design-system icon: ground's supply bars, the interface pin, the
    /// Models mark on library rows, a schematic cell's.
    Icon(WorkbenchIcon),
    /// The source circle — the mockup's ◯.
    Source,
    /// The amplifier triangle — the mockup's ▷ / △.
    Amp,
    /// An AND gate with its inputs and output: the Logic & timing group and
    /// its parts.
    Gate,
    /// A converter's staircase: the Mixed-signal group and its converters.
    Staircase,
    /// A supply rail's symbol, drawn from the strokes the canvas paints.
    Supply(rspice_design::schematic::net_label::SupplyGlyph),
}

impl ShelfGlyph {
    /// Paints the glyph centred in `rect`.
    ///
    /// Vector marks share the design-system icon idiom: a 24-unit design
    /// space scaled to the slot, strokes floored at one pixel.
    pub(super) fn paint(self, painter: &egui::Painter, rect: egui::Rect, color: egui::Color32) {
        let side = rect.width().min(rect.height());
        let scale = side / 24.0;
        let stroke = egui::Stroke::new((1.6 * scale).max(1.0), color);
        match self {
            Self::Text(text) => {
                painter.text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    text,
                    theme::mono(tokens::FS_1, FontWeight::Medium),
                    color,
                );
            }
            Self::Icon(icon) => icon.paint(painter, rect, color),
            Self::Source => {
                painter.circle_stroke(rect.center(), 7.5 * scale, stroke);
            }
            Self::Amp => {
                painter.add(egui::Shape::closed_line(
                    vec![
                        rect.center() + egui::vec2(-6.0 * scale, -7.0 * scale),
                        rect.center() + egui::vec2(7.0 * scale, 0.0),
                        rect.center() + egui::vec2(-6.0 * scale, 7.0 * scale),
                    ],
                    stroke,
                ));
            }
            Self::Gate => {
                // Two inputs into a flat back, a half-round front and the
                // output, over the slot the triangle fills: without its
                // leads the outline would read as the diode's letter D.
                let radius = 5.0 * scale;
                let centre = rect.center();
                let back = -3.0 * scale;
                let reach = 8.0 * scale;
                let mut points = vec![
                    centre + egui::vec2(back, radius),
                    centre + egui::vec2(back, -radius),
                ];
                points.extend((0..=12).map(|step| {
                    let angle = std::f32::consts::PI * (step as f32 / 12.0 - 0.5);
                    centre + egui::vec2(angle.cos(), angle.sin()) * radius
                }));
                painter.add(egui::Shape::closed_line(points, stroke));
                for input in [-2.5 * scale, 2.5 * scale] {
                    painter.line_segment(
                        [
                            centre + egui::vec2(-reach, input),
                            centre + egui::vec2(back, input),
                        ],
                        stroke,
                    );
                }
                painter.line_segment(
                    [
                        centre + egui::vec2(radius, 0.0),
                        centre + egui::vec2(reach, 0.0),
                    ],
                    stroke,
                );
            }
            Self::Staircase => {
                // Three equal treads rising left to right across the
                // glyph's slot.
                let step = 14.0 / 3.0 * scale;
                let start = rect.center() + egui::vec2(-7.0 * scale, 7.0 * scale);
                let mut points = vec![start];
                for tread in 0..3 {
                    let rise = start + egui::vec2(tread as f32, -(tread as f32 + 1.0)) * step;
                    points.push(rise);
                    points.push(rise + egui::vec2(step, 0.0));
                }
                painter.add(egui::Shape::line(points, stroke));
            }
            Self::Supply(glyph) => {
                let label =
                    crate::state::NetLabel::supply(0, crate::state::Point::new(0, 0), "", glyph);
                let Some(bounds) =
                    rspice_design::schematic::label_layout::supply_glyph_rect(&label)
                else {
                    return;
                };
                // The world strokes fill most of the slot's width, centred.
                let fit = 16.0 * scale / (bounds.max.x - bounds.min.x).max(1.0);
                let middle = egui::pos2(
                    (bounds.min.x + bounds.max.x) * 0.5,
                    (bounds.min.y + bounds.max.y) * 0.5,
                );
                let at = |point: rspice_design::schematic::label_layout::LayoutPoint| {
                    rect.center() + (egui::pos2(point.x, point.y) - middle) * fit
                };
                for [from, to] in rspice_design::schematic::label_layout::supply_glyph_marks(&label)
                {
                    painter.line_segment([at(from), at(to)], stroke);
                }
            }
        }
    }
}

/// The shelf's meta column for one placeable primitive: the value the placed
/// instance opens carrying, e.g. `1k`.
///
/// It comes from [`ComponentType::default_value`], the same single source
/// [`crate::state`]'s placement writes into a fresh component, and is
/// re-presented through the crate's engineering formatter the way the
/// property editor re-presents an untouched draft, so the shelf and the
/// editor spell one decade the same way. A default the formatter cannot read
/// (`V=0`) is stated as authored; a structural row with no meaningful default
/// says nothing.
///
/// The line used to open with the card letter, which is exactly what the
/// glyph column beside it paints from the same [`ComponentType::
/// spice_prefix`].
pub(super) fn primitive_shelf_meta(kind: ComponentType) -> Option<String> {
    let default = kind.default_value();
    if default.is_empty() {
        return None;
    }
    Some(
        crate::quantity::parse_engineering_value(default)
            .map(crate::quantity::format_engineering_value)
            .unwrap_or_else(|_| default.to_owned()),
    )
}

/// The glyph for one placeable primitive.
///
/// Card letters come from [`ComponentType::spice_prefix`], so this column can
/// never drift from the designator the meta column states and the netlist
/// emits. The exceptions are the identities a card letter cannot carry — see
/// [`ShelfGlyph`] for the rule.
pub(super) fn primitive_shelf_glyph(kind: ComponentType) -> ShelfGlyph {
    match kind {
        ComponentType::Ground => ShelfGlyph::Icon(WorkbenchIcon::Supply),
        ComponentType::Port => ShelfGlyph::Icon(WorkbenchIcon::Pin),
        ComponentType::OpAmp => ShelfGlyph::Amp,
        kind => ShelfGlyph::Text(kind.spice_prefix()),
    }
}
/// Draw a list of `count` rows of one height, painting only the rows in
/// view, and return what a row's click asked for.
///
/// A row is drawn by `row`, which hands back the row's response and its
/// request. The first and last rows are always drawn, and so are the rows
/// on either side of the one the keyboard is on, so the rail's Home, End and
/// arrows reach past the view. Every row keeps one id wherever the view is,
/// and so does everything drawn after the list.
pub(super) fn virtual_rows<R>(
    ui: &mut Ui,
    salt: &str,
    count: usize,
    mut row: impl FnMut(&mut Ui, usize) -> (Response, Option<R>),
) -> Option<R> {
    if count == 0 {
        return None;
    }
    let id = ui.make_persistent_id(salt);
    let focus = ui.memory(|memory| memory.focused());
    let held = ui
        .data(|data| data.get_temp::<(usize, egui::Id)>(id))
        .filter(|(index, row_id)| *index < count && Some(*row_id) == focus)
        .map(|(index, _)| index);
    let mut requested = None;
    let mut focused = None;
    ui.scope_builder(egui::UiBuilder::new().id(id), |ui| {
        let mut draw = |ui: &mut Ui, index: usize| {
            let (response, request) = ui
                .scope_builder(egui::UiBuilder::new().id(id.with(index)), |ui| {
                    row(ui, index)
                })
                .inner;
            if response.has_focus() {
                focused = Some((index, response.id));
            }
            if request.is_some() {
                requested = request;
            }
        };
        let top = ui.cursor().top();
        draw(ui, 0);
        let step = (ui.cursor().top() - top).max(1.0);
        let clip = ui.clip_rect();
        let row_at = |y: f32| ((y - top) / step).floor().max(0.0) as usize;
        let mut drawn = (row_at(clip.top()).saturating_sub(1)
            ..(row_at(clip.bottom()) + 2).min(count))
            .collect::<Vec<_>>();
        if let Some(index) = held {
            drawn.extend([index.saturating_sub(1), index, index + 1]);
        }
        drawn.push(count - 1);
        drawn.retain(|index| (1..count).contains(index));
        drawn.sort_unstable();
        drawn.dedup();
        let mut next = 1;
        for index in drawn {
            if index > next {
                ui.add_space((index - next) as f32 * step);
            }
            draw(ui, index);
            next = index + 1;
        }
    });
    ui.data_mut(|data| match focused {
        Some(focused) => {
            data.insert_temp(id, focused);
        }
        None => data.remove::<(usize, egui::Id)>(id),
    });
    requested
}

/// A library `part`'s row at `level`, its meta given way as
/// [`LibraryPartRow::meta_in`] says.
fn library_part_nav_row(ui: &mut Ui, part: &LibraryPartRow, level: usize) -> Response {
    let fit = |ui: &Ui, font: &egui::FontId, room: f32| {
        part.meta_in(ui, font, room).unwrap_or_else(|| {
            crate::workbench::design_system::elide_text(ui, &part.meta, font, room)
        })
    };
    schematic_nav_row_fitted_response(
        ui,
        WorkbenchIcon::Models,
        &part.part_id,
        &part.meta,
        &fit,
        level,
    )
}

pub(super) fn component_shelf(ui: &mut Ui, cx: &mut Cx<'_, DesignFeature>) {
    observe_placements(ui, cx.model);
    let keys = shelf_search(ui, cx.state, cx.wb);
    let symbols = cx.handles.symbols;
    rail::open(ui.ctx());
    let query = PartQuery::new(&cx.state.placement_query);
    rspice_app_workbench::workbench::app::parts_table::keep_library_folders_read(
        ui.ctx(),
        cx.model,
        "workbench.design.component_shelf",
    );
    let parts = shelf_library_parts(ui.ctx(), cx.model, &cx.state.placement_query);
    let library_parts = parts.rows();
    let cells = cell_candidates(cx.model);
    if !query.is_empty() {
        let answers = answers(cx.model, &query, &parts, &cells);
        let hits = answers.in_rank_order(&parts);
        let clicked = ScrollArea::vertical()
            .id_salt("workbench.design.component_shelf")
            .auto_shrink([false, true])
            .show(ui, |ui| {
                let clicked = shelf_results(ui, cx.model, cx.wb, &hits, symbols);
                let _unmoved = rail::traverse(ui, keys.rows);
                clicked
            })
            .noted(ui.ctx())
            .inner;
        // Enter in the field places the best answer, as a click on it would.
        let submitted = keys
            .submitted
            .then(|| hits.iter().find(|hit| hit.refusal.is_none()))
            .flatten()
            .map(|hit| hit.arm.clone());
        if let Some(arm) = clicked.or(submitted) {
            apply_shelf_arm(cx, arm, ui.ctx());
        }
        return;
    }
    let mut band = None;
    let mut catalog = None;
    let mut stimulus = None;
    let mut generated = None;
    let mut cell = None;
    let mut requested_part = None;
    let mut files = None;
    ScrollArea::vertical()
        .id_salt("workbench.design.component_shelf")
        .auto_shrink([false, true])
        .show(ui, |ui| {
            let pinned = pinned_band(ui, cx.model, cx.wb, cx.commands, &parts, &cells, symbols);
            band = recent_band(ui, cx.model, cx.wb, &parts, &cells, symbols).or(pinned);
            catalog = component_catalog(ui, cx.model, symbols);
            stimulus = stimulus_library_section(ui, cx.model);
            generated = generated_veriloga_catalog(ui, cx.model);
            requested_part = library_parts_section(ui, cx.model, "Library parts", library_parts);
            files = touchstone_section(ui, cx.model);
            let in_folders =
                library_parts_section(ui, cx.model, "Library folders", parts.folder_rows());
            requested_part = requested_part.take().or(in_folders);
            cell = project_library(ui, cx.model, cx.wb, &cells, symbols);
            // Every fold position on the shelf is persisted under its own
            // group row, so the traversal moves all of them itself and has
            // nothing to hand back. Bound rather than discarded, so a row
            // added later that folds a navigator-tree node is caught here
            // instead of quietly answering no key.
            let _unmoved = rail::traverse(ui, keys.rows);
            debug_assert!(
                _unmoved.is_none(),
                "the shelf keeps every fold position under its own row"
            );
        })
        .noted(ui.ctx());
    if let Some(arm) = band.or(catalog).or(files) {
        apply_shelf_arm(cx, arm, ui.ctx());
    } else if let Some(name) = stimulus {
        arm_stimulus_definition(cx.model, cx.wb, &name, ui.ctx());
    } else if let Some(binding) = generated {
        arm_cell(cx.model, cx.wb, binding, ui.ctx());
    } else if let Some(binding) = cell {
        arm_cell(cx.model, cx.wb, binding, ui.ctx());
    } else if let Some(row) = requested_part {
        apply_library_part_row(cx.model, cx.wb, row, ui.ctx());
    }
}

fn shelf_search(
    ui: &mut Ui,
    design: &mut DesignState,
    wb: &mut WorkbenchSession,
) -> PanelSearchKeys {
    let mut focus = search_focus_requested::<FocusPlacementSearch>(ui, &mut wb.outbox);
    panel_search_keys(
        ui,
        &mut design.placement_query,
        "workbench.design.component_shelf.search",
        "Place component or cell…",
        &mut focus,
    )
}

/// The Pinned band a profile that has never pinned anything sees.
///
/// It is a shipped default and nothing more: the first pin or unpin
/// materializes this list into the reader's own set, after which the shipped
/// list never merges back in. Emptying the set leaves the band absent rather
/// than restoring these three.
const DEFAULT_PINNED: [ComponentType; 3] = [
    ComponentType::Resistor,
    ComponentType::Capacitor,
    ComponentType::Ground,
];

/// Recent rows painted at once.
///
/// Six is the working set of one placement session — two or three passives, a
/// source, ground, and the active device under study — and at the 24 px row
/// contract it costs 144 px, which keeps the Pinned and Recent bands together
/// under a quarter of a full-height dock and leaves the catalog's first band
/// on screen without scrolling. A longer history is not more useful here: the
/// catalog underneath is already searchable.
pub const RECENT_SHOWN: usize = 6;

/// Recent entries kept.
///
/// More than are painted, because a pinned entry is filtered out of the band
/// rather than dropped from the history: unpinning must restore a full band,
/// not a short one.
pub const RECENT_STORED: usize = 16;

/// Field separator inside one stored shelf-entry key.
///
/// ASCII unit separator: the same mark the model index uses inside a
/// section-scoped part key, and one no library, cell, view, or model name may
/// carry — so a key round-trips whatever the names hold.
const SHELF_ENTRY_FIELD: char = '\u{1f}';

/// One placeable identity the Component shelf can pin, or list as recently
/// placed.
///
/// The variants are the shelf's row families. Each is stored as an opaque
/// stable key ([`ShelfEntry::storage_key`]) rather than as a resolved row, so
/// a personal pin outlives the session, the project, and — for a part whose
/// library is currently detached — this build's ability to draw it at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShelfEntry {
    Primitive(ComponentType),
    /// A palette row that places a primitive with a symbol skin and model,
    /// by its label.
    Variant(String),
    /// A model-library part, by the library holding it and the id the
    /// unified index publishes: two libraries may hold parts of one name.
    /// A card armed from elsewhere names no library, as the placed
    /// instance names the card alone.
    LibraryPart {
        library: String,
        part: String,
    },
    /// A functional part, by its catalog stable id.
    Functional(String),
    /// A multi-bit converter, by its catalog stable id.
    Converter(String),
    /// The S-parameter block, which names no file until it is given one.
    NPort,
    /// An S-parameter block of one of the project's Touchstone files, by the
    /// name the project keeps the file by.
    TouchstoneFile(String),
    /// A build-time generated Verilog-A model, by its model name.
    GeneratedVerilogA(String),
    /// A project-library cell view.
    Cell {
        library: String,
        cell: String,
        view: String,
    },
    /// A supply rail, by its net name.
    Supply(String),
}

impl ShelfEntry {
    /// The shelf identity of one bound library-cell instance.
    ///
    /// The executable bindings are checked first: a functional, converter or
    /// generated Verilog-A placement also carries a library/cell pair, but that pair
    /// names a synthesized master, not a row a reader can find again.
    fn from_binding(binding: &LibraryCellInstance) -> Self {
        if let Some(device) = binding.functional_device() {
            return Self::LibraryPart {
                library: String::new(),
                part: device.to_owned(),
            };
        }
        if let Some(functional) = binding.builtin_functional.as_ref() {
            return Self::Functional(functional.stable_id.clone());
        }
        if let Some(converter) = binding.builtin_converter.as_ref() {
            return Self::Converter(converter.stable_id.clone());
        }
        if let Some(nport) = binding.builtin_nport.as_ref() {
            return match nport
                .armed_file
                .as_deref()
                .and_then(|file| file.rsplit_once('.'))
            {
                Some((name, _)) => Self::TouchstoneFile(name.to_owned()),
                None => Self::NPort,
            };
        }
        if let Some(veriloga) = binding.generated_veriloga.as_ref() {
            return Self::GeneratedVerilogA(veriloga.model_name.clone());
        }
        Self::Cell {
            library: binding.library.clone(),
            cell: binding.cell.clone(),
            view: binding.view.clone(),
        }
    }

    /// The durable key this entry is stored under.
    ///
    /// A primitive is spelled with its own serde name — the same spelling
    /// every saved project already uses for that type — so the pin set and
    /// the document agree on one vocabulary.
    pub fn storage_key(&self) -> String {
        match self {
            Self::Primitive(kind) => {
                let name = match serde_json::to_value(kind) {
                    Ok(serde_json::Value::String(name)) => name,
                    _ => return String::new(),
                };
                format!("primitive{SHELF_ENTRY_FIELD}{name}")
            }
            Self::Variant(label) => format!("variant{SHELF_ENTRY_FIELD}{label}"),
            Self::LibraryPart { library, part } => {
                format!("part{SHELF_ENTRY_FIELD}{library}{SHELF_ENTRY_FIELD}{part}")
            }
            Self::Functional(id) => format!("functional{SHELF_ENTRY_FIELD}{id}"),
            Self::Converter(id) => format!("converter{SHELF_ENTRY_FIELD}{id}"),
            Self::NPort => "s-parameter-block".to_owned(),
            Self::TouchstoneFile(name) => format!("touchstone{SHELF_ENTRY_FIELD}{name}"),
            Self::GeneratedVerilogA(model) => format!("veriloga{SHELF_ENTRY_FIELD}{model}"),
            Self::Supply(name) => format!("supply{SHELF_ENTRY_FIELD}{name}"),
            Self::Cell {
                library,
                cell,
                view,
            } => format!(
                "cell{SHELF_ENTRY_FIELD}{library}{SHELF_ENTRY_FIELD}{cell}{SHELF_ENTRY_FIELD}{view}"
            ),
        }
    }

    /// The entry one stored key names, or `None` when this build does not
    /// understand the key. The stored list keeps it either way.
    pub fn from_storage_key(key: &str) -> Option<Self> {
        let mut fields = key.split(SHELF_ENTRY_FIELD);
        let entry = match fields.next()? {
            "primitive" => Self::Primitive(
                serde_json::from_value(serde_json::Value::String(fields.next()?.to_owned()))
                    .ok()?,
            ),
            "variant" => Self::Variant(fields.next()?.to_owned()),
            "part" => Self::LibraryPart {
                library: fields.next()?.to_owned(),
                part: fields.next()?.to_owned(),
            },
            "functional" => Self::Functional(fields.next()?.to_owned()),
            "converter" => Self::Converter(fields.next()?.to_owned()),
            "s-parameter-block" => Self::NPort,
            "touchstone" => Self::TouchstoneFile(fields.next()?.to_owned()),
            "veriloga" => Self::GeneratedVerilogA(fields.next()?.to_owned()),
            "supply" => Self::Supply(fields.next()?.to_owned()),
            "cell" => Self::Cell {
                library: fields.next()?.to_owned(),
                cell: fields.next()?.to_owned(),
                view: fields.next()?.to_owned(),
            },
            _ => return None,
        };
        fields.next().is_none().then_some(entry)
    }
}

/// The pin set's stored keys, with the shipped default standing in for a
/// profile that has never pinned anything.
pub fn pinned_keys(model: &Model) -> Vec<String> {
    model
        .preferences
        .component_shelf()
        .pinned
        .unwrap_or_else(|| {
            DEFAULT_PINNED
                .iter()
                .copied()
                .map(|kind| ShelfEntry::Primitive(kind).storage_key())
                .collect()
        })
}

pub fn is_pinned(model: &Model, entry: &ShelfEntry) -> bool {
    let key = entry.storage_key();
    pinned_keys(model).contains(&key)
}

/// Pin an unpinned entry, or unpin a pinned one.
///
/// A pin is appended rather than inserted at the front: the band is a rail the
/// reader builds, and one that reordered itself on every pin would defeat the
/// muscle memory that is the whole reason to have it. The first call also
/// materializes the shipped default into the reader's own set, which is what
/// makes that default stop applying.
pub fn toggle_pin(model: &mut Model, entry: &ShelfEntry) {
    let key = entry.storage_key();
    let mut keys = pinned_keys(model);
    if let Some(at) = keys.iter().position(|held| *held == key) {
        keys.remove(at);
    } else {
        keys.push(key);
    }
    let mut shelf = model.preferences.component_shelf();
    shelf.pinned = Some(keys);
    model.preferences.set_component_shelf(shelf);
}

/// Record one placement at the front of the history, deduplicated.
pub fn record_placement(model: &mut Model, entry: &ShelfEntry) {
    let key = entry.storage_key();
    let mut shelf = model.preferences.component_shelf();
    shelf.recent.retain(|held| *held != key);
    shelf.recent.insert(0, key);
    shelf.recent.truncate(RECENT_STORED);
    model.preferences.set_component_shelf(shelf);
}

/// What the shelf last offered the canvas, and how much of the design was
/// standing when it looked.
///
/// The shelf hands the canvas an identity — an armed tool or a live drag — and
/// the canvas commits the placement somewhere the shelf does not see. Watching
/// the design grow while one identity is on offer is what connects the two.
#[derive(Clone)]
struct ShelfPlacementWatch {
    /// The design these counts belong to. A different one is adopted in
    /// silence: its objects were placed before this shelf ever looked.
    authority: (u64, u64, String),
    components: usize,
    /// What the shelf had on offer when it last looked.
    offered: Option<ShelfEntry>,
    /// Whether that offer has been used up — by the placement it explained, or
    /// by outliving the frame it was live in. See [`observe_placements`].
    spent: bool,
}

/// The identity the schematic currently has armed, as a shelf row names it.
fn armed_shelf_entry(model: &Model) -> Option<ShelfEntry> {
    if let Some(entry) = armed_supply(model) {
        return Some(ShelfEntry::Supply(entry.name.to_owned()));
    }
    let Tool::Place(kind) = model.schematic.session.editor.tool else {
        return None;
    };
    if kind == ComponentType::CellInstance {
        return model
            .schematic
            .session
            .editor
            .pending_library_cell
            .as_ref()
            .map(|pending| &pending.binding)
            .map(ShelfEntry::from_binding);
    }
    // A native device armed from the model library carries that part's card,
    // and the card name is the part's own id in the unified index — so the
    // history names the part the reader picked, not its device family.
    if let Some(armed) = model.schematic.session.editor.pending_part_model.as_ref()
        && armed.tool == Tool::Place(kind)
    {
        if let Some(entry) = variant_entry(kind, armed.variant.as_deref(), &armed.model) {
            return Some(ShelfEntry::Variant(entry.label.to_owned()));
        }
        return Some(ShelfEntry::LibraryPart {
            library: String::new(),
            part: armed.model.clone(),
        });
    }
    // A stimulus definition is armed on the same tool as its family's
    // primitive, and it is not one: crediting the primitive would fill the
    // recent band with a source the reader never picked, and a key of its own
    // would name a definition that is project state rather than something this
    // build can offer. The Stimulus library section lists it either way.
    if model.schematic.session.editor.pending_stimulus.is_some() {
        return None;
    }
    Some(ShelfEntry::Primitive(kind))
}

/// The identity of a shelf row being dragged over the canvas right now.
fn dragged_shelf_entry(ctx: &egui::Context) -> Option<ShelfEntry> {
    let payload = egui::DragAndDrop::payload::<SchematicShelfDragPayload>(ctx)?;
    match payload.part_placed() {
        SchematicShelfDragPayload::Primitive(kind) => Some(ShelfEntry::Primitive(*kind)),
        SchematicShelfDragPayload::LibraryCell(binding) => Some(ShelfEntry::from_binding(binding)),
        SchematicShelfDragPayload::NativeDevice {
            kind,
            variant,
            model,
            library,
        } => Some(variant_entry(*kind, variant.as_deref(), model).map_or_else(
            || ShelfEntry::LibraryPart {
                library: library.clone().unwrap_or_default(),
                part: model.clone(),
            },
            |entry| ShelfEntry::Variant(entry.label.to_owned()),
        )),
        SchematicShelfDragPayload::Supply { name, .. } => {
            Some(ShelfEntry::Supply((*name).to_owned()))
        }
        // Not a pinnable identity — see [`armed_shelf_entry`].
        SchematicShelfDragPayload::Stimulus(_) | SchematicShelfDragPayload::FolderPart { .. } => {
            None
        }
    }
}

/// Credit the shelf identity on offer when the design grows.
///
/// Both placement routes end here: click-to-arm holds the tool across the
/// canvas click, and a drag holds the payload across every frame up to the
/// drop. Nothing the shelf did not offer is credited, so a paste, an import,
/// or a script never writes the reader's placement history.
///
/// An offer that has gone away is honoured for exactly one more frame and for
/// exactly one placement, because the act that ends the offer is the same act
/// that grows the design: the drop consumes the drag payload, the canvas click
/// retires the place tool, and the shelf sees the new object only afterwards.
/// Beyond that one frame the offer is spent — which is what keeps a paste made
/// a minute later from being read as another placement of the last part.
///
/// This runs while the Component shelf is on screen. A placement made with the
/// Navigator tab in front is credited on the reader's next visit, in the order
/// the design grew.
fn observe_placements(ui: &Ui, model: &mut Model) {
    let id = egui::Id::new("workbench.design.component-shelf.placements");
    let authority = (
        model.design_execution_epoch,
        model.active_schematic_epoch,
        model.workspace.content.active_view.display_path(),
    );
    // A supply rail is a net label, so labels count as placements beside
    // components.
    let document = model.schematic.document();
    let components = document.components.len() + document.net_labels.len();
    let live = armed_shelf_entry(model).or_else(|| dragged_shelf_entry(ui.ctx()));
    // A watch belonging to another design is no watch at all: its objects were
    // placed before this shelf ever looked at them.
    let watched = ui
        .data(|data| data.get_temp::<ShelfPlacementWatch>(id))
        .filter(|watched| watched.authority == authority);
    let (offered, mut spent) = match (live, watched.as_ref()) {
        // A live offer stands on its own and is good for as many placements as
        // the reader makes while it lasts.
        (Some(entry), _) => (Some(entry), false),
        (None, Some(watched)) if !watched.spent => (watched.offered.clone(), true),
        (None, _) => (None, true),
    };
    if let Some(watched) = watched.as_ref()
        && components > watched.components
        && let Some(entry) = offered.as_ref()
    {
        record_placement(model, entry);
        spent = true;
    }
    ui.data_mut(|data| {
        data.insert_temp(
            id,
            ShelfPlacementWatch {
                authority,
                components,
                offered,
                spent,
            },
        );
    });
}

/// One pinned or recent entry, resolved against what this build and this
/// project can offer right now.
struct ShelfEntryRow {
    entry: ShelfEntry,
    glyph: ShelfGlyph,
    label: String,
    meta: Option<String>,
    selected: bool,
    arm: ShelfArm,
}

/// What clicking a resolved pinned or recent row does.
#[derive(Clone)]
pub enum ShelfArm {
    Primitive(ComponentType),
    Variant(&'static ComponentPaletteEntry),
    Cell(Box<LibraryCellInstance>),
    Part(Box<LibraryPartRow>),
    /// A project stimulus definition, by name.
    Stimulus(String),
    Supply(&'static SupplyPaletteEntry),
}

/// Resolve one stored entry into the row the band would paint.
///
/// `None` means the entry names nothing this session can place — a detached
/// library, a part no loaded library holds, a code model this build does not carry. The
/// stored key is untouched: the band simply does not paint a door that leads
/// nowhere. A caller whose entries are never parts of a library gives no
/// `library_parts`.
fn resolve_shelf_entry(
    model: &Model,
    library_parts: Option<&LibraryParts>,
    cells: &[CellCandidate],
    entry: &ShelfEntry,
) -> Option<ShelfEntryRow> {
    let placing_cell =
        model.schematic.session.editor.tool == Tool::Place(ComponentType::CellInstance);
    let pending = model
        .schematic
        .session
        .editor
        .pending_library_cell
        .as_ref()
        .map(|pending| &pending.binding);
    match entry {
        ShelfEntry::Primitive(kind) => Some(ShelfEntryRow {
            entry: entry.clone(),
            glyph: primitive_shelf_glyph(*kind),
            label: primitive_label(*kind).to_owned(),
            meta: primitive_shelf_meta(*kind),
            selected: primitive_armed(model, *kind),
            arm: ShelfArm::Primitive(*kind),
        }),
        ShelfEntry::Variant(label) => {
            let row = component_palette()
                .iter()
                .flat_map(|section| section.entries.iter())
                .find(|row| row.variant.is_some() && row.label == label)?;
            Some(ShelfEntryRow {
                entry: entry.clone(),
                glyph: primitive_shelf_glyph(row.kind),
                label: row.label.to_owned(),
                meta: variant_meta(row),
                selected: variant_armed(model, row),
                arm: ShelfArm::Variant(row),
            })
        }
        ShelfEntry::LibraryPart { library, part } => {
            let row = library_parts?.pinnable().find(|row| {
                row.part_id == *part && (library.is_empty() || row.library == *library)
            })?;
            // A refused part has no placement to offer, so it is absent here
            // rather than pinned as a permanently disabled row.
            if matches!(row.action, LibraryPartAction::Refused(_)) {
                return None;
            }
            Some(ShelfEntryRow {
                entry: entry.clone(),
                glyph: ShelfGlyph::Icon(WorkbenchIcon::Models),
                label: row.part_id.clone(),
                meta: Some(row.meta.clone()),
                selected: false,
                arm: ShelfArm::Part(Box::new(row.clone())),
            })
        }
        ShelfEntry::Functional(id) => {
            let descriptor = functional_part(id)?;
            Some(ShelfEntryRow {
                entry: entry.clone(),
                glyph: functional_shelf_glyph(descriptor),
                label: descriptor.display_name.to_owned(),
                meta: None,
                selected: placing_cell && functional_armed(pending, descriptor),
                arm: ShelfArm::Cell(Box::new(functional_library_binding(descriptor))),
            })
        }
        ShelfEntry::Converter(id) => {
            let descriptor = converter_part(id)?;
            Some(ShelfEntryRow {
                entry: entry.clone(),
                glyph: ShelfGlyph::Staircase,
                label: descriptor.display_name.to_owned(),
                meta: None,
                selected: placing_cell && converter_armed(pending, descriptor),
                arm: ShelfArm::Cell(Box::new(converter_library_binding(descriptor))),
            })
        }
        ShelfEntry::NPort => Some(ShelfEntryRow {
            entry: entry.clone(),
            glyph: ShelfGlyph::Text("S"),
            label: NPORT_DISPLAY_NAME.to_owned(),
            meta: None,
            selected: placing_cell && nport_armed(pending, None),
            arm: ShelfArm::Cell(Box::new(nport_library_binding())),
        }),
        ShelfEntry::TouchstoneFile(name) => {
            let library = model.model_library_manager.get_library(name)?;
            let file = library.touchstone_name()?;
            let facts = library.touchstone()?;
            Some(ShelfEntryRow {
                entry: entry.clone(),
                glyph: ShelfGlyph::Icon(WorkbenchIcon::Models),
                label: name.clone(),
                meta: Some(format!("{}-port \u{b7} {} data", facts.ports, facts.kind)),
                selected: placing_cell && nport_armed(pending, Some(&file)),
                arm: ShelfArm::Cell(Box::new(nport_file_binding(&file, facts.ports))),
            })
        }
        ShelfEntry::GeneratedVerilogA(model) => {
            let descriptor = generated_veriloga_devices()
                .iter()
                .find(|descriptor| descriptor.model_name == *model)?;
            let binding = generated_veriloga_library_binding(descriptor).ok()?;
            Some(ShelfEntryRow {
                entry: entry.clone(),
                glyph: ShelfGlyph::Text("VA"),
                label: builtin_label(descriptor.model_name).to_owned(),
                meta: Some(builtin_meta(
                    descriptor.terminals.len(),
                    descriptor.model_name,
                    descriptor.module_name,
                )),
                selected: placing_cell
                    && pending
                        .and_then(|binding| binding.generated_veriloga.as_ref())
                        .is_some_and(|binding| binding.model_name == *model),
                arm: ShelfArm::Cell(Box::new(binding)),
            })
        }
        ShelfEntry::Cell {
            library,
            cell,
            view,
        } => {
            let candidate = cells.iter().find(|candidate| {
                candidate.library == *library && candidate.cell == *cell && candidate.view == *view
            })?;
            if !candidate.ready {
                return None;
            }
            Some(ShelfEntryRow {
                entry: entry.clone(),
                glyph: cell_shelf_glyph(candidate),
                label: candidate.cell.clone(),
                meta: Some(cell_shelf_meta(candidate)),
                selected: placing_cell
                    && pending.is_some_and(|binding| binding == &candidate.binding),
                arm: ShelfArm::Cell(Box::new(candidate.binding.clone())),
            })
        }
        ShelfEntry::Supply(name) => {
            let supply = supply_palette().iter().find(|supply| supply.name == name)?;
            Some(ShelfEntryRow {
                entry: entry.clone(),
                glyph: supply_shelf_glyph(supply),
                label: supply.name.to_owned(),
                meta: None,
                selected: armed_supply(model) == Some(supply),
                arm: ShelfArm::Supply(supply),
            })
        }
    }
}

/// The Pinned band: the reader's own rail of parts, above the catalog.
///
/// Absent — header and all — when nothing in the set resolves, which is what
/// unpinning the last entry leaves behind. An empty band with a heading would
/// claim the reader still holds a set they just emptied.
fn pinned_band(
    ui: &mut Ui,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    commands: &crate::workbench::framework::command_registry::Registry,
    library_parts: &LibraryParts,
    cells: &[CellCandidate],
    symbols: Option<&SymbolLibrary>,
) -> Option<ShelfArm> {
    let rows = pinned_keys(model)
        .iter()
        .filter_map(|key| ShelfEntry::from_storage_key(key))
        .filter_map(|entry| resolve_shelf_entry(model, Some(library_parts), cells, &entry))
        .collect::<Vec<_>>();
    if rows.is_empty() {
        return None;
    }
    let shortcut = model.preferences.shortcuts().resolved_label(
        commands,
        crate::workbench::design::commands::DesignCommand::PlaceInstance.key(),
        crate::workbench::app_state::runtime_command_platform(ui.ctx()),
        ui.ctx().os(),
    );
    shelf_section_header(
        ui,
        "Pinned",
        (!shortcut.is_empty()).then_some(shortcut.as_str()),
    );
    shelf_entry_rows(ui, model, wb, &rows, symbols)
}

/// The Recent band: what this reader last put on a sheet, newest first.
///
/// A pinned entry is filtered out rather than listed twice — it is already one
/// band above, and six rows are too few to spend on a part the reader has
/// already given a permanent seat.
fn recent_band(
    ui: &mut Ui,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    library_parts: &LibraryParts,
    cells: &[CellCandidate],
    symbols: Option<&SymbolLibrary>,
) -> Option<ShelfArm> {
    let pinned = pinned_keys(model);
    let rows = model
        .preferences
        .component_shelf()
        .recent
        .iter()
        .filter(|key| !pinned.contains(key))
        .filter_map(|key| ShelfEntry::from_storage_key(key))
        .filter_map(|entry| resolve_shelf_entry(model, Some(library_parts), cells, &entry))
        .take(RECENT_SHOWN)
        .collect::<Vec<_>>();
    if rows.is_empty() {
        return None;
    }
    shelf_section_header(ui, "Recent", Some(&rows.len().to_string()));
    shelf_entry_rows(ui, model, wb, &rows, symbols)
}

/// Paint one band's resolved rows on the shelf's own row contract.
fn shelf_entry_rows(
    ui: &mut Ui,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    rows: &[ShelfEntryRow],
    symbols: Option<&SymbolLibrary>,
) -> Option<ShelfArm> {
    let mut armed = None;
    for row in rows {
        let part = match &row.arm {
            ShelfArm::Part(part) => Some(part.as_ref()),
            _ => None,
        };
        let response = row_hover(
            shelf_row(
                ui,
                row.glyph,
                &row.label,
                row.selected,
                row.meta.as_deref(),
                part,
                0,
            ),
            Some(&row.entry),
            &row.arm,
            model,
            symbols,
        );
        if let Some(payload) = shelf_drag_payload(&row.arm) {
            carry_to_canvas(&response, payload);
        }
        if response.clicked() {
            armed = Some(row.arm.clone());
        }
        shelf_cell_context_menu(&response, model, wb, &row.entry);
    }
    armed
}

/// The drag payload one armed identity travels to the canvas as. Every
/// placeable row drags; a refused library part and a stimulus definition
/// (which carries its own) have none here.
fn shelf_drag_payload(arm: &ShelfArm) -> Option<SchematicShelfDragPayload> {
    match arm {
        ShelfArm::Primitive(kind) => SchematicShelfDragPayload::primitive(*kind),
        ShelfArm::Cell(binding) => {
            Some(SchematicShelfDragPayload::library_cell((**binding).clone()))
        }
        ShelfArm::Variant(entry) => Some(SchematicShelfDragPayload::NativeDevice {
            kind: entry.kind,
            variant: entry.variant.map(str::to_owned),
            model: variant_model(entry).to_owned(),
            library: None,
        }),
        ShelfArm::Part(row) => library_part_drag(row),
        ShelfArm::Supply(entry) => Some(SchematicShelfDragPayload::Supply {
            name: entry.name,
            kind: entry.kind(),
        }),
        ShelfArm::Stimulus(_) => None,
    }
}

/// Offer the row's pin state on its own context menu.
///
/// Every placeable row in the shelf carries this, so the rail is built from
/// the catalog where the reader finds the part rather than from a separate
/// editor. Shift+F10 opens it from the keyboard, as the navigator's object
/// menu does.
fn shelf_pin_context_menu(response: &Response, model: &mut Model, entry: &ShelfEntry) {
    shelf_row_menu(response, model, entry, |_, _| {});
}

/// The menu of a row that may stand for a project-library cell: its pin
/// state, and what can be done with the cell itself.
fn shelf_cell_context_menu(
    response: &Response,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    entry: &ShelfEntry,
) {
    shelf_row_menu(response, model, entry, |ui, model| {
        if let ShelfEntry::Cell { library, cell, .. } = entry
            && let Some(items) = CellMenu::of(model, library, cell)
        {
            ui.separator();
            items.show(ui, wb);
        }
    });
}

fn shelf_row_menu(
    response: &Response,
    model: &mut Model,
    entry: &ShelfEntry,
    items: impl FnOnce(&mut Ui, &Model),
) {
    let (popup, _) = row_context_menu(response);
    popup.show(|ui| {
        let pinned = is_pinned(model, entry);
        if ui
            .button(if pinned { "Unpin" } else { "Pin to shelf" })
            .clicked()
        {
            toggle_pin(model, entry);
            ui.close();
        }
        items(ui, model);
    });
}

/// Complete one click on a pinned or recent row through the same door its
/// catalog row uses.
fn apply_shelf_arm(cx: &mut Cx<'_, DesignFeature>, arm: ShelfArm, ctx: &egui::Context) {
    match arm {
        ShelfArm::Primitive(kind) => arm_primitive(cx, kind, ctx),
        ShelfArm::Variant(entry) => arm_variant(cx.model, cx.wb, entry, ctx),
        ShelfArm::Cell(binding) => arm_cell(cx.model, cx.wb, *binding, ctx),
        ShelfArm::Part(row) => apply_library_part_row(cx.model, cx.wb, *row, ctx),
        ShelfArm::Stimulus(name) => arm_stimulus_definition(cx.model, cx.wb, &name, ctx),
        ShelfArm::Supply(entry) => arm_supply(cx.model, cx.wb, entry, ctx),
    }
}

/// The built-in catalog: every functional group that has rows, each holding
/// native primitives and code models side by side.
pub fn component_catalog(
    ui: &mut Ui,
    model: &mut Model,
    symbols: Option<&SymbolLibrary>,
) -> Option<ShelfArm> {
    let mut armed = None;
    shelf_section_header(ui, "Built-in", Some(&catalog_row_count().to_string()));
    for category in ComponentCategory::ALL {
        let rows = palette_rows(category);
        if rows.is_empty() {
            continue;
        }
        if catalog_group_row(
            ui,
            ("component-shelf", category.title()),
            category_glyph(category),
            category.title(),
            rows.len(),
            category_open_by_default(category),
        ) {
            for row in rows {
                let clicked = match row {
                    PaletteRow::Primitive(entry) => primitive_row(ui, model, entry, 2, symbols),
                    PaletteRow::Functional(descriptor) => functional_row(ui, model, descriptor, 2),
                    PaletteRow::Converter(descriptor) => converter_row(ui, model, descriptor, 2),
                    PaletteRow::NPort => nport_row(ui, model, &ShelfEntry::NPort, 2),
                    PaletteRow::Supply(entry) => supply_row(ui, model, entry, 2),
                };
                armed = clicked.or(armed);
            }
        }
    }
    armed
}

/// How far a finger travels sideways out of a shelf row before it carries
/// the part instead of scrolling the shelf.
const CARRY_SLOP: f32 = 12.0;

/// Let `response`'s row carry `payload` to the canvas. A mouse drags the row
/// itself. A finger drawn up or down a row scrolls the shelf, as every touch
/// list scrolls, so on touch the row senses no drag; a finger drawn sideways
/// out of it carries the part, and the shelf stops scrolling under it.
fn carry_to_canvas<P: std::any::Any + Send + Sync>(response: &Response, payload: P) {
    let ctx = &response.ctx;
    if !Tokens::get(ctx).touch {
        response.dnd_set_drag_payload(payload);
        return;
    }
    if egui::DragAndDrop::has_any_payload(ctx) {
        return;
    }
    let sideways = ctx.input(|input| {
        let pointer = &input.pointer;
        match (pointer.press_origin(), pointer.interact_pos()) {
            (Some(origin), Some(now)) if pointer.primary_down() => {
                let travel = now - origin;
                response.interact_rect.contains(origin)
                    && travel.x.abs() > CARRY_SLOP
                    && travel.x.abs() > 2.0 * travel.y.abs()
            }
            _ => false,
        }
    });
    if sideways {
        egui::DragAndDrop::set_payload(ctx, payload);
        ctx.stop_dragging();
    }
}

/// One placeable shelf row: the mockup's `.shelf-part` — an identity glyph
/// at the symbol tint, the sans label, the mono meta column — on the same
/// 24 px schematic tree-row contract every navigator row keeps.
///
/// The navigator's own rows paint this geometry for [`WorkbenchIcon`] rows;
/// the shelf's identity column is a [`ShelfGlyph`], so the shelf owns this
/// variant rather than widening every navigator row call in the crate with a
/// parameter only this panel would pass.
pub(super) fn shelf_part_row(
    ui: &mut Ui,
    glyph: ShelfGlyph,
    label: &str,
    selected: bool,
    meta: Option<&str>,
    level: usize,
) -> Response {
    shelf_row(ui, glyph, label, selected, meta, None, level)
}

/// [`shelf_part_row`] for a row that is a library `part`'s where it is one:
/// its meta gives way as [`LibraryPartRow::meta_in`] says.
fn shelf_row(
    ui: &mut Ui,
    glyph: ShelfGlyph,
    label: &str,
    selected: bool,
    meta: Option<&str>,
    part: Option<&LibraryPartRow>,
    level: usize,
) -> Response {
    let t = Tokens::get(ui.ctx());
    // On touch the row senses taps only, so a finger drawn along the list
    // scrolls it.
    let mut sense = egui::Sense::click();
    if !t.touch {
        sense |= egui::Sense::DRAG;
    }
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), SCHEMATIC_NAV_ROW_HEIGHT),
        sense,
    );
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::SelectableLabel,
            ui.is_enabled(),
            selected,
            label,
        )
    });
    if selected || response.hovered() {
        ui.painter().rect_filled(
            rect,
            0.0,
            if selected {
                t.color.accent_dim
            } else {
                t.color.bg_hover
            },
        );
    }
    if selected {
        ui.painter().rect_filled(
            egui::Rect::from_min_max(
                rect.left_top(),
                egui::pos2(rect.left() + 2.0, rect.bottom()),
            ),
            0.0,
            t.color.accent,
        );
    }
    let indent = 14.0 * level as f32;
    glyph.paint(
        ui.painter(),
        egui::Rect::from_center_size(
            egui::pos2(rect.left() + 33.5 + indent, rect.center().y),
            egui::vec2(15.0, 15.0),
        ),
        t.color.symbol,
    );
    let label_font = theme::sans(SCHEMATIC_NAV_LABEL_SIZE, FontWeight::Regular);
    let meta_font = theme::mono(SCHEMATIC_NAV_META_SIZE, FontWeight::Regular);
    let label_left = rect.left() + 47.0 + indent;
    // The row is named by its label, so the label reads whole and the meta
    // takes the room left beside it, shortened, or none; the label is cut
    // only where it outruns the row alone. Sized the other way round, a
    // stimulus's line, `V · Sinusoidal · 1kHz`, cut the stimulus's own name
    // to its first seven letters.
    let label_width = ui
        .painter()
        .layout_no_wrap(label.to_owned(), label_font.clone(), t.color.text_dim)
        .size()
        .x;
    let meta = meta
        .map(|meta| {
            let room = rect.right() - 14.0 - label_left - label_width;
            part.and_then(|part| part.meta_in(ui, &meta_font, room))
                .unwrap_or_else(|| shelf_meta_in(ui, meta, &meta_font, room))
        })
        .filter(|meta| !meta.is_empty());
    let meta_width = meta.as_ref().map_or(0.0, |meta| {
        ui.painter()
            .layout_no_wrap(meta.clone(), meta_font.clone(), t.color.text_faint)
            .size()
            .x
    });
    let label_right = if meta.is_some() {
        rect.right() - 14.0 - meta_width
    } else {
        rect.right() - 8.0
    };
    ui.painter()
        .with_clip_rect(egui::Rect::from_x_y_ranges(
            label_left..=label_right.max(label_left),
            rect.y_range(),
        ))
        .text(
            egui::pos2(label_left, rect.center().y),
            egui::Align2::LEFT_CENTER,
            label,
            label_font,
            if selected {
                t.color.text
            } else {
                t.color.text_dim
            },
        );
    if let Some(meta) = meta {
        ui.painter().text(
            egui::pos2(rect.right() - 8.0, rect.center().y),
            egui::Align2::RIGHT_CENTER,
            meta,
            meta_font,
            t.color.text_faint,
        );
    }
    theme::paint_focus_ring(ui, &response, rect);
    rail::row(ui, &response, level + 1, None);
    response
}

/// A shelf row's `meta` in `room`, its leading items given up first. The
/// line runs from the general to the particular, `Subcircuit · vendor_a`,
/// `V · Sinusoidal · 1kHz`, and the particular is what tells two rows of one
/// name apart, so an ellipsis stands where the leading items were. The last
/// item is cut itself only where it outruns the room alone; empty where
/// nothing fits.
fn shelf_meta_in(ui: &Ui, meta: &str, font: &egui::FontId, room: f32) -> String {
    let fits = |text: &str| {
        ui.painter()
            .layout_no_wrap(text.to_owned(), font.clone(), egui::Color32::PLACEHOLDER)
            .size()
            .x
            <= room
    };
    if fits(meta) {
        return meta.to_owned();
    }
    let mut rest = meta;
    while let Some((_, tail)) = rest.split_once(" \u{00b7} ") {
        rest = tail;
        let shown = format!("\u{2026} {rest}");
        if fits(&shown) {
            return shown;
        }
    }
    crate::workbench::design_system::elide_text(ui, rest, font, room)
}

fn primitive_row(
    ui: &mut Ui,
    model: &mut Model,
    entry: &'static ComponentPaletteEntry,
    level: usize,
    symbols: Option<&SymbolLibrary>,
) -> Option<ShelfArm> {
    let (selected, meta, pin, arm) = if entry.variant.is_some() {
        (
            variant_armed(model, entry),
            variant_meta(entry),
            ShelfEntry::Variant(entry.label.to_owned()),
            ShelfArm::Variant(entry),
        )
    } else {
        (
            primitive_armed(model, entry.kind),
            primitive_shelf_meta(entry.kind),
            ShelfEntry::Primitive(entry.kind),
            ShelfArm::Primitive(entry.kind),
        )
    };
    let response = built_in_hover(
        shelf_part_row(
            ui,
            primitive_shelf_glyph(entry.kind),
            entry.label,
            selected,
            meta.as_deref(),
            level,
        ),
        &arm,
        symbols,
    );
    if let Some(payload) = shelf_drag_payload(&arm) {
        carry_to_canvas(&response, payload);
    }
    shelf_pin_context_menu(&response, model, &pin);
    response.clicked().then_some(arm)
}

/// The value a variant row places: the type's default.
fn variant_model(entry: &ComponentPaletteEntry) -> &'static str {
    entry.kind.default_value()
}

/// A variant row's meta column: the placed default.
fn variant_meta(entry: &ComponentPaletteEntry) -> Option<String> {
    primitive_shelf_meta(entry.kind)
}

/// The palette variant row an armed card and skin came from, if any.
fn variant_entry(
    kind: ComponentType,
    variant: Option<&str>,
    model: &str,
) -> Option<&'static ComponentPaletteEntry> {
    component_palette()
        .iter()
        .flat_map(|section| section.entries.iter())
        .find(|entry| {
            entry.kind == kind
                && entry.variant.is_some()
                && entry.variant == variant
                && variant_model(entry) == model
        })
}

/// Whether the place tool holds this primitive bare, with no card or skin.
/// The supply rail the Label tool holds from the shelf, if any.
fn armed_supply(model: &Model) -> Option<&'static SupplyPaletteEntry> {
    let editor = &model.schematic.session.editor;
    if editor.tool != Tool::Label {
        return None;
    }
    let sequence = editor.pending_net_label_sequence.as_ref()?;
    let name = sequence.repeated_name()?;
    supply_palette()
        .iter()
        .find(|supply| supply.name == name && supply.kind() == sequence.kind)
}

fn supply_shelf_glyph(entry: &SupplyPaletteEntry) -> ShelfGlyph {
    ShelfGlyph::Supply(entry.glyph())
}

/// Arm the Label tool to place one supply rail on every click.
pub fn arm_supply(
    model: &mut Model,
    wb: &mut WorkbenchSession,
    entry: &SupplyPaletteEntry,
    ctx: &egui::Context,
) {
    model.schematic.session.editor.pending_library_cell = None;
    model.schematic.arm_tool(Tool::Label);
    model.schematic.session.editor.pending_net_label_sequence = Some(
        rspice_schematic_editor::session::net_label_sequence::NetLabelSequence::repeating(
            entry.name,
            entry.kind(),
        ),
    );
    finish_shelf_placement(wb, ctx);
}

/// Why the rail `entry` cannot be placed on this drawing: its name breaks
/// the drawing's naming rule, as a typed one would.
fn supply_refusal(model: &Model, entry: &SupplyPaletteEntry) -> Option<String> {
    let policy = model.schematic.document().document_policy.net_naming;
    crate::state::NetLabel::validate_name(entry.name, policy)
        .err()
        .map(|reason| format!("{}: net name: {reason}.", entry.name))
}

fn supply_row(
    ui: &mut Ui,
    model: &mut Model,
    entry: &'static SupplyPaletteEntry,
    level: usize,
) -> Option<ShelfArm> {
    let refusal = supply_refusal(model, entry);
    let response = ui
        .add_enabled_ui(refusal.is_none(), |ui| {
            shelf_part_row(
                ui,
                supply_shelf_glyph(entry),
                entry.name,
                armed_supply(model) == Some(entry),
                None,
                level,
            )
        })
        .inner;
    // A rail the drawing's naming rule refuses is greyed, saying why.
    if let Some(reason) = refusal {
        response.on_disabled_hover_text(reason);
        return None;
    }
    let arm = ShelfArm::Supply(entry);
    if let Some(payload) = shelf_drag_payload(&arm) {
        carry_to_canvas(&response, payload);
    }
    shelf_pin_context_menu(&response, model, &ShelfEntry::Supply(entry.name.to_owned()));
    response.clicked().then_some(arm)
}

fn primitive_armed(model: &Model, kind: ComponentType) -> bool {
    let editor = &model.schematic.session.editor;
    editor.tool == Tool::Place(kind)
        && editor
            .pending_part_model
            .as_ref()
            .is_none_or(|armed| armed.tool != Tool::Place(kind))
}

/// Whether the place tool holds exactly this variant row's card and skin.
fn variant_armed(model: &Model, entry: &ComponentPaletteEntry) -> bool {
    let editor = &model.schematic.session.editor;
    editor.tool == Tool::Place(entry.kind)
        && editor.pending_part_model.as_ref().is_some_and(|armed| {
            armed.tool == Tool::Place(entry.kind)
                && armed.variant.as_deref() == entry.variant
                && armed.model == variant_model(entry)
        })
}

/// Arm the place tool with a variant row's card and skin.
pub fn arm_variant(
    model: &mut Model,
    wb: &mut WorkbenchSession,
    entry: &ComponentPaletteEntry,
    ctx: &egui::Context,
) {
    let _ = crate::workbench::app::arm_part_placement(
        model,
        PartPlacement::NativeDevice {
            component_type: entry.kind,
            variant: entry.variant.map(str::to_owned),
            model: variant_model(entry).to_owned(),
            library: None,
        },
    );
    finish_shelf_placement(wb, ctx);
}

/// The Stimulus library section: every definition this project authored, as a
/// placeable part.
///
/// It sits directly under the built-in groups because that is what a
/// definition is — a source of one of the families above it, with its fields
/// already filled in — and above the library parts and cell catalogs, which publish devices
/// rather than excitations. A project that has authored none paints nothing at
/// all rather than an empty header: the shelf's other sections do the same, and
/// a heading over nothing is a door that leads nowhere.
///
/// Returns the definition a click armed.
fn stimulus_library_section(ui: &mut Ui, model: &mut Model) -> Option<String> {
    let rows = stimulus_library_rows(model);
    if rows.is_empty() {
        return None;
    }
    if !catalog_group_row(
        ui,
        "component-shelf-stimulus-library",
        ShelfGlyph::Source,
        "Stimulus Library",
        rows.len(),
        false,
    ) {
        return None;
    }

    let mut armed = None;
    let refusal = crate::workbench::app::actions::stimulus_placement::placement_refusal(model);
    for row in &rows {
        let response = ui
            .add_enabled_ui(refusal.is_none(), |ui| {
                shelf_part_row(
                    ui,
                    ShelfGlyph::Source,
                    &row.name,
                    model
                        .schematic
                        .session
                        .editor
                        .pending_stimulus
                        .as_ref()
                        .is_some_and(|held| held.definition().eq_ignore_ascii_case(&row.name)),
                    Some(&row.meta),
                    2,
                )
            })
            .inner;
        // Greyed, saying why, where no source can be placed.
        if let Some(refusal) = refusal {
            response.on_disabled_hover_text(stimulus_placement_refusal(&row.name, refusal));
            continue;
        }
        let response = response.on_hover_text(&row.hover);
        carry_to_canvas(
            &response,
            SchematicShelfDragPayload::stimulus(row.placement.clone()),
        );
        if response.clicked() {
            armed = Some(row.name.clone());
        }
    }
    armed
}

/// One Stimulus library row, resolved through the definition's own realization.
struct StimulusShelfRow {
    name: String,
    /// `V · Sinusoidal · 1 kHz`, from the instance this definition would place.
    meta: String,
    hover: String,
    /// The stimulus's type, by name and keyword, and its purpose, which a
    /// query reads as words.
    keywords: Vec<String>,
    placement: crate::state::PendingStimulusPlacement,
}

/// Every definition, in the library's own list order.
fn stimulus_library_rows(model: &Model) -> Vec<StimulusShelfRow> {
    model
        .workspace
        .content
        .stimulus_library
        .definitions()
        .iter()
        .map(|definition| {
            let instance = definition.transient_component();
            let meta = crate::simulation::placed_sources::source_identity_line(&instance)
                .unwrap_or_else(|| definition.family().plain_name().to_owned());
            let mut hover = format!("{} \u{00b7} {meta}", definition.name());
            if !definition.purpose.trim().is_empty() {
                hover.push('\n');
                hover.push_str(definition.purpose.trim());
            }
            hover.push_str("\nClick to place it, or drag it onto the schematic");
            StimulusShelfRow {
                name: definition.name().to_owned(),
                meta,
                hover,
                keywords: vec![
                    definition.family().plain_name().to_owned(),
                    definition.family().keyword().unwrap_or_default().to_owned(),
                    definition.purpose.clone(),
                ],
                placement: crate::state::PendingStimulusPlacement::of(definition),
            }
        })
        .collect()
}

/// Why the stimulus `name` cannot be placed, in the sentence its click
/// would answer with.
fn stimulus_placement_refusal(name: &str, refusal: &str) -> String {
    format!("'{name}' cannot be placed: {refusal}.")
}

/// Arm one definition from the shelf; a refusal answers in a notice.
fn arm_stimulus_definition(
    model: &mut Model,
    wb: &mut WorkbenchSession,
    name: &str,
    ctx: &egui::Context,
) {
    match crate::workbench::app::arm_placement_from_definition(model, wb, name) {
        Ok(()) => finish_shelf_placement(wb, ctx),
        Err(refusal) => wb.prompt_warning(refusal),
    }
}

/// Whether the place tool holds `descriptor`'s binding.
fn functional_armed(
    pending: Option<&LibraryCellInstance>,
    descriptor: &FunctionalPartDescriptor,
) -> bool {
    pending
        .filter(|binding| binding.functional_device().is_none())
        .and_then(|binding| binding.builtin_functional.as_ref())
        .is_some_and(|binding| binding.stable_id == descriptor.stable_id)
}

fn converter_armed(
    pending: Option<&LibraryCellInstance>,
    descriptor: &ConverterDescriptor,
) -> bool {
    pending
        .and_then(|binding| binding.builtin_converter.as_ref())
        .is_some_and(|binding| binding.stable_id == descriptor.stable_id)
}

/// Whether the place tool holds the S-parameter block armed with `file`, or
/// with none.
fn nport_armed(pending: Option<&LibraryCellInstance>, file: Option<&str>) -> bool {
    pending
        .and_then(|binding| binding.builtin_nport.as_ref())
        .is_some_and(|nport| nport.armed_file.as_deref() == file)
}

/// The row of the S-parameter block, or of one of the project's Touchstone
/// files, which places the block that names it.
fn nport_row(ui: &mut Ui, model: &mut Model, entry: &ShelfEntry, level: usize) -> Option<ShelfArm> {
    let row = resolve_shelf_entry(model, None, &[], entry)?;
    let response = shelf_part_row(
        ui,
        row.glyph,
        &row.label,
        row.selected,
        row.meta.as_deref(),
        level,
    );
    if let ShelfArm::Cell(binding) = &row.arm {
        carry_to_canvas(
            &response,
            SchematicShelfDragPayload::library_cell((**binding).clone()),
        );
    }
    shelf_pin_context_menu(&response, model, entry);
    response.clicked().then_some(row.arm)
}

/// The project's Touchstone files, each a row that places the block that
/// names it. Nothing when the project has none.
fn touchstone_section(ui: &mut Ui, model: &mut Model) -> Option<ShelfArm> {
    let entries = touchstone_entries(model);
    if entries.is_empty()
        || !catalog_group_row(
            ui,
            ("component-shelf-touchstone", "files"),
            ShelfGlyph::Icon(WorkbenchIcon::Models),
            "S-parameter files",
            entries.len(),
            false,
        )
    {
        return None;
    }
    let mut armed = None;
    for entry in &entries {
        armed = nport_row(ui, model, entry, 2).or(armed);
    }
    armed
}

fn touchstone_entries(model: &Model) -> Vec<ShelfEntry> {
    model
        .model_library_manager
        .catalog()
        .touchstone_files()
        .map(|library| ShelfEntry::TouchstoneFile(library.name.clone()))
        .collect()
}

fn converter_row(
    ui: &mut Ui,
    model: &mut Model,
    descriptor: &'static ConverterDescriptor,
    level: usize,
) -> Option<ShelfArm> {
    let editor = &model.schematic.session.editor;
    let selected = editor.tool == Tool::Place(ComponentType::CellInstance)
        && converter_armed(
            editor
                .pending_library_cell
                .as_ref()
                .map(|pending| &pending.binding),
            descriptor,
        );
    let response = shelf_part_row(
        ui,
        ShelfGlyph::Staircase,
        descriptor.display_name,
        selected,
        None,
        level,
    );
    let binding = converter_library_binding(descriptor);
    carry_to_canvas(
        &response,
        SchematicShelfDragPayload::library_cell(binding.clone()),
    );
    shelf_pin_context_menu(
        &response,
        model,
        &ShelfEntry::Converter(descriptor.stable_id.to_owned()),
    );
    response
        .clicked()
        .then(|| ShelfArm::Cell(Box::new(binding)))
}

fn functional_row(
    ui: &mut Ui,
    model: &mut Model,
    descriptor: &'static FunctionalPartDescriptor,
    level: usize,
) -> Option<ShelfArm> {
    let editor = &model.schematic.session.editor;
    let selected = editor.tool == Tool::Place(ComponentType::CellInstance)
        && functional_armed(
            editor
                .pending_library_cell
                .as_ref()
                .map(|pending| &pending.binding),
            descriptor,
        );
    let response = shelf_part_row(
        ui,
        functional_shelf_glyph(descriptor),
        descriptor.display_name,
        selected,
        None,
        level,
    );
    let binding = functional_library_binding(descriptor);
    carry_to_canvas(
        &response,
        SchematicShelfDragPayload::library_cell(binding.clone()),
    );
    shelf_pin_context_menu(
        &response,
        model,
        &ShelfEntry::Functional(descriptor.stable_id.to_owned()),
    );
    response
        .clicked()
        .then(|| ShelfArm::Cell(Box::new(binding)))
}

/// What the built-in library calls a model.
pub(super) fn builtin_label(registry_name: &'static str) -> &'static str {
    builtin_veriloga_model(registry_name).map_or(registry_name, |model| model.name)
}

/// A built-in model's pins and device class, beside its name.
pub(super) fn builtin_meta(pins: usize, registry_name: &str, module_name: &str) -> String {
    format!(
        "{pins} pin \u{00b7} {}",
        builtin_veriloga_model(registry_name).map_or(module_name, |model| model.class.label())
    )
}

/// `devices` in the order the built-in library lists them, grouped by class.
pub(super) fn in_library_order<T>(devices: &mut [T], registry_name: impl Fn(&T) -> &str) {
    devices.sort_by_key(|device| {
        BUILTIN_VERILOGA_MODELS
            .iter()
            .position(|model| model.registry_name == registry_name(device))
            .unwrap_or(usize::MAX)
    });
}

fn generated_veriloga_catalog(ui: &mut Ui, model: &mut Model) -> Option<LibraryCellInstance> {
    let descriptors = generated_veriloga_devices();
    if descriptors.is_empty() {
        return None;
    }
    if !catalog_group_row(
        ui,
        "component-shelf-generated-veriloga",
        ShelfGlyph::Text("VA"),
        BUILTIN_VERILOGA_LIBRARY,
        descriptors.len(),
        false,
    ) {
        return None;
    }

    let mut armed = None;
    let mut descriptors = descriptors.iter().collect::<Vec<_>>();
    in_library_order(&mut descriptors, |descriptor| descriptor.model_name);
    for descriptor in descriptors {
        let selected = model
            .schematic
            .session
            .editor
            .pending_library_cell
            .as_ref()
            .map(|pending| &pending.binding)
            .and_then(|binding| binding.generated_veriloga.as_ref())
            .is_some_and(|binding| binding.model_name == descriptor.model_name)
            && model.schematic.session.editor.tool == Tool::Place(ComponentType::CellInstance);
        let response = shelf_part_row(
            ui,
            ShelfGlyph::Text("VA"),
            builtin_label(descriptor.model_name),
            selected,
            Some(&builtin_meta(
                descriptor.terminals.len(),
                descriptor.model_name,
                descriptor.module_name,
            )),
            2,
        );
        match generated_veriloga_library_binding(descriptor) {
            Ok(binding) => {
                carry_to_canvas(
                    &response,
                    SchematicShelfDragPayload::library_cell(binding.clone()),
                );
                if response.clicked() {
                    armed = Some(binding);
                }
                shelf_pin_context_menu(
                    &response,
                    model,
                    &ShelfEntry::GeneratedVerilogA(descriptor.model_name.to_owned()),
                );
            }
            Err(error) => log::error!(
                "Cannot expose generated Verilog-A model '{}': {error}",
                descriptor.model_name
            ),
        }
    }
    armed
}

fn project_library(
    ui: &mut Ui,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    cells: &[CellCandidate],
    symbols: Option<&SymbolLibrary>,
) -> Option<LibraryCellInstance> {
    let mut grouped = BTreeMap::<String, Vec<CellCandidate>>::new();
    for candidate in cells.iter().cloned() {
        grouped
            .entry(candidate.library.clone())
            .or_default()
            .push(candidate);
    }
    shelf_section_header(ui, "Project library", None);
    let mut armed = None;
    for (library, grouped_cells) in grouped {
        if catalog_group_row(
            ui,
            ("component-shelf-library", library.as_str()),
            ShelfGlyph::Icon(WorkbenchIcon::Models),
            &library,
            grouped_cells.len(),
            false,
        ) {
            armed = cell_rows(ui, model, wb, &grouped_cells, 2, symbols).or_else(|| armed.take());
        }
    }
    armed
}

/// The glyph a library cell's row carries: the mark of the shipped Verilog-A
/// models for a cell a module defines, and the navigator's own mark of a
/// cell for one drawn as a schematic.
fn cell_shelf_glyph(candidate: &CellCandidate) -> ShelfGlyph {
    match candidate.view_type {
        ViewType::VerilogA | ViewType::VerilogAms => ShelfGlyph::Text("VA"),
        ViewType::Schematic => ShelfGlyph::Icon(WorkbenchIcon::Design),
        _ => ShelfGlyph::Icon(WorkbenchIcon::Models),
    }
}

/// A library cell's pins and the view that is placed, beside its name, as a
/// shipped model's row states its pins and class.
fn cell_shelf_meta(candidate: &CellCandidate) -> String {
    let view = candidate.view_type.caption_for(&candidate.view);
    match candidate.binding.terminal_order.len() {
        0 => view.to_owned(),
        pins => format!("{pins} pin \u{00b7} {view}"),
    }
}

fn cell_rows(
    ui: &mut Ui,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    cells: &[CellCandidate],
    level: usize,
    symbols: Option<&SymbolLibrary>,
) -> Option<LibraryCellInstance> {
    let mut armed = None;
    for candidate in cells {
        let editor = &model.schematic.session.editor;
        let selected = editor.tool == Tool::Place(ComponentType::CellInstance)
            && editor
                .pending_library_cell
                .as_ref()
                .is_some_and(|pending| pending.binding == candidate.binding);
        let meta = if candidate.ready {
            cell_shelf_meta(candidate)
        } else {
            candidate.unavailable_reason.clone()
        };
        let response = ui
            .add_enabled_ui(candidate.ready, |ui| {
                shelf_part_row(
                    ui,
                    cell_shelf_glyph(candidate),
                    &candidate.cell,
                    selected,
                    Some(&meta),
                    level,
                )
            })
            .inner;
        // A cell whose view cannot be drawn has no placement to pin.
        if !candidate.ready {
            response.on_disabled_hover_text(candidate.unavailable_reason.as_str());
            continue;
        }
        let response = cell_hover(response, model, &candidate.binding, symbols);
        carry_to_canvas(
            &response,
            SchematicShelfDragPayload::library_cell(candidate.binding.clone()),
        );
        if response.clicked() {
            armed = Some(candidate.binding.clone());
        }
        shelf_cell_context_menu(
            &response,
            model,
            wb,
            &ShelfEntry::Cell {
                library: candidate.library.clone(),
                cell: candidate.cell.clone(),
                view: candidate.view.clone(),
            },
        );
    }
    armed
}

/// Mockup-native expandable tree row used by the component shelf.
///
/// `egui::CollapsingHeader` carries stock indentation, typography, and
/// animation that do not match the workbench's 31 px tree-row contract.  The
/// shelf keeps only the persisted disclosure state and paints the same row
/// geometry as the rest of the navigator.
fn catalog_group_row(
    ui: &mut Ui,
    key: impl std::hash::Hash + std::fmt::Debug,
    glyph: ShelfGlyph,
    label: &str,
    count: usize,
    open_default: bool,
) -> bool {
    let t = Tokens::get(ui.ctx());
    let id = ui.make_persistent_id(key);
    let mut open = ui.data_mut(|data| data.get_persisted::<bool>(id).unwrap_or(open_default));
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 24.0), egui::Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), label)
    });
    if response.hovered() {
        ui.painter().rect_filled(rect, 0.0, t.color.bg_hover);
    }

    let caret_center = egui::pos2(rect.left() + 26.5, rect.center().y);
    let caret_stroke = egui::Stroke::new(1.25, t.color.text_faint);
    let caret_points = if open {
        [
            egui::pos2(caret_center.x - 3.0, caret_center.y - 1.5),
            egui::pos2(caret_center.x, caret_center.y + 1.5),
            egui::pos2(caret_center.x + 3.0, caret_center.y - 1.5),
        ]
    } else {
        [
            egui::pos2(caret_center.x - 1.5, caret_center.y - 3.0),
            egui::pos2(caret_center.x + 1.5, caret_center.y),
            egui::pos2(caret_center.x - 1.5, caret_center.y + 3.0),
        ]
    };
    ui.painter()
        .add(egui::Shape::line(caret_points.to_vec(), caret_stroke));
    glyph.paint(
        ui.painter(),
        egui::Rect::from_center_size(
            egui::pos2(rect.left() + 46.5, rect.center().y),
            egui::vec2(15.0, 15.0),
        ),
        t.color.text_faint,
    );
    // The count keeps its place at the row's end; a title too long for what
    // is left is elided before it, never painted under it.
    let count_rect = ui.painter().text(
        egui::pos2(rect.right() - 8.0, rect.center().y),
        egui::Align2::RIGHT_CENTER,
        count.to_string(),
        theme::mono(tokens::FS_0, FontWeight::Regular),
        t.color.text_faint,
    );
    let label_left = rect.left() + 60.0;
    let mut job = egui::text::LayoutJob::simple_singleline(
        label.to_owned(),
        theme::sans(tokens::FS_1, FontWeight::Regular),
        t.color.text_dim,
    );
    job.wrap.max_width = (count_rect.left() - 8.0 - label_left).max(1.0);
    job.wrap.max_rows = 1;
    job.wrap.overflow_character = Some('\u{2026}');
    let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
    ui.painter().galley(
        egui::pos2(label_left, rect.center().y - galley.size().y * 0.5),
        galley,
        t.color.text_dim,
    );
    theme::paint_focus_ring(ui, &response, rect);

    if response.clicked() {
        open = !open;
        ui.data_mut(|data| data.insert_persisted(id, open));
    }
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_expanded(open);
    });
    // The shelf's own root row: the band above it paints no control and takes
    // no focus, so this is what Left climbs out to from a part row.
    rail::row(
        ui,
        &response,
        0,
        Some(RailDisclosure {
            unfolded: open,
            fold: RailFold::Persisted(id),
        }),
    );
    open
}

type CellCandidate = LibraryCellPlacementCandidate;

pub fn cell_candidates(model: &Model) -> Vec<CellCandidate> {
    library_cell_placement_candidates(&model.library_manager, &model.workspace)
}

pub fn arm_primitive(cx: &mut Cx<'_, DesignFeature>, kind: ComponentType, ctx: &egui::Context) {
    if kind == ComponentType::Port {
        cx.execute(crate::workbench::design::commands::DesignCommand::PlacePin.key());
        return;
    }
    cx.model.schematic.session.editor.pending_library_cell = None;
    cx.model.schematic.arm_tool(Tool::Place(kind));
    finish_shelf_placement(cx.wb, ctx);
}

/// Capture the current placement context and return focus to the canvas.
fn arm_cell(
    model: &mut Model,
    wb: &mut WorkbenchSession,
    binding: LibraryCellInstance,
    ctx: &egui::Context,
) {
    let _ = arm_cell_instance(model, binding);
    finish_shelf_placement(wb, ctx);
}

/// Hand the canvas back after a shelf click.
///
/// No toast: the armed cursor is the canvas's own answer, and one toast per
/// shelf click is one per placement.
fn finish_shelf_placement(wb: &mut WorkbenchSession, ctx: &egui::Context) {
    // Selecting a part releases the compact shelf's modal input ownership.
    wb.close_drawer();
    rspice_schematic_editor::view::canvas::request_focus(ctx);
}

/// The label a primitive's own shelf row carries.
pub fn primitive_label(kind: ComponentType) -> &'static str {
    rspice_schematic_editor::primitive_name(kind)
}

/// Rows the built-in catalog holds across every group.
pub(super) fn catalog_row_count() -> usize {
    ComponentCategory::ALL
        .into_iter()
        .map(|category| palette_rows(category).len())
        .sum()
}

/// One answer to a shelf query: the row it paints and where its click goes.
#[derive(Clone)]
pub struct ShelfHit {
    glyph: ShelfGlyph,
    pub label: String,
    meta: Option<String>,
    pub selected: bool,
    arm: ShelfArm,
    /// The pinnable identity; a stimulus definition is project state and has
    /// none.
    pin: Option<ShelfEntry>,
    drag: Option<SchematicShelfDragPayload>,
    /// Why the row cannot be placed, when it cannot.
    pub(super) refusal: Option<String>,
}

impl ShelfHit {
    fn of(row: ShelfEntryRow) -> Self {
        Self {
            glyph: row.glyph,
            label: row.label,
            meta: row.meta,
            selected: row.selected,
            drag: shelf_drag_payload(&row.arm),
            arm: row.arm,
            pin: Some(row.entry),
            refusal: None,
        }
    }
}

/// The answer Enter places: the best-ranked one that can be placed.
pub fn top_hit(hits: &[ShelfHit]) -> Option<&ShelfHit> {
    hits.iter().find(|hit| hit.refusal.is_none())
}

/// Every placeable identity `typed` finds, best first.
pub fn shelf_hits(model: &Model, typed: &str, cells: &[CellCandidate]) -> Vec<ShelfHit> {
    let parts = LibraryParts::of(model, typed);
    answers(model, &PartQuery::new(typed), &parts, cells)
        .in_rank_order(&parts)
        .into_iter()
        .cloned()
        .collect()
}

/// What a query finds besides the parts of the project's model files.
struct Answers {
    /// The shelf's primitives and supplies, best first, in catalog order
    /// within a rank.
    devices: Vec<(MatchRank, ShelfHit)>,
    /// Its converters and the project's stimuli, likewise.
    others: Vec<(MatchRank, ShelfHit)>,
    /// The parts of the RSpice library, by their place in the parts index.
    library: BTreeMap<usize, ShelfHit>,
    /// The project's cells, best first.
    cells: Vec<(MatchRank, ShelfHit)>,
}

impl Answers {
    /// Every answer, best first: within a rank the shelf's own devices, then
    /// the parts in the order every list of parts has them, then the
    /// converters and the stimuli, then the project's cells.
    fn in_rank_order<'a>(&'a self, parts: &'a LibraryParts) -> Vec<&'a ShelfHit> {
        let ranked = |hits: &'a [(MatchRank, ShelfHit)]| {
            hits.iter().map(|(rank, hit)| (*rank, hit)).collect()
        };
        in_rank_order([
            ranked(&self.devices),
            parts.hits(&self.library),
            ranked(&self.others),
            ranked(&self.cells),
        ])
    }
}

/// Hits of several lists, each best first, merged best first; within a
/// rank, a list's hits come before the next list's.
fn in_rank_order<const N: usize>(lists: [Vec<(MatchRank, &ShelfHit)>; N]) -> Vec<&ShelfHit> {
    let mut merged = Vec::with_capacity(lists.iter().map(Vec::len).sum());
    let mut at = [0; N];
    while let Some(list) = (0..N)
        .filter(|&list| at[list] < lists[list].len())
        .min_by_key(|&list| (lists[list][at[list]].0, list))
    {
        merged.push(lists[list][at[list]].1);
        at[list] += 1;
    }
    merged
}

/// Everything `query` finds besides the parts of the project's model files,
/// which `parts` holds.
fn answers(
    model: &Model,
    query: &PartQuery,
    parts: &LibraryParts,
    cells: &[CellCandidate],
) -> Answers {
    let mut devices = Vec::new();
    let mut others = Vec::new();
    let offer =
        |hits: &mut Vec<(MatchRank, ShelfHit)>, rank: Option<MatchRank>, entry: ShelfEntry| {
            if let Some(rank) = rank
                && let Some(row) = resolve_shelf_entry(model, None, cells, &entry)
            {
                let refusal = match row.arm {
                    ShelfArm::Supply(supply) => supply_refusal(model, supply),
                    _ => None,
                };
                let hit = ShelfHit {
                    refusal,
                    ..ShelfHit::of(row)
                };
                hits.push((rank, hit));
            }
        };
    for row in ComponentCategory::ALL.into_iter().flat_map(palette_rows) {
        match row {
            PaletteRow::Primitive(entry) if entry.variant.is_some() => {
                let rank = query.rank(&SearchTerms {
                    label: entry.label,
                    keywords: entry.keywords,
                    part_numbers: &[],
                });
                offer(
                    &mut devices,
                    rank,
                    ShelfEntry::Variant(entry.label.to_owned()),
                );
            }
            PaletteRow::Primitive(entry) => {
                let mut keywords = entry.keywords.to_vec();
                keywords.push(entry.kind.display_name());
                let rank = query.rank(&SearchTerms {
                    label: entry.label,
                    keywords: &keywords,
                    part_numbers: &[],
                });
                let event_driven = entry.kind.spice_prefix() == "A";
                let hits = if event_driven {
                    &mut others
                } else {
                    &mut devices
                };
                offer(hits, rank, ShelfEntry::Primitive(entry.kind));
            }
            PaletteRow::Supply(entry) => {
                let rank = query.rank(&SearchTerms {
                    label: entry.name,
                    keywords: entry.keywords,
                    part_numbers: &[],
                });
                offer(
                    &mut devices,
                    rank,
                    ShelfEntry::Supply(entry.name.to_owned()),
                );
            }
            // Found in the parts index, as every list of parts finds it.
            PaletteRow::Functional(_) => {}
            PaletteRow::NPort => {
                let rank = query.rank(&SearchTerms {
                    label: NPORT_DISPLAY_NAME,
                    keywords: NPORT_KEYWORDS,
                    part_numbers: &[],
                });
                offer(&mut devices, rank, ShelfEntry::NPort);
            }
            PaletteRow::Converter(descriptor) => {
                let rank = query.rank(&SearchTerms {
                    label: descriptor.display_name,
                    keywords: descriptor.keywords,
                    part_numbers: &[descriptor.model_type],
                });
                offer(
                    &mut others,
                    rank,
                    ShelfEntry::Converter(descriptor.stable_id.to_owned()),
                );
            }
        }
    }
    for library in model.model_library_manager.catalog().touchstone_files() {
        let file = library.touchstone_name().unwrap_or_default();
        let rank = query.rank(&SearchTerms {
            label: &library.name,
            keywords: NPORT_KEYWORDS,
            part_numbers: &[&file],
        });
        offer(
            &mut others,
            rank,
            ShelfEntry::TouchstoneFile(library.name.clone()),
        );
    }
    let pending_stimulus = model
        .schematic
        .session
        .editor
        .pending_stimulus
        .as_ref()
        .map(|held| held.definition().to_owned());
    let placement_refusal =
        crate::workbench::app::actions::stimulus_placement::placement_refusal(model);
    for row in stimulus_library_rows(model) {
        let keywords = row.keywords.iter().map(String::as_str).collect::<Vec<_>>();
        let Some(rank) = query.rank(&SearchTerms {
            label: &row.name,
            keywords: &keywords,
            part_numbers: &[],
        }) else {
            continue;
        };
        let refusal =
            placement_refusal.map(|refusal| stimulus_placement_refusal(&row.name, refusal));
        let hit = ShelfHit {
            glyph: ShelfGlyph::Source,
            selected: pending_stimulus
                .as_deref()
                .is_some_and(|held| held.eq_ignore_ascii_case(&row.name)),
            drag: Some(SchematicShelfDragPayload::stimulus(row.placement)),
            arm: ShelfArm::Stimulus(row.name.clone()),
            label: row.name,
            meta: Some(row.meta),
            pin: None,
            refusal,
        };
        others.push((rank, hit));
    }
    let mut found_cells = Vec::new();
    for candidate in cells {
        let rank = query.rank(&SearchTerms {
            label: &candidate.cell,
            keywords: &[],
            part_numbers: &[&candidate.library, &candidate.view],
        });
        if candidate.ready {
            let entry = ShelfEntry::Cell {
                library: candidate.library.clone(),
                cell: candidate.cell.clone(),
                view: candidate.view.clone(),
            };
            offer(&mut found_cells, rank, entry);
        } else if let Some(rank) = rank {
            let hit = ShelfHit {
                glyph: cell_shelf_glyph(candidate),
                label: candidate.cell.clone(),
                meta: Some(candidate.unavailable_reason.clone()),
                selected: false,
                arm: ShelfArm::Cell(Box::new(candidate.binding.clone())),
                pin: None,
                drag: None,
                refusal: Some(candidate.unavailable_reason.clone()),
            };
            found_cells.push((rank, hit));
        }
    }
    devices.sort_by_key(|(rank, _)| *rank);
    others.sort_by_key(|(rank, _)| *rank);
    found_cells.sort_by_key(|(rank, _)| *rank);
    Answers {
        devices,
        others,
        library: library_hits(model, parts),
        cells: found_cells,
    }
}

/// The parts of the RSpice library among those `parts` found, by their
/// place in the parts index, each as the shelf's own row for it.
fn library_hits(model: &Model, parts: &LibraryParts) -> BTreeMap<usize, ShelfHit> {
    parts
        .found()
        .filter_map(|(place, part)| {
            let entry = match (part.functional, part.built_in_veriloga()) {
                (Some(functional), _) => ShelfEntry::Functional(functional.stable_id.to_owned()),
                (None, Some(model)) => {
                    ShelfEntry::GeneratedVerilogA(model.registry_name.to_owned())
                }
                (None, None) => return None,
            };
            let row = resolve_shelf_entry(model, None, &[], &entry)?;
            Some((place, ShelfHit::of(row)))
        })
        .collect()
}

/// The answers to a standing query, best first, on the shelf's row contract.
///
/// The row Enter would place carries the hover fill, so the field's answer to
/// Enter is on screen before the key is pressed.
fn shelf_results(
    ui: &mut Ui,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    hits: &[&ShelfHit],
    symbols: Option<&SymbolLibrary>,
) -> Option<ShelfArm> {
    if hits.is_empty() {
        empty_navigator_row(ui, "No component or cell matches this filter");
        return None;
    }
    shelf_section_header(ui, "Matches", Some(&hits.len().to_string()));
    let top = hits.iter().position(|hit| hit.refusal.is_none());
    let hover = Tokens::get(ui.ctx()).color.bg_hover;
    // A search can answer with every part of a kit: only the rows in view
    // are drawn.
    virtual_rows(ui, "component-shelf-matches", hits.len(), |ui, index| {
        let hit = hits[index];
        let placeable = hit.refusal.is_none();
        let response = ui
            .add_enabled_ui(placeable, |ui| {
                let fill = ui.painter().add(egui::Shape::Noop);
                let part = match &hit.arm {
                    ShelfArm::Part(part) => Some(part.as_ref()),
                    _ => None,
                };
                let response = shelf_row(
                    ui,
                    hit.glyph,
                    &hit.label,
                    hit.selected,
                    hit.meta.as_deref(),
                    part,
                    0,
                );
                if top == Some(index) && !hit.selected {
                    ui.painter()
                        .set(fill, egui::Shape::rect_filled(response.rect, 0.0, hover));
                }
                response
            })
            .inner;
        let drawn = response.clone();
        if let Some(reason) = &hit.refusal {
            response.on_disabled_hover_text(reason.as_str());
            return (drawn, None);
        }
        let response = match &hit.arm {
            ShelfArm::Part(row) if matches!(row.action, LibraryPartAction::CopyThenArm { .. }) => {
                response.on_hover_text(library_part_hover(row))
            }
            arm => row_hover(response, hit.pin.as_ref(), arm, model, symbols),
        };
        if let Some(payload) = hit.drag.clone() {
            carry_to_canvas(&response, payload);
        }
        if let Some(entry) = &hit.pin {
            shelf_cell_context_menu(&response, model, wb, entry);
        }
        (drawn, response.clicked().then(|| hit.arm.clone()))
    })
}
