//! The design panel: the navigator rails, and the tab strip over them.
//!
//! Every rail here answers one question about the design in front of the
//! reader — its occurrences, its interface, its nets, what excites it, what it
//! saves — and each answers it about the *whole* design rather than the buffer
//! on screen, which is why the derived rails read a frozen projection and mark
//! the rows that stand somewhere else.
//!
//! The panel's other tab is [`shelf`], which answers the opposite question:
//! what could be added. The two share only how a query is folded
//! ([`normalized`]) and what it matches ([`matches_query`]).
//!
//! A section handler here takes the slots it reads (the design state, the
//! model, the session, the runs) wherever it can. The ones that keep the whole
//! application are the ones that run or ask commands — ascending the
//! hierarchy, and the object context menu, whose entries are the command
//! vocabulary's own.

use std::collections::{BTreeMap, HashMap, HashSet, hash_map};

use egui::{Key, Modifiers, Response, ScrollArea, Ui};

use crate::schematic::view::sheet_visibility::{self, SheetScope};
use crate::state::{Point, PortDirection, SavedOutputKind, SheetId};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::workbench::app_state::Model;
use crate::workbench::design::{DesignFeature, own_command_available};
use crate::workbench::framework::command_registry::ids;
use crate::workbench::framework::feature::Cx;
use crate::workbench::framework::requests::{FocusNavigatorSearch, ShowOnSchematic};
use crate::workbench::slots::DesignState;
use crate::workbench::slots::RunsState;
use crate::workbench::state::WorkbenchSession;
use rspice_design::connectivity::summary::DesignNet;
use rspice_design::connectivity::{deck_bit_name, display_bit_name};
use rspice_design::schematic::bus::BusNotation;
use rspice_design::schematic::selection::Selection;
use rspice_vocabulary::natural_order::natural_cmp;

use crate::simulation::placed_sources::Following;
use crate::workbench::design::commands::DesignCommand;
use crate::workbench::design_system::{PANEL_SECTION_H, WorkbenchIcon, elide_text};
use crate::workbench::docks::navigator::rail::{self, RailDisclosure, RailFold};
use crate::workbench::docks::navigator::{
    PanelSearchKeys, SCHEMATIC_NAV_LABEL_SIZE, SCHEMATIC_NAV_META_SIZE, SCHEMATIC_NAV_ROW_HEIGHT,
    empty_navigator_row, panel_search_keys, panel_search_keys_beside, row_context_menu,
    schematic_nav_row_indented_response, search_focus_requested,
};
use crate::workbench::state::Workspace;

mod find_matches;
pub mod hierarchy_tree;
pub(in crate::workbench) mod sheets;
pub mod shelf;
pub mod stimulus;
pub mod symbol;

#[cfg(any(test, feature = "test-support"))]
pub mod tests;

fn nav_row_indented_mono_response(
    ui: &mut Ui,
    icon: WorkbenchIcon,
    label: &str,
    selected: bool,
    meta: Option<&str>,
    level: usize,
) -> Response {
    schematic_nav_row_indented_response(ui, icon, label, selected, meta, level, true, false, false)
}

/// One object row of a rail that reads the whole design, with the occurrence
/// path in front of its reference.
///
/// The prefix is painted in the faint register the meta column uses and the
/// reference in the row's own, because they are two different claims: the
/// reference is the instance's name, and the path is where the run reaches it.
/// A row on the sheet in front of the reader carries no prefix at all — every
/// row would otherwise be `/`-prefixed to say nothing.
///
/// Its geometry is the navigator's own indented mono row, not a second
/// grammar: same height, same 33.5 px icon slot, same 47 px label column, same
/// right-aligned meta. What it adds is a second text run inside that one label
/// column, which the shared painter cannot express — it takes one string and
/// one colour.
struct OccurrenceObjectRow<'a> {
    icon: WorkbenchIcon,
    /// `/XAFE`, or `None` for a row of the occurrence being edited.
    occurrence: Option<&'a crate::state::InstancePath>,
    reference: &'a str,
    meta: &'a str,
    /// The meta states a condition rather than a count, so it is painted as
    /// one — the same flag the hierarchy tree's rows carry.
    alert: bool,
    selected: bool,
}

fn occurrence_object_row(ui: &mut Ui, row: OccurrenceObjectRow<'_>) -> Response {
    let t = Tokens::get(ui.ctx());
    // The design root already prints as `/`, so it is its own separator: a row
    // the reader reaches from inside a child master lists the root's supplies
    // as `/VDD` rather than `//VDD`.
    let prefix = row
        .occurrence
        .map(|occurrence| {
            let path = occurrence.to_string();
            if path.ends_with('/') {
                path
            } else {
                format!("{path}/")
            }
        })
        .unwrap_or_default();
    // The accessible name is the whole name: a screen reader given `V1` twice
    // is given no way to tell the two occurrences apart.
    let announced = format!("{prefix}{}", row.reference);
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), SCHEMATIC_NAV_ROW_HEIGHT),
        egui::Sense::click(),
    );
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::SelectableLabel,
            ui.is_enabled(),
            row.selected,
            announced.clone(),
        )
    });
    if row.selected || response.hovered() {
        ui.painter().rect_filled(
            rect,
            0.0,
            if row.selected {
                t.color.accent_dim
            } else {
                t.color.bg_hover
            },
        );
    }
    if row.selected {
        ui.painter().rect_filled(
            egui::Rect::from_min_max(
                rect.left_top(),
                egui::pos2(rect.left() + 2.0, rect.bottom()),
            ),
            0.0,
            t.color.accent,
        );
    }
    let indent = 14.0;
    row.icon.paint(
        ui.painter(),
        egui::Rect::from_center_size(
            egui::pos2(rect.left() + 33.5 + indent, rect.center().y),
            egui::Vec2::splat(15.0),
        ),
        if row.selected {
            t.color.text
        } else {
            t.color.text_dim
        },
    );
    let meta_color = if row.alert {
        t.color.warn
    } else {
        t.color.text_faint
    };
    let font = theme::mono(SCHEMATIC_NAV_LABEL_SIZE, FontWeight::Regular);
    let meta_font = theme::mono(SCHEMATIC_NAV_META_SIZE, FontWeight::Regular);
    let label_left = rect.left() + 47.0 + indent;
    // The row is named by its reference, so the reference reads whole and the
    // meta takes the room left beside it, elided. Sized the other way round, a
    // source's reading clipped its name to its first letter: `V1` read `V`
    // beside `V · DC / AC · 1V · transient drive`, with nothing to say so.
    let label_width = ui
        .painter()
        .layout_no_wrap(announced.clone(), font.clone(), t.color.text)
        .size()
        .x;
    let meta = elide_text(
        ui,
        row.meta,
        &meta_font,
        rect.right() - 14.0 - label_left - label_width,
    );
    let meta_width = ui
        .painter()
        .layout_no_wrap(meta.clone(), meta_font.clone(), meta_color)
        .size()
        .x;
    let label_right = rect.right() - 14.0 - meta_width;
    let painter = ui.painter().with_clip_rect(egui::Rect::from_x_y_ranges(
        label_left..=label_right.max(label_left),
        rect.y_range(),
    ));
    let prefix_width = if prefix.is_empty() {
        0.0
    } else {
        painter
            .text(
                egui::pos2(label_left, rect.center().y),
                egui::Align2::LEFT_CENTER,
                &prefix,
                font.clone(),
                t.color.text_faint,
            )
            .width()
    };
    painter.text(
        egui::pos2(label_left + prefix_width, rect.center().y),
        egui::Align2::LEFT_CENTER,
        row.reference,
        font,
        if row.selected {
            t.color.text
        } else {
            t.color.text_dim
        },
    );
    let elided = meta != row.meta;
    ui.painter().text(
        egui::pos2(rect.right() - 8.0, rect.center().y),
        egui::Align2::RIGHT_CENTER,
        meta,
        meta_font,
        meta_color,
    );
    theme::paint_focus_ring(ui, &response, rect);
    // The row draws itself at one level of indent, so it sits two levels under
    // the rail's band — the same place the nets and probes rails put theirs.
    rail::row(ui, &response, 2, None);
    if elided {
        response.on_hover_text(row.meta)
    } else {
        response
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesignNavigatorSection {
    /// Find's hits, above the rails while the search box holds text; see
    /// `find_matches`.
    Find,
    Masters,
    Occurrences,
    /// Drawn only for a drawing of more than one sheet; see
    /// [`sheets::sheets_section`].
    Sheets,
    Ports,
    /// Drawn only by a design that places one; see [`rf_port_section`].
    RfPorts,
    Nets,
    Stimuli,
    NamedSignals,
}

impl DesignNavigatorSection {
    /// The band's title, in the one spelling the section has.
    ///
    /// [`navigator_section_header`] derives the persisted disclosure id from
    /// this string, so a respelled title is not a copy edit — it orphans the
    /// flag every reader's fold state is filed under and reopens the section
    /// on them.
    pub fn title(self) -> &'static str {
        match self {
            Self::Find => "Find",
            Self::Masters => "Masters",
            Self::Occurrences => "Occurrences",
            Self::Sheets => "Sheets",
            Self::Ports => "Ports",
            Self::RfPorts => "RF ports",
            Self::Nets => "Nets",
            Self::Stimuli => "Stimuli",
            Self::NamedSignals => "Named signals",
        }
    }
}

pub const DESIGN_NAVIGATOR_SECTION_ORDER: [DesignNavigatorSection; 8] = [
    DesignNavigatorSection::Masters,
    DesignNavigatorSection::Occurrences,
    DesignNavigatorSection::Sheets,
    DesignNavigatorSection::Ports,
    DesignNavigatorSection::RfPorts,
    DesignNavigatorSection::Nets,
    DesignNavigatorSection::Stimuli,
    DesignNavigatorSection::NamedSignals,
];

pub(in crate::workbench) fn show(ui: &mut Ui, cx: &mut Cx<'_, DesignFeature>) {
    tabs(ui, cx.state);
    if cx.state.component_shelf_shown() {
        shelf::component_shelf(ui, cx);
    } else {
        navigator(ui, cx);
    }
}

fn tabs(ui: &mut Ui, design: &mut DesignState) {
    let t = Tokens::get(ui.ctx());
    let height = rspice_ui_kit::widgets::TAB_STRIP_H;
    let (rect, tablist_response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), height),
        egui::Sense::hover(),
    );
    ui.ctx()
        .accesskit_node_builder(tablist_response.id, |node| {
            node.set_role(egui::accesskit::Role::TabList);
            node.set_label("Design side panel");
        });
    ui.painter().hline(
        rect.x_range(),
        rect.bottom(),
        egui::Stroke::new(1.0, t.color.border),
    );
    // Each tab, with whether it is the component shelf's.
    let entries = [(false, "Navigator"), (true, "Component shelf")];
    let tab_ids = [
        ui.id().with(("design-panel-tab", 0)),
        ui.id().with(("design-panel-tab", 1)),
    ];
    // The two pages share the panel's width equally, edge to edge, so the
    // open page's underline meets the panel's edge on its side.
    let tab_width = rect.width() / entries.len() as f32;
    for (index, (shelf, label)) in entries.iter().copied().enumerate() {
        let tab_left = rect.left() + tab_width * index as f32;
        let tab_rect = egui::Rect::from_min_max(
            egui::pos2(tab_left, rect.top()),
            egui::pos2(tab_left + tab_width, rect.bottom()),
        );
        let response = ui.interact(tab_rect, tab_ids[index], egui::Sense::click());
        let selected = design.component_shelf_shown() == shelf;
        response.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::WidgetType::SelectableLabel,
                ui.is_enabled(),
                selected,
                label,
            )
        });
        ui.ctx().accesskit_node_builder(response.id, |node| {
            node.set_role(egui::accesskit::Role::Tab);
            node.set_label(label);
            node.set_selected(selected);
        });
        if response.hovered() {
            ui.painter().rect_filled(tab_rect, 0.0, t.color.bg_hover);
        }
        ui.painter().text(
            tab_rect.center(),
            egui::Align2::CENTER_CENTER,
            label,
            theme::sans(tokens::FS_1, FontWeight::Medium),
            if selected {
                t.color.text
            } else {
                t.color.text_dim
            },
        );
        if selected {
            ui.painter().rect_filled(
                tab_rect.with_min_y(tab_rect.bottom() - 2.0),
                0.0,
                t.color.accent,
            );
        }
        theme::paint_focus_ring(ui, &response, tab_rect);
        // The tab this frame brings forward, as whether it is the shelf's.
        let mut bring_forward = response.clicked().then_some(shelf);
        if response.has_focus() {
            let target = ui.input_mut(|input| {
                if input.consume_key(Modifiers::NONE, Key::ArrowLeft)
                    || input.consume_key(Modifiers::NONE, Key::ArrowRight)
                {
                    Some(1 - index)
                } else if input.consume_key(Modifiers::NONE, Key::Home) {
                    Some(0)
                } else if input.consume_key(Modifiers::NONE, Key::End) {
                    Some(entries.len() - 1)
                } else {
                    None
                }
            });
            if let Some(target) = target {
                bring_forward = Some(entries[target].0);
                ui.memory_mut(|memory| memory.request_focus(tab_ids[target]));
            }
        }
        match bring_forward {
            Some(true) => design.show_component_shelf(),
            Some(false) => design.show_navigator(),
            None => {}
        }
    }
}

pub fn navigator(ui: &mut Ui, cx: &mut Cx<'_, DesignFeature>) {
    // A cell view with one sheet has nothing to scope, so the control is
    // absent there rather than offered with a single meaningful position.
    let scope = sheet_visibility::multi_sheet_catalog(&*cx.model)
        .map(|_| sheet_visibility::sheet_scope(ui.ctx()));
    let (keys, chosen_scope) = navigator_search(ui, cx.wb, scope);
    let enter_rows = keys.rows;
    // Enter in the search box shows the next hit, Shift+Enter the one
    // before, and the box keeps the keyboard for the next press.
    if keys.submitted {
        let find = cx.wb.navigator_filter().trim().to_owned();
        let forward = !ui.input(|input| input.modifiers.shift);
        crate::workbench::app::dialogs::find_replace::step_hit(
            cx.state, cx.model, cx.wb, cx.runs, &find, forward,
        );
        cx.wb.outbox.push(FocusNavigatorSearch);
    }
    let (occurrence, master, can_ascend) = navigator_path(&cx.model.workspace);
    let t = Tokens::get(ui.ctx());
    let mut ascend = false;
    // At the design root the line reads "/ · lib/cell", which is the document
    // tab above it; the click it carries ascends to nothing. Below the root
    // the path is where the reader is and the click is how they leave.
    if can_ascend {
        let path_frame = egui::Frame::new()
            .fill(t.color.bg_inset)
            .inner_margin(egui::Margin::symmetric(10, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width().max(1.0));
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 3.0;
                    let occurrence_text = egui::RichText::new(&occurrence)
                        .font(theme::mono(tokens::FS_1, FontWeight::Medium))
                        .color(t.color.text);
                    let response = ui
                        .add(egui::Button::new(occurrence_text).frame(false))
                        .on_hover_text(DesignCommand::AscendHierarchy.declared_spec().label);
                    if response.clicked() {
                        ascend = true;
                    }
                    ui.label(
                        egui::RichText::new("\u{00b7}")
                            .font(theme::mono(tokens::FS_1, FontWeight::Regular))
                            .color(t.color.text_faint),
                    );
                    ui.label(
                        egui::RichText::new(&master)
                            .font(theme::mono(tokens::FS_1, FontWeight::Regular))
                            .color(t.color.text_dim),
                    );
                });
            });
        ui.painter().hline(
            path_frame.response.rect.x_range(),
            path_frame.response.rect.bottom(),
            egui::Stroke::new(1.0, t.color.border),
        );
    }
    if let Some(chosen) = chosen_scope {
        sheet_visibility::set_sheet_scope(ui.ctx(), chosen);
    }
    if ascend {
        cx.execute(DesignCommand::AscendHierarchy.key());
    }

    rail::open(ui.ctx());
    let mut folded = None;
    ScrollArea::vertical()
        .id_salt("workbench.design.navigator")
        .auto_shrink([false, true])
        .show(ui, |ui| {
            let found_nothing = find_matches::find_section(ui, cx);
            let mut listed = false;
            for section in DESIGN_NAVIGATOR_SECTION_ORDER {
                listed |= match section {
                    // Drawn above the rails, and only while there is a search.
                    DesignNavigatorSection::Find => false,
                    DesignNavigatorSection::Masters => {
                        hierarchy_tree::masters_section(ui, cx.state, cx.model, cx.wb, cx.runs)
                    }
                    DesignNavigatorSection::Occurrences => {
                        hierarchy_tree::occurrences_section(ui, cx)
                    }
                    DesignNavigatorSection::Sheets => sheets::sheets_section(ui, cx),
                    DesignNavigatorSection::Ports => port_section(ui, cx),
                    DesignNavigatorSection::RfPorts => rf_port_section(ui, cx),
                    DesignNavigatorSection::Nets => net_section(ui, cx),
                    DesignNavigatorSection::Stimuli => stimulus_section(ui, cx),
                    DesignNavigatorSection::NamedSignals => named_signal_section(ui, cx),
                };
            }
            // Every rail a filter empties is hidden, so where nothing matches
            // anywhere this line stands under Find's band, said once.
            if found_nothing && !listed {
                empty_navigator_row(ui, "No matches");
            }
            // Inside the scroll area and below the last row: the traversal
            // needs the whole rail before it can answer, and the row it lands
            // on has to be scrolled to by the area it sits in.
            folded = rail::traverse(ui, enter_rows);
        });
    // Applied after the rail is painted, exactly as a press on the caret is:
    // every row above was laid out against the position the tree held when the
    // frame began.
    if let Some(node) = folded {
        let workspace = cx.wb.workspace;
        cx.wb.navigator_trees.for_workspace(workspace).toggle(node);
    }
}

/// The navigator's location line: the occurrence the session is editing, the
/// library cell bound there, and whether a parent exists to ascend to.
///
/// The design root is implicit, so the occurrence names instances only and the
/// top sheet reads `/`. The master is a separate fact from the occurrence — one
/// cell is instantiated under many instance names — so it is named beside the
/// path instead of being folded into it.
fn navigator_path(workspace: &crate::state::ProjectWorkspace) -> (String, String, bool) {
    let master = format!(
        "{}/{}",
        workspace.content.active_view.library, workspace.content.active_view.cell
    );
    (
        workspace.content.occurrence_path().to_string(),
        master,
        workspace.content.hierarchy_stack.len() > 1,
    )
}

/// The navigator's sheet scope: whether the object rails below list the whole
/// cell view or only the sheet on screen.
///
/// It sits under the location line because it narrows what that location
/// means. The hierarchy above it is never scoped — masters, occurrences and
/// sheets describe the design's structure, which does not belong to one
/// sheet — so only the object rails change when this moves.
///
/// Returns the position chosen this frame, and nothing when it did not move.
/// The navigator's search row: the query, and on a cell view of several
/// sheets the scope its rails list beside it, as a drop-down at the field's
/// right end. Returns the keys the field handed on and the scope picked
/// this pass.
fn navigator_search(
    ui: &mut Ui,
    wb: &mut WorkbenchSession,
    scope: Option<SheetScope>,
) -> (PanelSearchKeys, Option<SheetScope>) {
    const ID: &str = "workbench.design.navigator.search";
    const PLACEHOLDER: &str = "Find instance, net or port…";
    // Beside the scope the field is too narrow at the panel's default width
    // for the whole hint, which would be cut to "Find instance, n…".
    const SCOPED_PLACEHOLDER: &str = "Find…";
    let workspace = wb.workspace;
    let mut focus = search_focus_requested::<FocusNavigatorSearch>(ui, &mut wb.outbox);
    let query = wb.navigator_trees.filter_mut(workspace);
    let Some(scope) = scope else {
        return (
            panel_search_keys(ui, query, ID, PLACEHOLDER, &mut focus),
            None,
        );
    };
    let options = SheetScope::OPTIONS.map(|option| option.label().to_owned());
    let width = rspice_ui_kit::widgets::select_width(ui, &options);
    let mut chosen = None;
    let keys =
        panel_search_keys_beside(ui, query, ID, SCOPED_PLACEHOLDER, &mut focus, width, |ui| {
            chosen = rspice_ui_kit::widgets::select(
                ui,
                "workbench.design.navigator.sheet-scope",
                "Sheets listed",
                scope.label(),
                &options,
                width,
            )
            .map(|index| SheetScope::OPTIONS[index]);
        });
    (keys, chosen.filter(|picked| *picked != scope))
}

/// A net is listed while any conductor or terminal it binds is in scope.
///
/// Membership is a property of an object, and a net is not one — it is what
/// the objects on a sheet add up to. A net crossing a sheet boundary therefore
/// stays listed on both sides rather than disappearing from the sheet that
/// only holds one end of it.
fn net_is_in_scope(model: &Model, scope: SheetScope, net: &DesignNet) -> bool {
    if scope == SheetScope::AllSheets {
        return true;
    }
    net.wire_ids
        .iter()
        .copied()
        .chain(net.terminals.iter().map(|terminal| terminal.component_id))
        .any(|id| sheet_visibility::object_is_in_scope(model, scope, id))
}

pub fn net_section(ui: &mut Ui, cx: &mut Cx<'_, DesignFeature>) -> bool {
    let scope = sheet_visibility::sheet_scope(ui.ctx());
    let query = normalized(cx.wb.navigator_filter());
    // The rail lists the nets the configured design has. When that design
    // does not resolve, the reason takes the list's place: a rail populated
    // from the editor buffer would offer conductors the run has no name for.
    let projection = match cx.model.design_projection_through_gesture() {
        Ok(projection) => projection,
        Err(error) => {
            if navigator_section_header(ui, DesignNavigatorSection::Nets, "\u{2014}") {
                empty_navigator_row(ui, &error.to_string());
            }
            return true;
        }
    };
    let buses = declared_buses(cx.model);
    // Which bus each bit's net belongs to, and where among its bits.
    let bits = buses
        .iter()
        .enumerate()
        .flat_map(|(bus, declared)| {
            declared
                .bits
                .iter()
                .enumerate()
                .map(move |(index, bit)| (bit.as_str(), (bus, index)))
        })
        .collect::<HashMap<_, _>>();
    let nets = super::inspector::viewed_nets(cx.model, &projection)
        .iter()
        .filter(|net| net_is_in_scope(cx.model, scope, net))
        .filter_map(|net| {
            // A bit is found by its bus's declaration and by the spelling
            // its row shows, as well as by its deck name.
            let bit = bits.get(net.name.to_ascii_lowercase().as_str()).copied();
            let bus = bit.map(|(bus, _)| &buses[bus]);
            let shown = bus.and_then(|bus| display_bit_name(&net.name, bus.notation));
            matches_query(
                &query,
                &[
                    net.name.as_str(),
                    net.class.keyword(),
                    net.domain.label(),
                    "net",
                    bus.map_or("", |bus| bus.label.as_str()),
                    shown.as_deref().unwrap_or(""),
                ],
            )
            .then(|| (net.clone(), bit))
        })
        .collect::<Vec<_>>();
    // While a filter is typed, a rail it empties is not drawn at all: one
    // line under Find says when nothing matches anywhere.
    if nets.is_empty() && !query.is_empty() {
        return false;
    }
    if !navigator_section_header(ui, DesignNavigatorSection::Nets, &nets.len().to_string()) {
        return true;
    }
    // An empty rail says so with the "0" on its band.
    if nets.is_empty() {
        return true;
    }
    // A declared bus is one row, standing where its first bit sorts, that
    // folds the nets its bits are, as Virtuoso's navigator lists a bus.
    let mut rows = Vec::new();
    let mut bus_rows = HashMap::new();
    for (net, bit) in nets {
        match bit {
            None => rows.push(NetRailRow::Net(net)),
            Some((bus, index)) => match bus_rows.entry(bus) {
                hash_map::Entry::Occupied(row) => {
                    if let NetRailRow::Bus(_, bits) = &mut rows[*row.get()] {
                        bits.push((index, net));
                    }
                }
                hash_map::Entry::Vacant(row) => {
                    row.insert(rows.len());
                    rows.push(NetRailRow::Bus(bus, vec![(index, net)]));
                }
            },
        }
    }
    for row in rows {
        match row {
            NetRailRow::Net(net) => net_row(ui, cx, net, 1, None),
            NetRailRow::Bus(bus, mut bits) => {
                bits.sort_by_key(|(index, _)| *index);
                bus_row(ui, cx, &buses[bus], bits.into_iter().map(|(_, net)| net));
            }
        }
    }
    true
}

/// One top-level row of the nets rail.
enum NetRailRow {
    Net(DesignNet),
    /// A declared bus, by its place in [`declared_buses`], with the nets of
    /// its bits that are listed, each by its place among the bus's bits.
    Bus(usize, Vec<(usize, DesignNet)>),
}

/// A bus the drawing in front declares (`DATA<3:0>`), however many of its
/// segments carry the declaration.
struct DeclaredBus {
    /// The declaration as it is written.
    label: String,
    notation: BusNotation,
    /// The segments drawn with it.
    segments: Vec<u64>,
    /// The deck names of its bits, in the order the declaration lists them,
    /// folded for case as net names compare.
    bits: Vec<String>,
}

/// Every bus the drawing in front declares, once per declaration.
fn declared_buses(model: &Model) -> Vec<DeclaredBus> {
    let mut buses: Vec<DeclaredBus> = Vec::new();
    let mut known = HashMap::<String, usize>::new();
    for bus in &model.schematic.document().buses {
        let Some(declaration) = &bus.declaration else {
            continue;
        };
        let label = declaration.to_string();
        match known.entry(label.to_ascii_lowercase()) {
            hash_map::Entry::Occupied(at) => buses[*at.get()].segments.push(bus.id),
            hash_map::Entry::Vacant(at) => {
                at.insert(buses.len());
                buses.push(DeclaredBus {
                    label,
                    notation: declaration.notation,
                    segments: vec![bus.id],
                    bits: declaration
                        .members()
                        .iter()
                        .map(|member| {
                            deck_bit_name(&declaration.name, member.index).to_ascii_lowercase()
                        })
                        .collect(),
                });
            }
        }
    }
    buses
}

/// One declared bus: its declaration and its width, with the nets its bits
/// are folded under it in its own spelling. A press selects the bus.
fn bus_row(
    ui: &mut Ui,
    cx: &mut Cx<'_, DesignFeature>,
    bus: &DeclaredBus,
    bits: impl Iterator<Item = DesignNet>,
) {
    let selection = &cx.model.schematic.session.editor.selection;
    let selected = selection.count() == bus.segments.len()
        && bus.segments.iter().all(|id| selection.has_bus(*id));
    let fold = ui.make_persistent_id(("navigator-bus", bus.label.to_ascii_lowercase()));
    let unfolded = ui.data_mut(|data| data.get_persisted::<bool>(fold).unwrap_or(false));
    let width = format!("[{}]", bus.bits.len());
    let rows = hierarchy_tree::tree_row(
        ui,
        hierarchy_tree::TreeRow {
            id: ui.id().with(("navigator-bus-row", bus.label.as_str())),
            level: 1,
            disclosure: Some(RailDisclosure {
                unfolded,
                fold: RailFold::Persisted(fold),
            }),
            icon: WorkbenchIcon::Bus,
            label: &bus.label,
            mono: true,
            meta: Some(&width),
            alert: false,
            announce_meta: true,
            selected,
            current: false,
        },
    );
    if rows.disclosure.is_some_and(|caret| caret.clicked()) {
        ui.data_mut(|data| data.insert_persisted(fold, !unfolded));
    }
    if unfolded {
        for net in bits {
            let shown = display_bit_name(&net.name, bus.notation);
            net_row(ui, cx, net, 2, shown.as_deref());
        }
    }
    if rows.row.clicked() {
        select_navigator_bus(cx, &bus.segments);
    }
}

/// Select the bus drawn as `segments`, centred where the sheet in view draws
/// it, or else on the sheet that does.
pub(super) fn select_navigator_bus(cx: &mut Cx<'_, DesignFeature>, segments: &[u64]) {
    let drawn = cx
        .model
        .schematic
        .document()
        .buses
        .iter()
        .filter(|bus| segments.contains(&bus.id))
        .filter_map(|bus| Some((bus.id, *bus.points.first()?)))
        .collect::<Vec<_>>();
    let place = match drawn
        .iter()
        .find(|(id, _)| sheet_visibility::object_is_on_active_sheet(cx.model, *id))
    {
        Some(&(_, point)) => Some((point, None)),
        None => drawn
            .first()
            .map(|&(id, point)| (point, sheet_drawing(cx.model, id))),
    };
    let Some((point, sheet)) = place else {
        return;
    };
    let mut selection = Selection::default();
    for id in segments {
        selection.select_bus(*id);
    }
    show_on_canvas(cx, sheet, point, selection);
}

/// One net of the rail at `level`, named `label` where its row spells it
/// otherwise than the deck: its pin count, and the pins on it folded under
/// it. A press selects the net; a pin row selects its part.
fn net_row(
    ui: &mut Ui,
    cx: &mut Cx<'_, DesignFeature>,
    net: DesignNet,
    level: usize,
    label: Option<&str>,
) {
    let selected = if navigator_net_selection_matches(cx.model, &net) {
        true
    } else if net.wire_ids.is_empty() {
        net.terminals.iter().any(|terminal| {
            cx.model
                .schematic
                .session
                .editor
                .selection
                .has_component(terminal.component_id)
        })
    } else {
        net.wire_ids.iter().copied().collect::<HashSet<_>>()
            == cx
                .model
                .schematic
                .session
                .editor
                .net_highlight
                .highlighted_wires
    };
    let connection_count = net.pin_count().to_string();
    let ground = net.class == rspice_design::connectivity::summary::NetClass::Ground;
    // A net row unfolds into the pins on it, as KiCad's net navigator
    // and Virtuoso's Navigator list a net's terminals.
    let fold = ui.make_persistent_id(("navigator-net", net.name.to_ascii_lowercase()));
    let unfolded = !net.terminals.is_empty()
        && ui.data_mut(|data| data.get_persisted::<bool>(fold).unwrap_or(false));
    let rows = hierarchy_tree::tree_row(
        ui,
        hierarchy_tree::TreeRow {
            id: ui.id().with(("navigator-net-row", net.name.as_str())),
            level,
            disclosure: (!net.terminals.is_empty()).then_some(RailDisclosure {
                unfolded,
                fold: RailFold::Persisted(fold),
            }),
            icon: if ground {
                WorkbenchIcon::Supply
            } else {
                WorkbenchIcon::Design
            },
            label: label.unwrap_or(&net.name),
            mono: true,
            meta: Some(if ground { "gnd" } else { &connection_count }),
            alert: false,
            announce_meta: true,
            selected,
            current: false,
        },
    );
    if rows.disclosure.is_some_and(|caret| caret.clicked()) {
        ui.data_mut(|data| data.insert_persisted(fold, !unfolded));
    }
    let response = rows.row.on_hover_text(net.domain.label());
    if unfolded {
        for terminal in &net.terminals {
            let pin = nav_row_indented_mono_response(
                ui,
                WorkbenchIcon::Pin,
                &terminal.reference,
                cx.model
                    .schematic
                    .session
                    .editor
                    .selection
                    .has_component(terminal.component_id),
                Some(&terminal.pin),
                level + 2,
            );
            if pin.clicked()
                && let Some(position) = cx
                    .model
                    .schematic
                    .document()
                    .components
                    .iter()
                    .find(|component| component.id == terminal.component_id)
                    .map(|component| component.pos)
            {
                show_navigator_component(cx, terminal.component_id, position);
            }
        }
    }
    if response.clicked() {
        select_navigator_design_net(cx, &net);
    }
    navigator_object_context_menu(
        &response,
        cx,
        NavigatorObject::Net {
            name: net.name,
            wire_ids: net.wire_ids,
            component_ids: net
                .terminals
                .iter()
                .map(|terminal| terminal.component_id)
                .collect(),
        },
    );
}

/// Where a net row takes the reader: the first of the net's labels, wires
/// and pins that the sheet in view draws, or else the first another sheet
/// draws, with that sheet. A net that crosses sheets stays on the sheet in
/// view where it is drawn there.
fn net_place(
    model: &Model,
    names: &[&str],
    wire_ids: &[u64],
    component_ids: &[u64],
) -> Option<(Point, Option<SheetId>)> {
    let document = model.schematic.document();
    let labels = document
        .net_labels
        .iter()
        .filter(|label| {
            names
                .iter()
                .any(|name| label.name.eq_ignore_ascii_case(name))
        })
        .map(|label| (label.id, label.pos));
    let wires = document
        .wires
        .iter()
        .filter(|wire| wire_ids.contains(&wire.id))
        .filter_map(|wire| Some((wire.id, wire.start()?)));
    let pins = document
        .components
        .iter()
        .filter(|component| component_ids.contains(&component.id))
        .map(|component| (component.id, component.pos));
    let candidates = labels.chain(wires).chain(pins).collect::<Vec<_>>();
    if let Some(&(_, point)) = candidates
        .iter()
        .find(|(id, _)| sheet_visibility::object_is_on_active_sheet(model, *id))
    {
        return Some((point, None));
    }
    let &(id, point) = candidates.first()?;
    Some((point, sheet_drawing(model, id)))
}

/// The sheet of the cell view in front that draws `object_id`; `None` where
/// the drawing has one sheet or no sheet claims the object.
fn sheet_drawing(model: &Model, object_id: u64) -> Option<SheetId> {
    model.multi_sheet_catalog()?.sheet_for_object(object_id)
}

/// Show an object of the cell view in front as a row's click does, through
/// the one route every "show me this" takes: its sheet forward, `selection`
/// in place of the old one, and the canvas centred on `point`.
fn show_on_canvas(
    cx: &mut Cx<'_, DesignFeature>,
    sheet: Option<SheetId>,
    point: Point,
    selection: Selection,
) -> bool {
    let cell_view = cx.model.workspace.content.active_schematic_reference();
    cx.state
        .navigation_parts(cx.model, cx.wb, cx.runs)
        .show_on_schematic(ShowOnSchematic {
            cell_view,
            sheet,
            point,
            selection,
        })
}

/// Select one part of the cell view in front, on its own sheet, centred.
fn show_navigator_component(cx: &mut Cx<'_, DesignFeature>, id: u64, position: Point) {
    let mut selection = Selection::default();
    selection.select_component(id);
    let sheet = sheet_drawing(cx.model, id);
    show_on_canvas(cx, sheet, position, selection);
}

/// One interface pin, as the ports rail lists it.
pub struct PortRow {
    component_id: u64,
    position: crate::state::Point,
    pub spec: crate::state::PortSpec,
    contract: crate::state::PortContract,
    /// Where the pin sits in the interface: the order the contract declares,
    /// or the document position that stands in for one until the typed editor
    /// rewrites it.
    order: usize,
    /// The document position, which breaks a tie between two pins declaring
    /// the same order.
    document_index: usize,
    /// Another pin of this cell carries the same name, folded for case.
    pub duplicated: bool,
}

impl PortRow {
    /// The meta column: the interface position, the direction declared there,
    /// and the conductors the pin carries when its name declares a vector.
    pub fn meta(&self) -> String {
        let mut meta = format!("#{} \u{00b7} {}", self.order, self.spec.direction.keyword());
        let width = self.spec.width();
        if width > 1 {
            meta.push_str(&format!(" \u{00b7} [{width}]"));
        }
        meta
    }

    /// The whole contract this pin declares, which the meta column has room
    /// for only the position and the direction of.
    pub fn tooltip(&self) -> String {
        let mut lines = vec![
            format!("{} \u{00b7} #{}", self.spec.name, self.order),
            format!(
                "{} \u{00b7} {} \u{00b7} {}",
                self.contract.direction.keyword(),
                self.contract.signal_type.keyword(),
                self.contract.discipline.keyword()
            ),
        ];
        let width = self.spec.width();
        if width > 1 {
            lines.push(format!("{width} conductors"));
        }
        let documentation = self.contract.documentation.trim();
        if !documentation.is_empty() {
            lines.push(documentation.to_owned());
        }
        if self.duplicated {
            lines.push(
                "This name is declared more than once, so the interface takes the first \
                 declaration and the rest add no pin"
                    .to_owned(),
            );
        }
        lines.join("\n")
    }
}

/// The pins the rail lists, in the order the interface declares them.
///
/// The sort key is `(netlist_order, document order)` — the key
/// [`crate::state::SchematicState::interface_ports`] sorts by — because that
/// order is the `.SUBCKT` port list and the node order of every instance of
/// this cell. A rail in document order would number the pins in an order no
/// deck has.
///
/// Duplicate names are counted over the whole cell rather than over the rows
/// that survive the scope and the filter: a repeated name is a fact about the
/// interface, and narrowing what is on screen does not un-declare it.
pub fn port_rows(model: &Model, scope: SheetScope, query: &str) -> Vec<PortRow> {
    let mut declared: BTreeMap<String, usize> = BTreeMap::new();
    for spec in model
        .schematic
        .document()
        .components
        .iter()
        .filter_map(crate::state::Component::port_spec)
    {
        *declared.entry(spec.name.to_ascii_lowercase()).or_default() += 1;
    }
    let mut rows = model
        .schematic
        .document()
        .components
        .iter()
        .enumerate()
        .filter_map(|(document_index, component)| {
            let spec = component.port_spec()?;
            let contract = component.port_contract()?;
            Some(PortRow {
                order: contract.netlist_order.unwrap_or(document_index + 1),
                duplicated: declared
                    .get(&spec.name.to_ascii_lowercase())
                    .is_some_and(|count| *count > 1),
                component_id: component.id,
                position: component.pos,
                document_index,
                spec,
                contract,
            })
        })
        .filter(|row| sheet_visibility::object_is_in_scope(model, scope, row.component_id))
        .filter(|row| {
            matches_query(
                query,
                &[
                    &row.spec.name,
                    row.spec.direction.keyword(),
                    &row.order.to_string(),
                    row.contract.discipline.keyword(),
                ],
            )
        })
        .collect::<Vec<_>>();
    rows.sort_by_key(|row| (row.order, row.document_index));
    rows
}

fn port_section(ui: &mut Ui, cx: &mut Cx<'_, DesignFeature>) -> bool {
    let scope = sheet_visibility::sheet_scope(ui.ctx());
    let query = normalized(cx.wb.navigator_filter());
    let ports = port_rows(cx.model, scope, &query);
    // While a filter is typed, a rail it empties is not drawn at all: one
    // line under Find says when nothing matches anywhere.
    if ports.is_empty() && !query.is_empty() {
        return false;
    }
    if !navigator_section_header(ui, DesignNavigatorSection::Ports, &ports.len().to_string()) {
        return true;
    }
    if ports.is_empty() {
        return true;
    }
    for port in ports {
        let icon = match port.spec.direction {
            PortDirection::In => WorkbenchIcon::ArrowRight,
            PortDirection::Out => WorkbenchIcon::ArrowLeft,
            PortDirection::Supply => WorkbenchIcon::Supply,
            PortDirection::InOut => WorkbenchIcon::Design,
        };
        let meta = port.meta();
        let response = hierarchy_tree::tree_row(
            ui,
            hierarchy_tree::TreeRow {
                id: ui.id().with(("navigator-port", port.component_id)),
                level: 1,
                disclosure: None,
                icon,
                label: port.spec.name.as_str(),
                mono: true,
                meta: Some(meta.as_str()),
                alert: port.duplicated,
                announce_meta: false,
                selected: cx
                    .model
                    .schematic
                    .session
                    .editor
                    .selection
                    .has_component(port.component_id),
                current: false,
            },
        )
        .row
        .on_hover_text(port.tooltip());
        if response.clicked() {
            show_navigator_component(cx, port.component_id, port.position);
        }
        navigator_object_context_menu(
            &response,
            cx,
            NavigatorObject::Component {
                id: port.component_id,
                label: port.spec.name,
                position: port.position,
            },
        );
    }
    true
}

// ------------------------------------------------- whole-design object rails

/// Every source the design places, joined from the two readings a rail owes
/// its reader.
///
/// - The occurrence in front of the reader is listed from the live editor
///   buffer, exactly as this rail always listed it. Uncommitted edits are in
///   it, and a cell view opened outside the configured hierarchy — a library
///   part being inspected — still has its own sources listed, which a
///   projection-only reading would take away.
/// - Every other occurrence comes from the frozen projection, tagged with the
///   path the run reaches it through. A source drawn inside a child master is
///   driven by the run, and this rail could not see it.
///
/// The active occurrence is dropped from the projection side rather than the
/// two readings deduplicated, because where two occurrences share the master
/// being edited only one of them is the sheet in front of the reader — and the
/// other is a row that has to stay.
pub fn whole_design_sources(model: &Model) -> Vec<crate::simulation::placed_sources::PlacedSource> {
    let plan = model.sim_setup.analysis_plan.as_ref();
    let stimulus_library = &model.workspace.content.stimulus_library;
    let data_root = model.workspace.content.project.data_root();
    let mut rows = crate::simulation::placed_sources::placed_sources(
        &model.schematic,
        stimulus_library,
        data_root,
        plan,
    );
    let Some(projection) = design_projection(model) else {
        return rows;
    };
    let active = model.workspace.content.occurrence_path();
    rows.extend(
        crate::simulation::placed_sources::design_sources(
            &model.library_manager,
            stimulus_library,
            data_root,
            &projection,
            plan,
        )
        .into_iter()
        .filter(|source| source.occurrence.as_ref() != Some(&active)),
    );
    rows
}

/// The same two readings for the RF-port rail.
fn whole_design_rf_ports(model: &Model) -> Vec<crate::simulation::placed_sources::PlacedRfPort> {
    let plan = model.sim_setup.analysis_plan.as_ref();
    let mut rows = crate::simulation::placed_sources::placed_rf_ports(&model.schematic, plan);
    let Some(projection) = design_projection(model) else {
        return rows;
    };
    let active = model.workspace.content.occurrence_path();
    rows.extend(
        crate::simulation::placed_sources::design_rf_ports(
            &model.library_manager,
            &model.workspace.content.stimulus_library,
            model.workspace.content.project.data_root(),
            &projection,
            plan,
        )
        .into_iter()
        .filter(|port| port.occurrence.as_ref() != Some(&active)),
    );
    // Re-sorted across the join: an `.sp` run indexes the flattened design by
    // port number, so a port of a child master belongs beside the root's port
    // of the same number rather than after every one of them.
    rows.sort_by(|a, b| {
        a.port_number
            .cmp(&b.port_number)
            .then_with(|| natural_cmp(&a.occurrence_label(), &b.occurrence_label()))
            .then_with(|| natural_cmp(&a.reference, &b.reference))
    });
    rows
}

/// The frozen projection, or `None` when the configured design does not
/// resolve.
///
/// The rails that join it to the editor's buffer state no error of their own:
/// the Nets rail above already puts the reason in the reader's way, and every
/// object rail repeating it would spend the panel on one sentence.
fn design_projection(
    model: &Model,
) -> Option<std::sync::Arc<crate::state::workspace::DesignProjection>> {
    model.design_projection_through_gesture().ok()
}

/// Whether a derived row is one the sheet scope can speak about.
///
/// Sheet scope narrows the active cell view to the sheet on screen. A row of
/// another occurrence is not on any sheet of that view, so it is outside the
/// control's authority by definition and stays listed at either position —
/// narrowing it away would make the scope control silently answer a question
/// about the hierarchy that it does not ask.
pub fn derived_row_is_in_scope(
    model: &Model,
    scope: SheetScope,
    occurrence: Option<&crate::state::InstancePath>,
    component_id: u64,
) -> bool {
    if occurrence.is_some_and(|occurrence| *occurrence != model.workspace.content.occurrence_path())
    {
        return true;
    }
    sheet_visibility::object_is_in_scope(model, scope, component_id)
}

/// The occurrence a derived row is drawn in, when that is not the one on
/// screen. `None` means the row stands on the sheet in front of the reader.
pub fn row_is_elsewhere<'a>(
    model: &Model,
    occurrence: Option<&'a crate::state::InstancePath>,
) -> Option<&'a crate::state::InstancePath> {
    occurrence.filter(|occurrence| **occurrence != model.workspace.content.occurrence_path())
}

/// Show placed instance `component_id` of `occurrence`, however deep it is
/// drawn: the descent a row of this rail makes, for every other list that
/// names an instance below the sheet on screen.
pub fn show_placed_in_occurrence(
    cx: &mut Cx<'_, DesignFeature>,
    occurrence: &crate::state::InstancePath,
    component_id: u64,
) {
    descend_to_placed(cx.state, cx.model, cx.wb, cx.runs, occurrence, component_id);
}

/// Land the session on the occurrence a row names, then select and centre the
/// instance it names there.
///
/// The descent is the hierarchy tree's own, so a click here and a click on the
/// occurrence row that owns it end in the same place: ascend to the shared
/// prefix, descend the rest, never part of the way. The selection is applied
/// only once the session is actually standing on that occurrence, because a
/// component id is unique inside one buffer and repeats across them — applying
/// it to a failed descent would select whatever the sheet on screen happened to
/// carry under that id.
///
/// The position is read after the descent rather than carried from the
/// projection: a materialized buffer translates its components onto per-sheet
/// offsets, so the projection's coordinates are not the ones the canvas is
/// about to be centred in.
fn descend_to_placed(
    design: &mut DesignState,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    runs: &RunsState,
    occurrence: &crate::state::InstancePath,
    component_id: u64,
) {
    hierarchy_tree::open_occurrence(design, model, wb, runs, occurrence);
    if model.workspace.content.occurrence_path() != *occurrence {
        return;
    }
    let Some(position) = model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == component_id)
        .map(|component| component.pos)
    else {
        return;
    };
    model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(component_id);
    model.schematic.session.editor.net_highlight.clear();
    model.schematic.session.editor.center_request = Some(position);
}

/// Every RF port the design places, in the order an S-parameter matrix indexes
/// them.
///
/// A rail of its own rather than rows among the interface pins above, because
/// the two answer different questions: an interface pin is a name the enclosing
/// deck binds by position, and an RF port is a Z0 termination an `.sp` run
/// addresses by number. One rail stating both would have to drop the number,
/// which is the only thing that tells two ports apart.
///
/// The band is absent from a design that places no port at all — not empty,
/// absent. Every other rail here answers about something every design has;
/// a permanent empty band would spend a row of a narrow rail, on every sheet
/// that is not an RF testbench, to say that a device the design never used is
/// still unused.
///
/// The list is resolved before the band is drawn, which is the one order that
/// can decide the question: whether a port is placed is a fact about the
/// design, and the scope control and the filter narrow what is *shown* rather
/// than what exists. A rail that asked the filtered list would vanish the
/// moment a reader typed a query that missed it.
fn rf_port_section(ui: &mut Ui, cx: &mut Cx<'_, DesignFeature>) -> bool {
    let ports = whole_design_rf_ports(cx.model);
    if ports.is_empty() {
        return false;
    }
    // Counted over every placed port for the same reason the ports rail counts
    // repeated pin names over the whole cell: two ports claiming one number is
    // a fact about the design, and narrowing the rail to one sheet does not
    // un-claim it.
    let collisions = crate::simulation::placed_sources::duplicate_port_numbers(&ports);
    let scope = sheet_visibility::sheet_scope(ui.ctx());
    let query = normalized(cx.wb.navigator_filter());
    let listed = ports
        .into_iter()
        .filter(|port| {
            derived_row_is_in_scope(cx.model, scope, port.occurrence.as_ref(), port.component_id)
        })
        .filter(|port| {
            let number = port.port_number.to_string();
            let occurrence = port.occurrence_label();
            matches_query(
                &query,
                &[
                    port.reference.as_str(),
                    "rf",
                    "port",
                    number.as_str(),
                    port.z0.as_str(),
                    occurrence.as_str(),
                ],
            )
        })
        .collect::<Vec<_>>();

    // While a filter is typed, a rail it empties is not drawn at all: one
    // line under Find says when nothing matches anywhere.
    if listed.is_empty() && !query.is_empty() {
        return false;
    }
    if !navigator_section_header(
        ui,
        DesignNavigatorSection::RfPorts,
        &listed.len().to_string(),
    ) {
        return true;
    }
    if listed.is_empty() {
        empty_navigator_row(ui, "No RF ports on this sheet");
        return true;
    }
    let mut descend = None;
    for port in listed {
        let collides = collisions.contains(&port.port_number);
        let meta = rf_port_meta(&port);
        let elsewhere = row_is_elsewhere(cx.model, port.occurrence.as_ref());
        let response = occurrence_object_row(
            ui,
            OccurrenceObjectRow {
                // A coaxial face rather than a signal direction: the interface
                // pins in the rail above take the arrows, and a port carries no
                // direction of its own — an `.sp` run drives and measures every
                // one of them.
                icon: WorkbenchIcon::Target,
                occurrence: elsewhere,
                reference: port.reference.as_str(),
                meta: meta.as_str(),
                alert: collides,
                selected: elsewhere.is_none()
                    && cx
                        .model
                        .schematic
                        .session
                        .editor
                        .selection
                        .has_component(port.component_id),
            },
        )
        .on_hover_text(rf_port_tooltip(&port, collides, elsewhere));
        if let Some(occurrence) = elsewhere {
            if response.clicked() {
                descend = Some((occurrence.clone(), port.component_id));
            }
            continue;
        }
        match placed_object(cx.model, port.component_id, &port.reference) {
            Some(object) => {
                if response.clicked() {
                    select_navigator_object(cx, &object);
                }
                navigator_object_context_menu(&response, cx, object);
            }
            None => {
                if response.clicked() {
                    cx.model
                        .schematic
                        .session
                        .editor
                        .selection
                        .select_only_component(port.component_id);
                    cx.model.schematic.session.editor.net_highlight.clear();
                    cx.model.schematic.session.editor.center_request = None;
                }
            }
        }
    }
    // Applied after the rail is painted, because the descent replaces the
    // active document and every row above it was laid out against the one it
    // replaces.
    if let Some((occurrence, component_id)) = descend {
        descend_to_placed(
            cx.state,
            cx.model,
            cx.wb,
            cx.runs,
            &occurrence,
            component_id,
        );
    }
    true
}

/// The meta column: the number an S-parameter run addresses this port by, the
/// impedance it presents, what it does behind that impedance, and who reads it.
///
/// `Z0 50` rather than `50 Ω`, and not because the unit is obvious: this column
/// is set in the bundled mono face, which carries no `Ω`, so the unit sign would
/// paint a missing-glyph box in the shipped app while every test here passed.
/// `Z0` is also the spelling [`crate::simulation::placed_sources::PlacedRfPort::summary`]
/// already carries into the studio's Excitations page, so the two surfaces name
/// the quantity the same way.
pub fn rf_port_meta(port: &crate::simulation::placed_sources::PlacedRfPort) -> String {
    // Run-scoped, exactly as the Stimuli rail counts it: a disabled
    // instance is not in the run this plan would dispatch.
    let reading: Vec<_> = port
        .consumers
        .iter()
        .filter(|consumer| consumer.reads())
        .collect();
    let readers = match reading.len() {
        // Stated rather than flagged, and in the studio page's own words. A
        // port no `.sp` run indexes is still terminating the design, which is
        // not the case the Stimuli rail's `no reader` was written for —
        // calling every termination in a time-domain testbench a finding is how
        // a rail stops being read.
        0 => "unused".to_owned(),
        1 => reading[0].role.to_owned(),
        count => format!("{count} analyses"),
    };
    let mut meta = format!("#{}", port.port_number);
    if !port.z0.is_empty() {
        meta.push_str(&format!(" \u{00b7} Z0 {}", port.z0));
    }
    meta.push_str(&format!(
        " \u{00b7} {} \u{00b7} {readers}",
        port.mode.label()
    ));
    meta
}

/// The full reading of one RF port: what it presents, the terminals it sits
/// across, and every analysis that indexes it.
///
/// A collision is named last and names its own number, because the reader's
/// next action is to open the other port carrying it — and the meta column has
/// room to paint the row as a hazard but not to say what the hazard is.
pub fn rf_port_tooltip(
    port: &crate::simulation::placed_sources::PlacedRfPort,
    collides: bool,
    elsewhere: Option<&crate::state::InstancePath>,
) -> String {
    let mut lines = vec![format!("{} \u{00b7} {}", port.reference, port.summary())];
    if let Some(occurrence) = elsewhere {
        lines.push(format!("Drawn in {occurrence} \u{00b7} click to open it"));
    }
    if !port.nets.is_empty() {
        lines.push(port.nets.join(" \u{2192} "));
    }
    if port.consumers.is_empty() {
        lines.push("No S-parameter analysis in this test reads this port".to_owned());
    } else {
        for consumer in &port.consumers {
            lines.push(format!(
                "{} \u{00b7} {}{}",
                consumer.analysis,
                consumer.role,
                if consumer.reads() {
                    ""
                } else {
                    " \u{00b7} disabled"
                }
            ));
        }
    }
    if collides {
        lines.push(format!(
            "Port number {} is claimed by more than one placed port, and an S-parameter run \
             addresses a port by its number",
            port.port_number
        ));
    }
    lines.join("\n")
}

/// Every independent source the design places, the stimulus each one follows,
/// and what the plan reads each one as.
///
/// A follower's row names its stimulus where a local source states its
/// waveform: the name is what the reader recognizes and what the Stimulus
/// Library lists, and the waveform it stands for is in the hover. A follower
/// of a stimulus the project no longer has is marked, because it drives
/// nothing.
///
/// The row worth finding is the one with no reader: a source that is drawn,
/// will be netlisted, that no analysis in the plan names, and that none of the
/// plan's whole-design analyses reads either. Stating the reader count in the
/// row itself is what makes that visible without opening anything, so the count
/// is never elided.
///
/// The design rather than the sheet, because a run flattens the hierarchy: a
/// source drawn inside a child master drives this circuit and this rail could
/// not see it, so the root of every hierarchical design read as one that places
/// nothing. Those rows carry the occurrence path in front of the reference and
/// descend to it when clicked; see [`whole_design_sources`] for the two
/// readings they are joined from.
///
/// A source is an instance like any other row in these rails, so it carries the
/// same object menu: the rail that could select a source but not open, rename
/// or find it was the one rail whose rows answered to the pointer alone. The
/// menu is offered only on the rows of the occurrence being edited, exactly as
/// the hierarchy tree offers it only where its commands can act.
pub fn stimulus_section(ui: &mut Ui, cx: &mut Cx<'_, DesignFeature>) -> bool {
    let scope = sheet_visibility::sheet_scope(ui.ctx());
    let query = normalized(cx.wb.navigator_filter());
    let sources = whole_design_sources(cx.model)
        .into_iter()
        .filter(|source| {
            derived_row_is_in_scope(
                cx.model,
                scope,
                source.occurrence.as_ref(),
                source.component_id,
            )
        })
        .filter(|source| {
            let occurrence = source.occurrence_label();
            let figure = source.key_figure.to_string();
            let follows = match &source.follows {
                Following::Stimulus { name, .. } => name.as_str(),
                Following::Nothing | Following::Missing => "",
            };
            matches_query(
                &query,
                &[
                    source.reference.as_str(),
                    source.family,
                    source.keyword.unwrap_or_default(),
                    figure.as_str(),
                    follows,
                    "stimulus",
                    occurrence.as_str(),
                ],
            )
        })
        .collect::<Vec<_>>();

    // While a filter is typed, a rail it empties is not drawn at all: one
    // line under Find says when nothing matches anywhere.
    if sources.is_empty() && !query.is_empty() {
        return false;
    }
    if !navigator_section_header(
        ui,
        DesignNavigatorSection::Stimuli,
        &sources.len().to_string(),
    ) {
        return true;
    }
    if sources.is_empty() {
        return true;
    }
    let mut descend = None;
    for source in sources {
        // Run-scoped, exactly as the studio's Excitations page counts it: a
        // disabled instance is not in the run this plan would dispatch.
        let reading: Vec<_> = source.reading_consumers().collect();
        let readers = match reading.len() {
            0 => "no reader".to_owned(),
            1 => reading[0].role.to_owned(),
            count => format!("{count} analyses"),
        };
        let drive = match &source.follows {
            Following::Stimulus { name, .. } => name.clone(),
            Following::Missing => "deleted stimulus".to_owned(),
            Following::Nothing => source.summary(),
        };
        let meta = format!("{} \u{00b7} {drive} \u{00b7} {readers}", source.quantity());
        let elsewhere = row_is_elsewhere(cx.model, source.occurrence.as_ref());
        let response = occurrence_object_row(
            ui,
            OccurrenceObjectRow {
                icon: WorkbenchIcon::ArrowRight,
                occurrence: elsewhere,
                reference: source.reference.as_str(),
                meta: meta.as_str(),
                alert: source.follows == Following::Missing,
                selected: elsewhere.is_none()
                    && cx
                        .model
                        .schematic
                        .session
                        .editor
                        .selection
                        .has_component(source.component_id),
            },
        )
        .on_hover_text(source_tooltip(&source, elsewhere));
        if let Some(occurrence) = elsewhere {
            if response.clicked() {
                descend = Some((occurrence.clone(), source.component_id));
            }
            continue;
        }
        match placed_object(cx.model, source.component_id, &source.reference) {
            Some(object) => {
                if response.clicked() {
                    select_navigator_object(cx, &object);
                }
                navigator_object_context_menu(&response, cx, object);
            }
            None => {
                if response.clicked() {
                    cx.model
                        .schematic
                        .session
                        .editor
                        .selection
                        .select_only_component(source.component_id);
                    cx.model.schematic.session.editor.net_highlight.clear();
                    cx.model.schematic.session.editor.center_request = None;
                }
            }
        }
    }
    // Applied after the rail is painted; see the same line in
    // [`rf_port_section`].
    if let Some((occurrence, component_id)) = descend {
        descend_to_placed(
            cx.state,
            cx.model,
            cx.wb,
            cx.runs,
            &occurrence,
            component_id,
        );
    }
    true
}

/// The design object one derived row — a source, an RF port — stands for.
///
/// Every command the shared menu carries acts on a placed object, so a row
/// whose instance the sheet no longer holds stands for nothing: it is still
/// listed, still selectable, and offered no menu rather than a menu of dead
/// entries.
///
/// Asked by component id rather than by the row that carries it, because the
/// rails that need this answer read different derivations and the question is
/// the same one every time: a row states a reference, and the menu acts on the
/// instance that reference was taken from.
pub fn placed_object(model: &Model, component_id: u64, reference: &str) -> Option<NavigatorObject> {
    let position = model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == component_id)
        .map(|component| component.pos)?;
    Some(NavigatorObject::Component {
        id: component_id,
        label: reference.to_owned(),
        position,
    })
}

/// The full reading of one source: what drives it, where it is drawn, its
/// terminals, and every analysis that names it with the part it plays there.
fn source_tooltip(
    source: &crate::simulation::placed_sources::PlacedSource,
    elsewhere: Option<&crate::state::InstancePath>,
) -> String {
    let mut lines = vec![format!(
        "{} \u{00b7} {}",
        source.reference,
        source.summary()
    )];
    match &source.follows {
        Following::Stimulus { name, .. } => lines.push(format!("Follows the stimulus {name}")),
        Following::Missing => lines.push(
            "Follows a stimulus this project no longer has, so it drives nothing. Use another \
             stimulus on it, or choose Make local copy in its menu to give it its own default \
             values."
                .to_owned(),
        ),
        Following::Nothing => {}
    }
    if let Some(occurrence) = elsewhere {
        lines.push(format!("Drawn in {occurrence} \u{00b7} click to open it"));
    }
    if !source.nets.is_empty() {
        lines.push(source.nets.join(" \u{2192} "));
    }
    if source.consumers.is_empty() {
        lines.push(
            "No analysis in the test names this source, and none reads every source".to_owned(),
        );
    } else {
        for consumer in &source.consumers {
            lines.push(format!(
                "{} \u{00b7} {}{}",
                consumer.analysis,
                consumer.role,
                if consumer.reads() {
                    ""
                } else {
                    " \u{00b7} disabled"
                }
            ));
        }
    }
    lines.join("\n")
}

/// The saved probes this plan reads, which is what "named signal" means once
/// the Stimuli section above owns every placed source.
///
/// This section used to list the sources too, so a drawing with eight sources
/// carried each of them twice in one rail -- once under Stimuli with its
/// reader count, and once here saying only "source". The second listing said
/// strictly less than the first.
fn named_signal_section(ui: &mut Ui, cx: &mut Cx<'_, DesignFeature>) -> bool {
    let query = normalized(cx.wb.navigator_filter());
    // A saved output belongs to the run plan rather than to a sheet, so the
    // sheet scope has nothing to say about it and it is listed either way.
    let probes = cx
        .model
        .sim_setup
        .analysis_plan
        .as_ref()
        .and_then(|plan| cx.model.workspace.content.plan_data(plan.id()))
        .map(|payload| {
            payload
                .saved_outputs
                .iter()
                .filter(|output| output.kind() == SavedOutputKind::RawVoltageOrCurrent)
                .filter(|output| {
                    matches_query(
                        &query,
                        &[
                            output.name.as_str(),
                            output.source_expression.as_str(),
                            "probe",
                        ],
                    )
                })
                .map(|output| (output.name.clone(), output.source_expression.clone()))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    // While a filter is typed, a rail it empties is not drawn at all: one
    // line under Find says when nothing matches anywhere.
    if probes.is_empty() && !query.is_empty() {
        return false;
    }
    if !navigator_section_header(
        ui,
        DesignNavigatorSection::NamedSignals,
        &probes.len().to_string(),
    ) {
        return true;
    }
    if probes.is_empty() {
        return true;
    }
    for (name, expression) in probes {
        // No meta: the rail lists probes and nothing else, so the word on
        // every row of it says nothing the band has not.
        let response =
            nav_row_indented_mono_response(ui, WorkbenchIcon::ArrowLeft, &name, false, None, 1);
        if response.clicked() {
            reveal_probe_expression(cx, &name, &expression);
        }
        navigator_object_context_menu(
            &response,
            cx,
            NavigatorObject::SavedOutput { name, expression },
        );
    }
    true
}

/// Show where a named signal's row probes: the net or part, selected on the
/// sheet that draws it. A probe placed inside a block names its signal by
/// the engine's path through it, `V(x1.n1)`, so the row first descends to
/// the occurrence the design draws for that block, as a Results row shows a
/// signal read there. What has no one place on the drawing opens its row in
/// the test's outputs, and a notice says why.
fn reveal_probe_expression(cx: &mut Cx<'_, DesignFeature>, name: &str, expression: &str) {
    if let Some(scope) = cx.model.signal_read_elsewhere(expression) {
        let drawn = cx
            .model
            .workspace
            .design_projection(
                &cx.model.library_manager,
                &cx.model.workspace.content.active_view,
                &cx.model.schematic,
            )
            .ok()
            .and_then(|projection| {
                projection
                    .plan()
                    .engine_occurrence(&scope)
                    .map(|occurrence| occurrence.instance_path().clone())
            });
        let Some(drawn) = drawn else {
            outputs_instead(
                cx,
                name,
                &format!("it is read inside {scope}, which this design does not draw"),
            );
            return;
        };
        hierarchy_tree::open_occurrence(cx.state, cx.model, cx.wb, cx.runs, &drawn);
        if !cx
            .model
            .workspace
            .content
            .occurrence_path()
            .same_engine_scope(&scope)
        {
            cx.wb.prompt_warning(format!(
                "{drawn} could not be opened, so {name} cannot be shown there."
            ));
            return;
        }
    }
    let Some(target) = raw_probe_target(expression) else {
        outputs_instead(cx, name, "it is not one net or part");
        return;
    };
    // The occurrence in front is the scope the signal is read in, so each
    // name it gives is local to this sheet once that scope is off it.
    let occurrence = cx.model.workspace.content.occurrence_path();
    let local = |address: &str| match rspice_vocabulary::hierarchy_path::ProbeTarget::parse(address)
    {
        Ok(target) if target.scope.same_engine_scope(&occurrence) => target.leaf,
        _ => address.to_owned(),
    };

    match target {
        RawProbeTarget::Current(device) => {
            // The engine's name for the part, `RC4` for a resistor drawn C4,
            // or the drawing's own.
            let device = local(device);
            let Some(component) =
                cx.model
                    .schematic
                    .document()
                    .components
                    .iter()
                    .find(|component| {
                        component.name.eq_ignore_ascii_case(&device)
                            || component
                                .engine_element_name()
                                .eq_ignore_ascii_case(&device)
                    })
            else {
                outputs_instead(cx, name, &format!("this sheet draws no part {device}"));
                return;
            };
            let (id, position) = (component.id, component.pos);
            show_navigator_component(cx, id, position);
        }
        RawProbeTarget::Voltage { positive, negative } => {
            let resolved = cx.model.workspace.design_projection(
                &cx.model.library_manager,
                &cx.model.workspace.content.active_view,
                &cx.model.schematic,
            );
            let projection = match resolved {
                Ok(projection) => projection,
                Err(error) => {
                    outputs_instead(cx, name, &error.to_string());
                    return;
                }
            };
            let nets = rspice_design::connectivity::summary::projection_nets(
                cx.model.library_manager.catalog(),
                &projection,
                &cx.model.workspace.content.active_view.key(),
            );
            let requested = std::iter::once(positive)
                .chain(negative)
                .map(local)
                .collect::<Vec<_>>();
            let found = requested
                .iter()
                .map(|wanted| {
                    nets.iter()
                        .find(|net| net.name.eq_ignore_ascii_case(wanted))
                        .ok_or(wanted)
                })
                .collect::<Result<Vec<_>, _>>();
            let resolved = match found {
                Ok(resolved) => resolved,
                Err(missing) => {
                    outputs_instead(cx, name, &format!("this sheet draws no net {missing}"));
                    return;
                }
            };
            let names = resolved
                .iter()
                .map(|net| net.name.as_str())
                .collect::<Vec<_>>();
            let wire_ids =
                sorted_unique(resolved.iter().flat_map(|net| net.wire_ids.iter().copied()));
            let component_ids = sorted_unique(
                resolved
                    .iter()
                    .flat_map(|net| net.terminals.iter().map(|terminal| terminal.component_id)),
            );
            select_navigator_net(cx, &names, &wire_ids, &component_ids);
        }
    }
}

/// Open the test's outputs on a row the drawing cannot show, saying `why`
/// once the page is open.
fn outputs_instead(cx: &mut Cx<'_, DesignFeature>, name: &str, why: &str) {
    open_outputs(cx);
    cx.wb
        .outbox
        .push(crate::workbench::framework::requests::PromptAfterCommands(
            format!("{name} is shown in the test's outputs: {why}."),
        ));
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NavigatorObject {
    Component {
        id: u64,
        label: String,
        position: crate::state::Point,
    },
    Net {
        name: String,
        wire_ids: Vec<u64>,
        component_ids: Vec<u64>,
    },
    SavedOutput {
        name: String,
        expression: String,
    },
}

impl NavigatorObject {
    /// What the row calls the object, for a menu item that names it.
    fn name(&self) -> &str {
        match self {
            Self::Component { label, .. }
            | Self::Net { name: label, .. }
            | Self::SavedOutput { name: label, .. } => label,
        }
    }
}

fn select_navigator_object(cx: &mut Cx<'_, DesignFeature>, object: &NavigatorObject) {
    match object {
        NavigatorObject::Component { id, position, .. } => {
            show_navigator_component(cx, *id, *position);
        }
        NavigatorObject::Net {
            name,
            wire_ids,
            component_ids,
        } => select_navigator_net(cx, &[name.as_str()], wire_ids, component_ids),
        NavigatorObject::SavedOutput { name, expression } => {
            reveal_probe_expression(cx, name, expression);
        }
    }
}

fn select_navigator_design_net(cx: &mut Cx<'_, DesignFeature>, net: &DesignNet) {
    let component_ids = net
        .terminals
        .iter()
        .map(|terminal| terminal.component_id)
        .collect::<Vec<_>>();
    select_navigator_net(cx, &[net.name.as_str()], &net.wire_ids, &component_ids);
}

/// Select the nets `names` name, on the sheet that draws them, and light
/// them: their wires, or their pins where they have no wire. One net is lit
/// as that net, so the rails can tell its row; a difference of two is lit
/// as the wires alone.
fn select_navigator_net(
    cx: &mut Cx<'_, DesignFeature>,
    names: &[&str],
    wire_ids: &[u64],
    component_ids: &[u64],
) {
    let mut selection = Selection::default();
    for wire_id in wire_ids {
        selection.select_wire(*wire_id);
    }
    if wire_ids.is_empty() {
        for component_id in component_ids {
            selection.select_component(*component_id);
        }
    }
    match net_place(cx.model, names, wire_ids, component_ids) {
        Some((point, sheet)) => {
            if !show_on_canvas(cx, sheet, point, selection) {
                return;
            }
        }
        // A net nothing draws has nowhere to go; it is still selected.
        None => {
            let editor = &mut cx.model.schematic.session.editor;
            editor.selection = selection;
            editor.center_request = None;
        }
    }
    let wires = wire_ids.iter().copied().collect();
    let highlight = &mut cx.model.schematic.session.editor.net_highlight;
    match names {
        [name] => highlight.highlight_named_wires(*name, wires),
        _ => highlight.highlight_wires(wires),
    }
}

fn sorted_unique(values: impl IntoIterator<Item = u64>) -> Vec<u64> {
    let mut values = values.into_iter().collect::<Vec<_>>();
    values.sort_unstable();
    values.dedup();
    values
}

pub fn navigator_net_selection_matches(model: &Model, net: &DesignNet) -> bool {
    if !model
        .schematic
        .session
        .editor
        .net_highlight
        .selected_net_name
        .as_deref()
        .is_some_and(|name| name.eq_ignore_ascii_case(&net.name))
        || model
            .schematic
            .session
            .editor
            .net_highlight
            .highlighted_wires
            != net.wire_ids.iter().copied().collect()
    {
        return false;
    }

    let wire_ids = sorted_unique(net.wire_ids.iter().copied());
    let component_ids = sorted_unique(net.terminals.iter().map(|terminal| terminal.component_id));
    let concrete = &model.schematic.session.editor.selection;
    let no_other_classes = concrete.wire_segments.is_empty()
        && concrete.wire_vertices.is_empty()
        && concrete.junctions.is_empty()
        && concrete.buses.is_empty()
        && concrete.bus_taps.is_empty()
        && concrete.net_labels.is_empty()
        && concrete.design_notes.is_empty()
        && concrete.documentation_shapes.is_empty();
    no_other_classes
        && concrete.wires.iter().copied().collect::<HashSet<_>>()
            == wire_ids.iter().copied().collect()
        && if wire_ids.is_empty() {
            concrete.components.iter().copied().collect::<HashSet<_>>()
                == component_ids.iter().copied().collect()
        } else {
            concrete.components.is_empty()
        }
}

/// Whether the navigator may draw a row's menu this pass: one is open, or
/// this pass's input opens one (a secondary click, a touch held past a
/// click, or Shift+F10 on the focused row). Only a row's menu reads the
/// dispatcher's answer for Show in netlist, so the shell takes the answers
/// for the navigator's context only then.
pub fn row_menu_may_show(ctx: &egui::Context) -> bool {
    if egui::Popup::is_any_open(ctx) {
        return true;
    }
    let max_click_duration = ctx.options(|options| options.input_options.max_click_duration);
    ctx.input(|input| {
        let held = input.any_touches()
            && input.pointer.primary_down()
            && input
                .pointer
                .press_start_time()
                .is_some_and(|start| input.time - start > max_click_duration);
        input.pointer.secondary_clicked() || held || input.key_pressed(Key::F10)
    })
}

fn navigator_object_context_menu(
    response: &Response,
    cx: &mut Cx<'_, DesignFeature>,
    object: NavigatorObject,
) {
    let (popup, keyboard_open) = row_context_menu(response);
    if response.secondary_clicked() || keyboard_open {
        select_navigator_object(cx, &object);
    }
    popup.show(|ui| {
        // No caption and no summary: the reader right-clicked the row the
        // menu is about, and it is still under the pointer.
        if ui.button("Open").clicked() {
            select_navigator_object(cx, &object);
            match &object {
                NavigatorObject::Component { id, .. }
                    if crate::workbench::app::hierarchy_master_for_component(cx.model, *id)
                        .is_some() =>
                {
                    cx.state
                        .navigation_parts(cx.model, cx.wb, cx.runs)
                        .open_selected_instance_master();
                }
                NavigatorObject::Component { .. }
                    if own_command_available(cx, DesignCommand::ObjectProperties) =>
                {
                    cx.execute(DesignCommand::ObjectProperties.key());
                }
                NavigatorObject::Net { .. }
                | NavigatorObject::SavedOutput { .. }
                | NavigatorObject::Component { .. } => {}
            }
            ui.close();
        }
        let properties = ui.add_enabled(
            own_command_available(cx, DesignCommand::ObjectProperties),
            egui::Button::new("Properties…"),
        );
        if properties.clicked() {
            cx.execute(DesignCommand::ObjectProperties.key());
            ui.close();
        }
        let rename = ui.add_enabled(
            own_command_available(cx, DesignCommand::RenameSelection),
            egui::Button::new("Rename…"),
        );
        if rename.clicked() {
            cx.execute(DesignCommand::RenameSelection.key());
            ui.close();
        }
        // Only an instance emits a deck card, so the row that is not one
        // never offers the jump rather than offering a permanently dead one.
        if matches!(object, NavigatorObject::Component { .. }) {
            let show_in_netlist = ui.add_enabled(
                cx.foreign_available(ids::SHOW_IN_NETLIST),
                egui::Button::new("Show in netlist"),
            );
            if show_in_netlist.clicked() {
                cx.execute(ids::SHOW_IN_NETLIST);
                ui.close();
            }
            source_verbs(ui, cx);
        }
        ui.separator();
        if ui.button(format!("Filter by {}", object.name())).clicked() {
            find_navigator_object_references(cx.state, cx.wb, &object);
            ui.close();
        }
    });
}

/// The stimulus verbs of a placed source's row, as the drawing's menu offers
/// them for the same selection: a verb that could never apply is left out,
/// and one that cannot act now is drawn off and says why.
fn source_verbs(ui: &mut Ui, cx: &mut Cx<'_, DesignFeature>) {
    use crate::workbench::app::actions::stimulus::on_source::{self, SourceVerb};
    let verbs = [
        (SourceVerb::Use, DesignCommand::UseStimulusOnSource),
        (SourceVerb::Open, DesignCommand::OpenSourceStimulus),
        (
            SourceVerb::MakeLocalCopy,
            DesignCommand::MakeSourceLocalCopy,
        ),
        (SourceVerb::Save, DesignCommand::SaveSourceAsStimulus),
    ];
    let offered: Vec<_> = verbs
        .into_iter()
        .filter(|(verb, _)| on_source::offered(*verb, cx.model))
        .collect();
    if offered.is_empty() {
        return;
    }
    ui.separator();
    for (verb, command) in offered {
        let row = ui.add_enabled(
            own_command_available(cx, command),
            egui::Button::new(command.declared_spec().label),
        );
        let row = match on_source::refusal(verb, cx.model) {
            Some(refusal) => row.on_disabled_hover_text(refusal.sentence()),
            None => row,
        };
        if row.clicked() {
            cx.execute(command.key());
            ui.close();
        }
    }
}

/// Raise the navigator's search over the object the row names, already
/// filtering by it. The workspace is activated first because the route
/// transition restores that workspace's saved dock layout.
pub fn find_navigator_object_references(
    design: &mut DesignState,
    wb: &mut WorkbenchSession,
    object: &NavigatorObject,
) {
    let name = match object {
        NavigatorObject::Component { label: name, .. }
        | NavigatorObject::Net { name, .. }
        | NavigatorObject::SavedOutput { name, .. } => name.clone(),
    };
    wb.activate(Workspace::Design);
    *wb.navigator_trees.filter_mut(Workspace::Design) = name;
    wb.navigator_visible = true;
    design.show_navigator();
    wb.outbox.push(FocusNavigatorSearch);
}

/// Open Simulate's Outputs page, which lists the test's outputs with what
/// the shown run read of each: where a probe the drawing cannot show is
/// found.
fn open_outputs(cx: &mut Cx<'_, DesignFeature>) {
    cx.execute(ids::SIMULATION_OUTPUTS);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RawProbeTarget<'a> {
    Voltage {
        positive: &'a str,
        negative: Option<&'a str>,
    },
    Current(&'a str),
}

fn raw_probe_target(expression: &str) -> Option<RawProbeTarget<'_>> {
    let expression = expression.trim();
    let open = expression.find('(')?;
    let function = expression[..open].trim();
    let body = expression.get(open + 1..)?.strip_suffix(')')?.trim();
    let arguments = body.split(',').map(str::trim).collect::<Vec<_>>();
    if arguments.iter().any(|argument| argument.is_empty()) {
        return None;
    }
    if function.eq_ignore_ascii_case("V") && matches!(arguments.len(), 1 | 2) {
        return Some(RawProbeTarget::Voltage {
            positive: arguments[0],
            negative: arguments.get(1).copied(),
        });
    }
    if function.eq_ignore_ascii_case("I") && arguments.len() == 1 {
        return Some(RawProbeTarget::Current(arguments[0]));
    }
    None
}

/// One rail's band: what the section is called, how many rows it stands over,
/// and whether those rows are painted at all. Returns the disclosure position.
///
/// The caret is the control, so it states the position it is in rather than
/// pointing down over a section that cannot fold. A section is open until a
/// reader folds it, and the position is held per title so a rail folded in one
/// frame is folded in the next.
///
/// The count is the section's own and is stated whether or not the section is
/// open: a folded rail that hid how much it holds would be a worse answer than
/// the rows it replaced.
///
/// `egui::CollapsingHeader` is refused here for the same reason the shelf's
/// own group row refuses it — its stock geometry is not this band.
fn navigator_section_header(ui: &mut Ui, section: DesignNavigatorSection, count: &str) -> bool {
    let title = section.title();
    let t = Tokens::get(ui.ctx());
    let id = ui.make_persistent_id(("navigator-section", title));
    let mut open = ui.data_mut(|data| data.get_persisted::<bool>(id).unwrap_or(true));
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), PANEL_SECTION_H),
        egui::Sense::click(),
    );
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), title)
    });
    // Before the caret is drawn, so the band paints the position this frame
    // returns rather than the one the press just left.
    if response.clicked() {
        open = !open;
        ui.data_mut(|data| data.insert_persisted(id, open));
    }
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_expanded(open);
    });
    ui.painter().rect_filled(
        rect,
        0.0,
        egui::Color32::from_rgba_unmultiplied(
            t.color.bg_panel_2.r(),
            t.color.bg_panel_2.g(),
            t.color.bg_panel_2.b(),
            204,
        ),
    );
    if response.hovered() {
        ui.painter().rect_filled(rect, 0.0, t.color.bg_hover);
    }
    let caret = if open {
        WorkbenchIcon::ChevronDown
    } else {
        WorkbenchIcon::ChevronRight
    };
    caret.paint(
        ui.painter(),
        egui::Rect::from_center_size(
            egui::pos2(rect.left() + 15.0, rect.center().y),
            egui::vec2(12.0, 12.0),
        ),
        t.color.text_dim,
    );
    let title_job = egui::text::LayoutJob::single_section(
        title.to_owned(),
        egui::TextFormat {
            font_id: theme::sans(tokens::FS_2, FontWeight::SemiBold),
            color: t.color.text_dim,
            ..Default::default()
        },
    );
    let title_galley = ui.fonts_mut(|fonts| fonts.layout_job(title_job));
    ui.painter().galley(
        egui::pos2(
            rect.left() + 26.0,
            rect.center().y - title_galley.size().y * 0.5,
        ),
        title_galley,
        t.color.text_dim,
    );
    let count_galley = ui.painter().layout_no_wrap(
        count.to_owned(),
        theme::mono(tokens::FS_0, FontWeight::Medium),
        t.color.text_dim,
    );
    let count_x = rect.right() - 10.0 - count_galley.size().x;
    ui.painter().galley(
        egui::pos2(count_x, rect.center().y - count_galley.size().y * 0.5),
        count_galley,
        t.color.text_dim,
    );
    theme::paint_focus_ring(ui, &response, rect);
    // The band is the rail's own root row: Left climbs out to it from every
    // row below, and folds it once there.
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

fn normalized(value: &str) -> String {
    value.trim().to_ascii_lowercase()
}

fn matches_query(query: &str, values: &[&str]) -> bool {
    query.is_empty()
        || values
            .iter()
            .any(|value| value.to_ascii_lowercase().contains(query))
}
