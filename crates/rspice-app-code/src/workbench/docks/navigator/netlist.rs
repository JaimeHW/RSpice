//! The netlist navigator: outline, diff, and source mapping.
//!
//! The outline is projected from the canonical netlist document rather than
//! from the editor buffer, so what it lists is what would actually be
//! simulated. Source mapping resolves a line back to the include and directive
//! that produced it, which is the only way a generated line can be traced to
//! the deck an engineer wrote.
//!
//! Every category the outline parser produces is reachable exactly once. The
//! five an engineer navigates constantly become disclosable structure groups
//! whose children are the declarations themselves; the remaining seven are
//! counted in the semantic index and jump to their first card. A category that
//! appeared in neither would be something the deck states and the navigator
//! hides.

use std::collections::BTreeSet;

use super::*;
use egui::{Response, ScrollArea, Ui};
use rspice_ui_kit::arranged::Noted as _;

use crate::state::OutlineEntry;
use crate::state::{OutlineSection, OutlineSectionKind};
use crate::ui::panels::{WorkbenchIcon, section_header};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::workbench::docks::navigator::rail::{LongRail, RowKeys};
use crate::workbench::documents::netlist_document::language::{
    NetlistProjectIndex, ProjectSearchFile, ProjectSourceLocation,
};
use crate::workbench::documents::netlist_document::{
    DiffLine, NetlistDocumentState, NetlistRoot, diff_lines,
};
use crate::workbench::documents::source_editing::SourceEditingState;
use crate::workbench::{MessageCatalog, MessageId};
use rspice_app_runs::workbench::slots::runs::RunsState;
use rspice_app_state::workbench::app_state::model::Model;

mod decks;
mod lib_sections;
mod measured;

/// Width reserved for a disclosure caret. Root and include rows leave it
/// empty so their icons line up with the groups' rather than sliding left.
const NETLIST_OUTLINE_CARET_COLUMN: f32 = 13.0;
const NETLIST_OUTLINE_CARET_SIZE: f32 = 9.0;
/// How far each level of the outline sits in from the one above: one caret
/// column, so a child's caret sits under the start of its parent's label,
/// and a row that does not open lines its label up with the labels of the
/// rows beside it that do.
const NETLIST_OUTLINE_LEVEL_STEP: f32 = NETLIST_OUTLINE_CARET_COLUMN;

/// What the Netlist page's outline reads, and writes in place: the model,
/// the runs, the netlist editor's and the Verilog-A editor's state, the
/// outline groups the reader collapsed, the include tabs the reader opened,
/// the navigator's filter and the message catalogue.
pub(crate) struct NetlistNavigator<'a> {
    pub(crate) model: &'a mut Model,
    pub(crate) runs: &'a RunsState,
    pub(crate) netlist: &'a mut NetlistDocumentState,
    pub(crate) source_editing: &'a mut SourceEditingState,
    pub(crate) outline_collapsed: &'a mut BTreeSet<OutlineSectionKind>,
    pub(crate) open_documents:
        &'a mut std::collections::HashSet<crate::workbench::state::WorkspaceDocumentId>,
    /// Whether a build of the Generated netlist is under way.
    pub(crate) building: bool,
    pub(crate) filter: &'a str,
    pub(crate) messages: MessageCatalog,
}

/// A `.lib` card pointed at another section: the source the rewrite was
/// made from, the rewritten source, the include it edits (none for the
/// deck itself) and the line reporting it once committed.
#[derive(Debug)]
pub(crate) struct LibSectionRewrite {
    pub(crate) dependency: Option<String>,
    pub(crate) original: String,
    pub(crate) replacement: String,
    pub(crate) selected: String,
}

/// What the outline asked of the whole application once it had drawn.
#[derive(Debug, Default)]
pub(crate) struct NetlistNavigatorAsked {
    /// The last line the outline has to say.
    pub(crate) prompt: Option<String>,
    /// What a row's press failed at: the notice's title, and why.
    pub(crate) failure: Option<(String, String)>,
    /// The deck a Decks row asks for, and its name: it opens once any
    /// unsaved work in the open deck is answered for.
    pub(crate) open_deck: Option<(crate::state::DeckId, String)>,
    /// The list's Generated netlist row was pressed: its tab opens again
    /// if it was closed, and comes to the front.
    pub(crate) open_generated: bool,
    /// A command the list's header asked for: New deck or Open deck.
    pub(crate) command: Option<crate::workbench::code::commands::SourceCommand>,
    /// The deck a row's menu asked to remove from the project.
    pub(crate) remove_deck: Option<crate::state::DeckId>,
    /// The folder a deck row's menu asked to show in the file manager.
    pub(crate) show_in_folder: Option<std::path::PathBuf>,
    /// The cell view an include row opens in Design.
    pub(crate) open_in_design: Option<crate::state::CellViewRef>,
    /// The library section a card was rewritten to.
    pub(crate) use_section: Option<LibSectionRewrite>,
}

/// The left panel of the Netlist page: the Netlists list over the outline
/// of the netlist in front.
pub(in crate::workbench) fn netlist(
    ui: &mut Ui,
    parts: &mut NetlistNavigator<'_>,
) -> NetlistNavigatorAsked {
    decks::panel(ui, parts)
}

/// The outline of the netlist in front, under the header the panel draws
/// for it: nothing when no netlist is open or the deck's file is missing,
/// which the header says.
fn outline(ui: &mut Ui, parts: &mut NetlistNavigator<'_>) -> NetlistNavigatorAsked {
    let mut asked = NetlistNavigatorAsked::default();
    if parts.netlist.shows_nothing() {
        return asked;
    }
    if parts.netlist.front.is_comparison() {
        netlist_diff(ui, parts);
        return asked;
    }
    if crate::workbench::documents::deck_files::reading_in_front(parts.netlist) {
        reading_outline(ui, parts, true);
        return asked;
    }
    if crate::workbench::documents::deck_files::missing_deck_in_front(parts.model, parts.netlist)
        .is_some()
    {
        return asked;
    }
    if parts.netlist.shown_language_off() {
        reading_outline(ui, parts, false);
        return asked;
    }
    let messages = parts.messages;
    let Some(index) = crate::workbench::documents::netlist_document::visible_source_index_in(
        ui.ctx(),
        parts.model,
        parts.netlist,
    ) else {
        reading_outline(ui, parts, true);
        return asked;
    };
    lib_sections::refresh(parts.model, parts.netlist, parts.source_editing);
    let projection = kept_projection(
        ui.ctx(),
        &index,
        ProjectionInputs {
            collapsed: parts.outline_collapsed.clone(),
            includes: retained_include_facts(
                parts.model,
                parts.netlist,
                parts.source_editing,
                messages,
            ),
            messages,
        },
    );
    let project_index = crate::workbench::documents::netlist_document::language::project_index_in(
        ui.ctx(),
        parts.model,
        parts.netlist,
    );
    // A query finds names and lines in every file of the deck in place of
    // the outline, worked out once for each query and index.
    let query = NetlistNavigatorQuery::new(parts.filter);
    let search = (!query.is_empty()).then(|| {
        project_index
            .as_ref()
            .map(|index| kept_search(ui.ctx(), index, &query, messages))
    });
    let front_root = parts.netlist.front.root_kind();
    let front_include = parts.netlist.front.include().map(str::to_owned);
    let active_line = parts.netlist.cursor_line.saturating_add(1);
    let height = outline_row_height(ui);
    // What the reader opened beneath the rows, and what that shows, worked
    // out when either or the index changes, never walked ahead.
    let open_id = open_rows_id(parts.netlist);
    let open = ui
        .ctx()
        .data(|data| data.get_temp::<OpenRows>(open_id))
        .unwrap_or_default();
    let opened = kept_opened(
        ui.ctx(),
        &projection,
        &index,
        project_index.as_ref(),
        &open,
        front_include.as_deref(),
        messages,
    );
    let measured = measured::by_last_run(ui.ctx(), parts.model, parts.netlist, parts.runs);
    let mut toggle_open = None;
    let mut toggle_include = None;

    let mut goto = None;
    let mut goto_project_location = None;
    let mut toggled = None;
    let mut include_folders = false;
    let mut open_include = None;
    let mut open_in_design = None;
    let mut use_section = None;
    // A section rewrite edits the authored card, so a generated or snapshot
    // document offers the choice and states why it cannot take it rather than
    // hiding what the library declares.
    let source_editable =
        crate::workbench::documents::netlist_document::active_netlist_source_is_editable_in(
            parts.model,
            parts.netlist,
        );

    let rail_id = egui::Id::new("workbench.netlist.navigator.rows");
    ScrollArea::vertical()
        .id_salt("workbench.netlist.navigator")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let mut rail = LongRail::open(ui, rail_id);

            // A search lists what it finds, file by file, the deck's first.
            if let Some(search) = &search {
                match search.as_deref().map(Vec::as_slice) {
                    None => muted(ui, &messages.text(MessageId::NetlistReadingText)),
                    Some([]) => muted(ui, &messages.text(MessageId::NetlistNavigatorNoMatches)),
                    Some(files) => {
                        for file in files {
                            section_header(ui, &file.name, Some(&file.hits.len().to_string()));
                            rail.rows(
                                ui,
                                height,
                                file.hits.len(),
                                |_| 0,
                                |ui, position, _| {
                                    let hit = &file.hits[position];
                                    let here = hit.location.root == front_root
                                        && hit.location.dependency_identity == front_include
                                        && hit.location.line == active_line;
                                    // Under its file's heading where a
                                    // declaration sits under its group.
                                    let response = netlist_outline_row(
                                        ui,
                                        OutlineRowVisual {
                                            label: &hit.label,
                                            meta: (!hit.meta.is_empty())
                                                .then_some(hit.meta.as_str()),
                                            meta_tone: None,
                                            icon: None,
                                            shape: NetlistOutlineRowShape::Found,
                                            selected: here,
                                            enabled: true,
                                            height,
                                            hover: None,
                                            path: false,
                                        },
                                    );
                                    if response.clicked() {
                                        goto_project_location = Some(hit.location.clone());
                                    }
                                    response
                                },
                            );
                        }
                    }
                }
                rail.close(ui);
                return;
            }

            for group in &projection.groups {
                rail.rows(
                    ui,
                    height,
                    1,
                    |_| 0,
                    |ui, _, keys| {
                        let response = outline_group_row(ui, group, &index, active_line, height);
                        if response.clicked() || keys.fold(group.expanded) {
                            toggled = Some(group.section);
                        }
                        response
                    },
                );
                if !group.expanded {
                    continue;
                }
                let instances = group.row.kind == NetlistNavigatorRowKind::Instances;
                let beneath: &[(usize, Vec<NestedRow>)] =
                    if instances { &opened.instances } else { &[] };
                let count =
                    group.row_count() + beneath.iter().map(|(_, rows)| rows.len()).sum::<usize>();
                let level = move |position| match placed(beneath, position) {
                    Placed::Beneath(row) => row.depth + 1,
                    Placed::Own(_) => 1,
                };
                rail.rows(ui, height, count, level, |ui, position, keys| {
                    let child = match placed(beneath, position) {
                        Placed::Beneath(row) => {
                            let (response, pressed) = nested_row(
                                ui,
                                row,
                                front_root,
                                front_include.as_deref(),
                                active_line,
                                height,
                                keys,
                            );
                            match pressed {
                                Some(NestedPress::Caret) => toggle_open = Some(row.path.clone()),
                                Some(NestedPress::Row) => {
                                    goto_project_location = Some(row.location.clone());
                                }
                                None => {}
                            }
                            return response;
                        }
                        // Declarations are named as they are drawn. A flat
                        // deck declares tens of thousands of devices and a
                        // frame shows forty of them.
                        Placed::Own(position) => group.child(position, &index),
                    };
                    let Some(child) = child else {
                        return ui.allocate_response(
                            egui::vec2(ui.available_width(), height),
                            egui::Sense::hover(),
                        );
                    };
                    // An `X` row opens into its subcircuit's instances.
                    let opening = (instances
                        && child.label.starts_with(['X', 'x'])
                        && project_index.as_ref().is_some_and(|project| {
                            project
                                .subcircuit_of(front_include.as_deref(), child.line, &child.label)
                                .is_some()
                        }))
                    .then(|| open.instances.contains(&child.label.to_ascii_lowercase()));
                    let shape = opening.map_or(NetlistOutlineRowShape::Child, |open| {
                        NetlistOutlineRowShape::Nested {
                            depth: 0,
                            open: Some(open),
                        }
                    });
                    // A measurement says what the deck's last run read.
                    let read = (group.section == OutlineSectionKind::Measurements)
                        .then(|| measured.as_ref()?.row(&child.label, messages))
                        .flatten();
                    let response = netlist_outline_row(
                        ui,
                        OutlineRowVisual {
                            label: &child.label,
                            meta: read
                                .as_ref()
                                .map(|read| read.meta.as_str())
                                .or(child.meta.as_deref()),
                            meta_tone: read
                                .as_ref()
                                .filter(|read| read.failed)
                                .map(|_| Tokens::get(ui.ctx()).color.warn),
                            icon: None,
                            shape,
                            selected: child.contains_line(active_line),
                            enabled: true,
                            height,
                            hover: read.as_ref().map(|read| read.hover.as_str()),
                            path: false,
                        },
                    );
                    if let Some(open) = opening {
                        ui.ctx().accesskit_node_builder(response.id, |node| {
                            node.set_expanded(open);
                        });
                    }
                    if opening
                        .is_some_and(|open| keys.fold(open) || pressed_caret(&response, shape))
                    {
                        toggle_open = Some(child.label.to_ascii_lowercase());
                    } else if response.clicked() {
                        goto = Some(child.line);
                    }
                    response
                });
            }

            if !projection.include_rows.is_empty() {
                // Includes is a group as the others are: its count, or what
                // is wrong with its files, and each row opens into what its
                // file defines.
                let dependency_status = netlist_dependency_status(parts.model, parts.netlist)
                    .map(|id| messages.text(id));
                let expanded = !parts
                    .outline_collapsed
                    .contains(&OutlineSectionKind::Dependencies);
                let count = projection.include_rows.len().to_string();
                rail.rows(
                    ui,
                    height,
                    1,
                    |_| 0,
                    |ui, _, keys| {
                        let response = netlist_outline_row(
                            ui,
                            OutlineRowVisual {
                                label: &messages.text(MessageId::NetlistNavigatorIncludes),
                                meta: Some(dependency_status.as_deref().unwrap_or(&count)),
                                meta_tone: dependency_status
                                    .as_ref()
                                    .map(|_| Tokens::get(ui.ctx()).color.warn),
                                icon: Some(netlist_outline_icon(NetlistNavigatorRowKind::Include)),
                                shape: NetlistOutlineRowShape::Group { expanded },
                                selected: !expanded
                                    && projection
                                        .include_rows
                                        .iter()
                                        .any(|row| row.contains_line(active_line)),
                                enabled: true,
                                height,
                                hover: None,
                                path: false,
                            },
                        );
                        ui.ctx().accesskit_node_builder(response.id, |node| {
                            node.set_expanded(expanded);
                        });
                        if response.clicked() || keys.fold(expanded) {
                            toggled = Some(OutlineSectionKind::Dependencies);
                        }
                        // The folders the includes are searched in are set from
                        // their heading's menu, as from the File menu, on a deck.
                        if crate::workbench::app::dialogs::source_document::generated_deck_refusal(
                            parts.model,
                            parts.netlist,
                        )
                        .is_none()
                        {
                            let (popup, _) =
                                crate::workbench::docks::navigator::row_context_menu(&response);
                            popup.show(|ui| {
                                if ui
                                    .button(messages.text(MessageId::NetlistIncludeFoldersAction))
                                    .clicked()
                                {
                                    include_folders = true;
                                    ui.close();
                                }
                            });
                        }
                        response
                    },
                );
                for (position, row) in projection
                    .include_rows
                    .iter()
                    .enumerate()
                    .filter(|_| expanded)
                {
                    // A `.veriloga` card naming a cell view's module is that
                    // view's source: the row names the view and opens its tab
                    // in Design, the one place a module is edited.
                    if let Some(reference) =
                        crate::workbench::documents::source_editing::veriloga_dependency_view(
                            &parts.model.workspace,
                            &row.label,
                        )
                    {
                        let action = messages.text(MessageId::VerilogAOpenInDesign);
                        // Named the way its Design tab is, so the 312 px dock
                        // keeps the view's name beside the action.
                        let label = format!(
                            "{} \u{00b7} {}",
                            reference.cell,
                            crate::state::ViewType::VerilogA.caption_for(&reference.view)
                        );
                        let hover =
                            format!("{action}: {}\n{}", reference.display_path(), row.label);
                        rail.rows(
                            ui,
                            height,
                            1,
                            |_| 1,
                            |ui, _, _| {
                                let response = netlist_outline_row(
                                    ui,
                                    OutlineRowVisual {
                                        label: &label,
                                        meta: Some(&action),
                                        meta_tone: Some(Tokens::get(ui.ctx()).color.accent),
                                        icon: None,
                                        shape: NetlistOutlineRowShape::Child,
                                        selected: row.contains_line(active_line),
                                        enabled: true,
                                        height,
                                        hover: Some(&hover),
                                        path: false,
                                    },
                                );
                                if response.clicked() {
                                    open_in_design = Some(reference.clone());
                                }
                                response
                            },
                        );
                        continue;
                    }
                    // A sectioned library's row ends in its section's select,
                    // which states the bound section in the meta's place; a
                    // warning keeps its place beside it.
                    let selector = row
                        .sections
                        .as_ref()
                        .map(|_| section_selector_width(ui.available_width()));
                    let opening = row.file.as_ref().map(|_| {
                        row.target_line
                            .is_some_and(|line| open.includes.contains(&line))
                    });
                    let shape = opening.map_or(NetlistOutlineRowShape::Child, |open| {
                        NetlistOutlineRowShape::Nested {
                            depth: 0,
                            open: Some(open),
                        }
                    });
                    let enabled = row.target_line.is_some() && row.refusal.is_none();
                    let mut show = |ui: &mut Ui, keys: &mut RowKeys| {
                        let response = netlist_outline_row_beside(
                            ui,
                            OutlineRowVisual {
                                label: &row.label,
                                meta: row
                                    .meta
                                    .as_deref()
                                    .filter(|_| selector.is_none() || row.shadowed),
                                meta_tone: row.shadowed.then(|| Tokens::get(ui.ctx()).color.warn),
                                icon: None,
                                shape,
                                selected: row.contains_line(active_line),
                                enabled,
                                height,
                                hover: row.tooltip.as_deref(),
                                path: true,
                            },
                            selector.map_or(0.0, |width| width + NETLIST_OUTLINE_ICON_GAP),
                        );
                        if let (Some(choice), Some(width)) = (row.sections.as_ref(), selector) {
                            section_selector(
                                ui,
                                &response,
                                width,
                                row,
                                source_editable,
                                messages,
                                &mut use_section,
                            );
                            section_choice_menu(
                                &response,
                                choice,
                                source_editable,
                                messages,
                                &mut use_section,
                            );
                        }
                        if let Some(open) = opening {
                            ui.ctx().accesskit_node_builder(response.id, |node| {
                                node.set_expanded(open);
                            });
                        }
                        if opening
                            .is_some_and(|open| keys.fold(open) || pressed_caret(&response, shape))
                        {
                            toggle_include = row.target_line;
                        } else if response.clicked() {
                            open_include = Some(row.label.clone());
                        }
                        response
                    };
                    // A row that opens nothing takes no keyboard.
                    if enabled {
                        rail.rows(ui, height, 1, |_| 1, |ui, _, keys| show(ui, keys));
                    } else {
                        let _ = show(ui, &mut RowKeys::default());
                    }
                    let beneath = opened
                        .includes
                        .iter()
                        .find(|(at, _)| *at == position)
                        .map_or(&[][..], |(_, rows)| rows.as_slice());
                    // A library defines thousands of names and a frame shows
                    // forty of them.
                    let level = move |at: usize| beneath[at].depth + 1;
                    rail.rows(ui, height, beneath.len(), level, |ui, at, keys| {
                        let nested = &beneath[at];
                        let (response, pressed) = nested_row(
                            ui,
                            nested,
                            front_root,
                            front_include.as_deref(),
                            active_line,
                            height,
                            keys,
                        );
                        if let Some(NestedPress::Row) = pressed {
                            goto_project_location = Some(nested.location.clone());
                        }
                        response
                    });
                }
            }
            rail.close(ui);
        })
        .noted(ui.ctx());

    if let Some(section) = toggled {
        // Collapsing is stored, expanding clears the store, so the default for
        // a category the engineer has never touched stays "disclosed".
        let collapsed = &mut *parts.outline_collapsed;
        if !collapsed.remove(&section) {
            collapsed.insert(section);
        }
    }
    if let Some(path) = toggle_open {
        // A row closed closes what was open beneath it: opening it again
        // opens one level.
        let mut open = open.clone();
        if open.instances.remove(&path) {
            let beneath = format!("{path}/");
            open.instances.retain(|kept| !kept.starts_with(&beneath));
        } else {
            open.instances.insert(path);
        }
        ui.ctx().data_mut(|data| data.insert_temp(open_id, open));
    } else if let Some(line) = toggle_include {
        let mut open = open;
        if !open.includes.remove(&line) {
            open.includes.insert(line);
        }
        ui.ctx().data_mut(|data| data.insert_temp(open_id, open));
    }
    if let Some(line) = goto {
        // Keep selection feedback immediate and hand the exact one-based
        // declaration to the editor's caret/scroll transaction for the next
        // document frame.
        parts.netlist.cursor_line = line.saturating_sub(1);
        parts.netlist.requested_line = Some(line);
    }
    if let Some((line, section)) = use_section {
        match lib_sections::section_edit(parts.model, parts.netlist, line, &section, parts.messages)
        {
            Ok(rewrite) => asked.use_section = Some(rewrite),
            Err(text) => asked.prompt = Some(text),
        }
    }
    asked.open_in_design = open_in_design;
    if include_folders {
        asked.command = Some(crate::workbench::code::commands::SourceCommand::ManageSourceDocument);
    }
    let messages = parts.messages;
    let include_failed = |error| {
        Some((
            messages.text(MessageId::NetlistIncludeNotOpenedTitle),
            error,
        ))
    };
    let front = parts.netlist.front.clone();
    if let Some(requested) = open_include.as_deref()
        && parts.netlist.front.shows_deck()
    {
        if let Err(error) = open_deck_include(parts, requested) {
            asked.failure = include_failed(error);
        }
    } else if let Some(requested) = open_include {
        let dependency = active_canonical_netlist_document(parts.model, parts.netlist)
            .and_then(|document| {
                document
                    .dependencies()
                    .iter()
                    .find(|dependency| dependency.requested_locator() == requested)
            })
            .map(|dependency| {
                (
                    dependency.locator().logical_identity().to_owned(),
                    dependency.source().is_some(),
                )
            });
        match dependency {
            Some((identity, true)) => {
                if let Err(error) =
                    crate::workbench::documents::netlist_document::open_netlist_dependency_in(
                        parts.model,
                        parts.netlist,
                        parts.open_documents,
                        &identity,
                        parts.messages,
                    )
                {
                    asked.failure = include_failed(error);
                }
            }
            Some((_, false)) => {
                asked.prompt = Some(
                    messages.format(MessageId::NetlistIncludeNotFound, &[("name", &requested)]),
                );
            }
            None => {
                asked.prompt = Some(
                    messages.format(MessageId::NetlistIncludeNoLonger, &[("name", &requested)]),
                );
            }
        }
    }
    if let Some(location) = goto_project_location
        && let Err(error) =
            crate::workbench::documents::netlist_document::language::open_project_location_in(
                parts.model,
                parts.netlist,
                parts.open_documents,
                &location,
                parts.messages,
            )
    {
        asked.failure = Some((
            parts.messages.text(MessageId::NetlistSourceNotOpenedTitle),
            error,
        ));
    }
    // A file opened from the outline is opened to be read and typed in.
    parts.netlist.keyboard_wanted |= parts.netlist.front != front;
    asked
}

/// The outline while the text in front is read for the first time
/// (`reading`): a busy line where the rows will be, under the header named
/// for the file, so the navigator says the text is being read rather than
/// that it is empty. Else the deck's language features are off, and the line
/// says so.
fn reading_outline(ui: &mut Ui, parts: &NetlistNavigator<'_>, reading: bool) {
    let messages = parts.messages;
    let height = outline_row_height(ui);
    ScrollArea::vertical()
        .id_salt("workbench.netlist.navigator")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            // Laid as a row: the mark in the rows' icon column.
            ui.allocate_ui_with_layout(
                egui::vec2(ui.available_width(), height),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.add_space(NETLIST_OUTLINE_PADDING_X + NETLIST_OUTLINE_CARET_COLUMN);
                    if reading {
                        crate::ui::widgets::busy_mark(ui, NETLIST_OUTLINE_ICON_SIZE);
                        ui.label(messages.text(MessageId::NetlistReadingText));
                    } else {
                        ui.add(
                            egui::Label::new(messages.text(MessageId::NetlistDeckLanguageOffShort))
                                .truncate(),
                        );
                    }
                },
            );
        })
        .noted(ui.ctx());
}

/// What the outline's rows are worked out from, besides the index.
#[derive(Clone, PartialEq)]
struct ProjectionInputs {
    collapsed: BTreeSet<OutlineSectionKind>,
    includes: Vec<IncludeRowFacts>,
    messages: MessageCatalog,
}

/// The outline's rows for `index` and `inputs`, worked out once for each:
/// an idle frame reads the rows rather than walking every entry of the
/// outline again. The index is told by identity; a new text has a new one.
fn kept_projection(
    ctx: &egui::Context,
    index: &std::sync::Arc<crate::state::NetlistSourceIndex>,
    inputs: ProjectionInputs,
) -> std::sync::Arc<NetlistNavigatorProjection> {
    type Kept = (
        std::sync::Arc<crate::state::NetlistSourceIndex>,
        ProjectionInputs,
        std::sync::Arc<NetlistNavigatorProjection>,
    );
    let id = egui::Id::new("workbench.netlist.navigator.projection");
    if let Some(kept) = ctx.data(|data| data.get_temp::<std::sync::Arc<Kept>>(id))
        && std::sync::Arc::ptr_eq(&kept.0, index)
        && kept.1 == inputs
    {
        return std::sync::Arc::clone(&kept.2);
    }
    let projection = std::sync::Arc::new(NetlistNavigatorProjection::from_index(
        index,
        &inputs.collapsed,
        &inputs.includes,
        inputs.messages,
    ));
    let kept = (
        std::sync::Arc::clone(index),
        inputs,
        std::sync::Arc::clone(&projection),
    );
    ctx.data_mut(|data| data.insert_temp(id, std::sync::Arc::new(kept)));
    projection
}

/// The rows the reader opened beneath the outline's rows, for the file in
/// front: `X` rows of the Instances group, by the path of instance names
/// from the file's top level, in lower case ("x1", "x1/xbuf"), and include
/// rows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct OpenRows {
    pub(super) instances: BTreeSet<String>,
    /// Include rows, by the line that writes them.
    pub(super) includes: BTreeSet<usize>,
}

impl OpenRows {
    fn is_empty(&self) -> bool {
        self.instances.is_empty() && self.includes.is_empty()
    }
}

/// Where the rows opened for the file in front are kept: each file keeps
/// its own.
fn open_rows_id(netlist: &NetlistDocumentState) -> egui::Id {
    egui::Id::new((
        "workbench.netlist.navigator.open",
        format!("{:?}", netlist.front.root_kind()),
        netlist.front.include().map(str::to_owned),
    ))
}

/// A row beneath an opened row: an instance its subcircuit writes, or a
/// name its include's file defines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct NestedRow {
    pub(super) label: String,
    pub(super) meta: Option<String>,
    /// How many opened rows it is beneath.
    pub(super) depth: usize,
    /// Its key among the open rows.
    pub(super) path: String,
    /// Whether it is open; `None` for a row that opens nothing.
    pub(super) open: Option<bool>,
    pub(super) location: ProjectSourceLocation,
}

/// What the opened rows show: beneath the group's row at a position, its
/// rows, depth first.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Opened {
    pub(super) instances: Vec<(usize, Vec<NestedRow>)>,
    /// Beneath the include row at a position: what its file defines.
    pub(super) includes: Vec<(usize, Vec<NestedRow>)>,
}

impl Opened {
    /// What `open` shows of the Instances group and the include rows of
    /// `projection`, the outline of `index`, read from `project`: one level
    /// beneath each open row, and nothing beneath a closed one.
    pub(super) fn of(
        projection: &NetlistNavigatorProjection,
        index: &crate::state::NetlistSourceIndex,
        project: &NetlistProjectIndex,
        open: &OpenRows,
        front_include: Option<&str>,
        messages: MessageCatalog,
    ) -> Self {
        let mut instances = Vec::new();
        if let Some(group) = projection
            .groups
            .iter()
            .find(|group| group.row.kind == NetlistNavigatorRowKind::Instances)
        {
            let entries = index.outline().entries();
            for top in open.instances.iter().filter(|path| !path.contains('/')) {
                // The row a path starts from, found by its name once each
                // time what is open or the index changes.
                let Some((position, entry)) =
                    group.entries.iter().enumerate().find_map(|(position, at)| {
                        let entry = entries.get(*at)?;
                        entry
                            .name()
                            .eq_ignore_ascii_case(top)
                            .then_some((position, entry))
                    })
                else {
                    continue;
                };
                let Some(definition) =
                    project.subcircuit_of(front_include, entry.line(), &entry.name())
                else {
                    continue;
                };
                let mut rows = Vec::new();
                instance_rows(
                    project,
                    definition,
                    &mut vec![definition],
                    top,
                    open,
                    messages,
                    &mut rows,
                );
                instances.push((position, rows));
            }
            instances.sort_by_key(|(position, _)| *position);
        }
        let includes = projection
            .include_rows
            .iter()
            .enumerate()
            .filter(|(_, row)| {
                row.target_line
                    .is_some_and(|line| open.includes.contains(&line))
            })
            .filter_map(|(position, row)| {
                let rows = project
                    .definitions_in(row.file.as_deref()?)
                    .into_iter()
                    .map(|definition| {
                        let kind = messages.text(
                            crate::workbench::documents::netlist_document::references::kind_words(
                                definition.kind,
                            )
                            .0,
                        );
                        NestedRow {
                            label: definition.name,
                            meta: Some(if definition.detail.is_empty() {
                                kind
                            } else {
                                messages.format(
                                    MessageId::NetlistNavigatorDefinedAs,
                                    &[("kind", &kind), ("detail", &definition.detail)],
                                )
                            }),
                            depth: 1,
                            path: String::new(),
                            open: None,
                            location: definition.location,
                        }
                    })
                    .collect();
                Some((position, rows))
            })
            .collect();
        Self {
            instances,
            includes,
        }
    }
}

/// The rows beneath an open row of the subcircuit `definition`, the last of
/// `chain`, the subcircuits from the top row down: its instances, and
/// beneath each open one its own. An instance of a subcircuit in `chain`
/// is that subcircuit within itself: its row says so and opens nothing.
fn instance_rows(
    project: &NetlistProjectIndex,
    definition: usize,
    chain: &mut Vec<usize>,
    path: &str,
    open: &OpenRows,
    messages: MessageCatalog,
    rows: &mut Vec<NestedRow>,
) {
    for instance in project.instances_of(definition) {
        let key = format!("{path}/{}", instance.name.to_ascii_lowercase());
        let recursive = instance.opens.is_some_and(|opens| chain.contains(&opens));
        let opens = instance.opens.filter(|_| !recursive);
        let is_open = opens.is_some() && open.instances.contains(&key);
        let meta = if recursive {
            messages.format(
                MessageId::NetlistNavigatorInstanceRecursive,
                &[("name", &instance.detail)],
            )
        } else {
            instance.detail
        };
        rows.push(NestedRow {
            label: instance.name,
            meta: (!meta.is_empty()).then_some(meta),
            depth: chain.len(),
            path: key.clone(),
            open: opens.map(|_| is_open),
            location: instance.location,
        });
        if let (true, Some(opens)) = (is_open, opens) {
            chain.push(opens);
            instance_rows(project, opens, chain, &key, open, messages, rows);
            chain.pop();
        }
    }
}

/// What the opened rows of the file in front show, worked out once for
/// each projection, index and set of open rows: an idle frame reads the
/// rows. The indexes are told by identity and not kept alive by the rows.
fn kept_opened(
    ctx: &egui::Context,
    projection: &std::sync::Arc<NetlistNavigatorProjection>,
    index: &crate::state::NetlistSourceIndex,
    project: Option<&std::sync::Arc<NetlistProjectIndex>>,
    open: &OpenRows,
    front_include: Option<&str>,
    messages: MessageCatalog,
) -> std::sync::Arc<Opened> {
    let Some(project) = project.filter(|_| !open.is_empty()) else {
        return std::sync::Arc::default();
    };
    type Kept = (
        std::sync::Weak<NetlistProjectIndex>,
        std::sync::Weak<NetlistNavigatorProjection>,
        OpenRows,
        MessageCatalog,
        std::sync::Arc<Opened>,
    );
    let id = egui::Id::new("workbench.netlist.navigator.opened");
    if let Some(kept) = ctx.data(|data| data.get_temp::<std::sync::Arc<Kept>>(id))
        && std::ptr::eq(kept.0.as_ptr(), std::sync::Arc::as_ptr(project))
        && std::ptr::eq(kept.1.as_ptr(), std::sync::Arc::as_ptr(projection))
        && kept.2 == *open
        && kept.3 == messages
    {
        return std::sync::Arc::clone(&kept.4);
    }
    let opened = std::sync::Arc::new(Opened::of(
        projection,
        index,
        project,
        open,
        front_include,
        messages,
    ));
    let kept = (
        std::sync::Arc::downgrade(project),
        std::sync::Arc::downgrade(projection),
        open.clone(),
        messages,
        std::sync::Arc::clone(&opened),
    );
    ctx.data_mut(|data| data.insert_temp(id, std::sync::Arc::new(kept)));
    opened
}

/// A row of a group whose open rows show rows beneath them: one of the
/// group's own, by its position among them, or one beneath an open row.
enum Placed<'a> {
    Own(usize),
    Beneath(&'a NestedRow),
}

/// The row at `position` among a group's own rows and the rows `beneath`
/// its open ones, sorted by the open row's position.
fn placed(beneath: &[(usize, Vec<NestedRow>)], position: usize) -> Placed<'_> {
    let mut before = 0;
    for (own, rows) in beneath {
        let at = own + before;
        if position <= at {
            break;
        }
        if let Some(row) = rows.get(position - at - 1) {
            return Placed::Beneath(row);
        }
        before += rows.len();
    }
    Placed::Own(position - before)
}

/// What a press on a row beneath an opened row asked.
enum NestedPress {
    Caret,
    Row,
}

/// A row beneath an opened row, highlighted when it is the card under the
/// caret of the file in front: with what a press on it asked.
fn nested_row(
    ui: &mut Ui,
    row: &NestedRow,
    front_root: crate::workbench::documents::netlist_document::NetlistRoot,
    front_include: Option<&str>,
    active_line: usize,
    height: f32,
    keys: &mut RowKeys,
) -> (Response, Option<NestedPress>) {
    let shape = NetlistOutlineRowShape::Nested {
        depth: row.depth,
        open: row.open,
    };
    let response = netlist_outline_row(
        ui,
        OutlineRowVisual {
            label: &row.label,
            meta: row.meta.as_deref(),
            meta_tone: None,
            icon: None,
            shape,
            selected: row.location.root == front_root
                && row.location.dependency_identity.as_deref() == front_include
                && row.location.line == active_line,
            enabled: true,
            height,
            hover: None,
            path: false,
        },
    );
    if let Some(open) = row.open {
        ui.ctx().accesskit_node_builder(response.id, |node| {
            node.set_expanded(open);
        });
        if keys.fold(open) || pressed_caret(&response, shape) {
            return (response, Some(NestedPress::Caret));
        }
    }
    let pressed = response.clicked().then_some(NestedPress::Row);
    (response, pressed)
}

/// What the outline's search finds of `query` in `index`, worked out once
/// for each query and index: an idle frame reads the rows rather than every
/// name of the deck again. The index is told by identity and not kept
/// alive by the rows.
fn kept_search(
    ctx: &egui::Context,
    index: &std::sync::Arc<NetlistProjectIndex>,
    query: &NetlistNavigatorQuery,
    messages: MessageCatalog,
) -> std::sync::Arc<Vec<ProjectSearchFile>> {
    type Kept = (
        std::sync::Weak<NetlistProjectIndex>,
        NetlistNavigatorQuery,
        MessageCatalog,
        std::sync::Arc<Vec<ProjectSearchFile>>,
    );
    let id = egui::Id::new("workbench.netlist.navigator.search");
    if let Some(kept) = ctx.data(|data| data.get_temp::<std::sync::Arc<Kept>>(id))
        && std::ptr::eq(kept.0.as_ptr(), std::sync::Arc::as_ptr(index))
        && kept.1 == *query
        && kept.2 == messages
    {
        return std::sync::Arc::clone(&kept.3);
    }
    let found = std::sync::Arc::new(index.search(&query.text, query.line, messages));
    let kept = (
        std::sync::Arc::downgrade(index),
        query.clone(),
        messages,
        std::sync::Arc::clone(&found),
    );
    ctx.data_mut(|data| data.insert_temp(id, std::sync::Arc::new(kept)));
    found
}

/// A row of the outline: a finger's in a narrow window, as the rest of its
/// responsive layout is, and the desktop's otherwise, under a finger too.
fn outline_row_height(ui: &Ui) -> f32 {
    if ui.ctx().content_rect().width() <= 820.0 {
        NETLIST_OUTLINE_TOUCH_ROW_HEIGHT
    } else {
        NETLIST_OUTLINE_ROW_HEIGHT
    }
}

fn outline_group_row(
    ui: &mut Ui,
    group: &NetlistOutlineGroup,
    index: &crate::state::NetlistSourceIndex,
    active_line: usize,
    height: f32,
) -> Response {
    let response = netlist_outline_row(
        ui,
        OutlineRowVisual {
            label: &group.row.label,
            meta: group.row.meta.as_deref(),
            meta_tone: None,
            icon: Some(netlist_outline_icon(group.row.kind)),
            shape: NetlistOutlineRowShape::Group {
                expanded: group.expanded,
            },
            // A collapsed group stands in for the declaration holding the
            // caret. An expanded one does not: its child is on screen and
            // says so itself, and two selected rows claim two carets.
            selected: !group.expanded && group.contains_line(index, active_line),
            enabled: true,
            height,
            hover: None,
            path: false,
        },
    );
    let expanded = group.expanded;
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_expanded(expanded);
    });
    response
}

/// Open the file an include line of the deck's file in front names, as the
/// check read it from that file, else where it is found now from that
/// file's folder, as the engine looks.
fn open_deck_include(parts: &mut NetlistNavigator<'_>, requested: &str) -> Result<(), String> {
    use crate::workbench::documents::deck_files;
    let owner = crate::workbench::documents::netlist_document::active_deck_file_in(parts.netlist)
        .map(|file| file.path.clone());
    let named: Vec<_> = parts
        .netlist
        .diagnostics
        .includes()
        .iter()
        .filter(|include| include.requested == requested)
        .collect();
    // Two files may each name a `models.inc` that is another file.
    let traced = match owner.as_deref() {
        Some(owner) => named
            .iter()
            .find(|include| include.owner == owner)
            .or_else(|| {
                let identity = deck_files::file_identity(owner);
                named
                    .iter()
                    .find(|include| deck_files::file_identity(&include.owner) == identity)
            }),
        None => named.first(),
    }
    .map(|include| include.path.clone());
    #[cfg(not(target_arch = "wasm32"))]
    let traced = traced.or_else(|| {
        let owner = owner.or_else(|| {
            parts
                .netlist
                .front_deck()
                .map(|deck| deck.root.path.clone())
        })?;
        deck_files::resolve_include(parts.model, &owner, requested)
    });
    let path = traced.ok_or_else(|| {
        parts
            .messages
            .format(MessageId::NetlistIncludeNotFound, &[("name", requested)])
    })?;
    let deck = parts
        .netlist
        .front_deck_id()
        .ok_or_else(|| parts.messages.text(MessageId::NetlistNoDeckOpen))?;
    deck_files::show_include(
        parts.model,
        parts.netlist,
        parts.open_documents,
        deck,
        &path,
        parts.messages,
    )
}

/// What the outline's heading names: the file in front, as its tab names it.
fn outline_heading(
    model: &Model,
    netlist: &NetlistDocumentState,
    messages: MessageCatalog,
) -> String {
    if let Some(include) = netlist.front.include() {
        let opened = netlist
            .front_deck()
            .and_then(|deck| netlist.decks.include(deck.id, include))
            .map(crate::workbench::documents::deck_files::OpenFile::name);
        let retained = || {
            active_canonical_netlist_document(model, netlist)?
                .dependencies()
                .iter()
                .find(|dependency| dependency.locator().logical_identity() == include)
                .map(|dependency| dependency.locator().display_name().to_owned())
        };
        return opened.or_else(retained).unwrap_or_else(|| {
            std::path::Path::new(include).file_name().map_or_else(
                || include.to_owned(),
                |name| name.to_string_lossy().into_owned(),
            )
        });
    }
    active_netlist_artifact_name(model, netlist, messages)
}

pub(crate) fn active_netlist_artifact_name(
    model: &Model,
    netlist: &NetlistDocumentState,
    messages: crate::workbench::MessageCatalog,
) -> String {
    match netlist.front.root_kind() {
        // Named as its tab names it.
        NetlistRoot::Generated => messages.text(crate::workbench::MessageId::CodeGeneratedNetlist),
        NetlistRoot::Deck => netlist
            .front_deck()
            .map(|deck| deck.root.name())
            .or_else(|| {
                model
                    .workspace
                    .content
                    .decks
                    .first()
                    .map(|deck| deck.name())
            })
            .unwrap_or_else(|| "deck.cir".to_owned()),
        NetlistRoot::Comparison => {
            crate::workbench::chrome::document_bar::code::comparison_name(model, netlist, messages)
        }
        // A synthetic filename: an identifier, never translated copy.
        NetlistRoot::RunInput => {
            crate::workbench::documents::netlist_document::run_input_artifact_name(netlist)
        }
    }
}

pub(super) fn active_canonical_netlist_document<'a>(
    model: &'a Model,
    netlist: &'a NetlistDocumentState,
) -> Option<&'a crate::state::NetlistDocument> {
    match netlist.front.root_kind() {
        NetlistRoot::Generated => model.netlist_artifacts.generated_document.as_ref(),
        NetlistRoot::Deck | NetlistRoot::Comparison | NetlistRoot::RunInput => None,
    }
}

/// What the canonical document and the retained resolution trace know about
/// one include row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct IncludeRowFacts {
    /// The locator the include card wrote.
    pub(super) locator: String,
    /// The line of the deck that writes it, when the facts are for one line.
    pub(super) line: Option<usize>,
    /// The closure's verdict for this dependency; none for a deck's include,
    /// which is a file the deck reads where the engine found it.
    pub(super) state: Option<MessageId>,
    /// The chain stage that resolved it, already localized.
    pub(super) via: Option<String>,
    /// Every candidate the resolver tried, with the winner marked.
    pub(super) chain: Option<String>,
    /// The later candidate of the same relative name, when one exists.
    pub(super) shadowed_by: Option<String>,
    /// The `.lib` sections the retained bytes declare, in declaration order.
    /// A dependency that is not a sectioned library declares none.
    pub(super) sections: Vec<rspice_core::library::LibSectionSummary>,
    /// What the deck's check said of a file it could not read, which names
    /// the file and where the search looked: the greyed row's reason, said
    /// once.
    pub(super) refusal: Option<String>,
    /// The file the deck's index knows it by, once it was read: its row
    /// opens into what that file defines.
    pub(super) file: Option<String>,
}

/// Whether `path`, where the check read an include, is a file kept with the
/// open deck the project keeps as text.
fn kept_with_deck(netlist: &NetlistDocumentState, path: &std::path::Path) -> bool {
    let kept = rspice_design::deck::stored_file_path(path);
    netlist
        .front_deck()
        .and_then(|deck| deck.stored_files.as_ref())
        .is_some_and(|files| files.iter().any(|file| file.path == kept))
}

/// The catalog word for the chain stage a dependency resolved through.
fn include_stage_text(
    messages: MessageCatalog,
    stage: rspice_core::netlist::IncludeSearchStage,
) -> String {
    use rspice_core::netlist::IncludeSearchStage as Stage;
    match stage {
        Stage::DriveRelative => messages.text(MessageId::NetlistIncludeViaDriveRelative),
        Stage::Absolute => messages.text(MessageId::NetlistIncludeViaAbsolute),
        Stage::IncludingFile => messages.text(MessageId::NetlistIncludeViaIncludingFile),
        Stage::TopLevel => messages.text(MessageId::NetlistIncludeViaTopLevel),
        Stage::Execution => messages.text(MessageId::NetlistIncludeViaExecution),
        Stage::LibraryPath(index) => messages.format(
            MessageId::NetlistIncludeViaSearchPath,
            &[("index", &(index + 1).to_string())],
        ),
        Stage::Conventional(directory) => messages.format(
            MessageId::NetlistIncludeViaConventional,
            &[("directory", directory.trim_end_matches('/'))],
        ),
        Stage::SealedEdge => messages.text(MessageId::NetlistIncludeViaRetainedBundle),
    }
}

/// [`include_stage_text`] for a stage of the chain this session resolves
/// through, which holds the project's `project_paths` own search paths first
/// and the library folders set in Preferences after them.
fn chain_stage_text(
    messages: MessageCatalog,
    stage: rspice_core::netlist::IncludeSearchStage,
    project_paths: usize,
) -> String {
    match stage {
        rspice_core::netlist::IncludeSearchStage::LibraryPath(index) if index >= project_paths => {
            messages.text(MessageId::NetlistIncludeViaLibraryFolder)
        }
        stage => include_stage_text(messages, stage),
    }
}

/// The whole ordered chain, winner marked, for a row's tooltip.
fn include_chain_text(
    messages: MessageCatalog,
    locator: &str,
    resolution: &rspice_core::netlist::IncludeResolution,
    project_paths: usize,
) -> String {
    let mut lines =
        vec![messages.format(MessageId::NetlistIncludeChainHeader, &[("name", locator)])];
    let mut winner_seen = false;
    for candidate in resolution.tried() {
        let verdict = if candidate.exists() && !winner_seen {
            winner_seen = true;
            messages.text(MessageId::NetlistIncludeChainWinner)
        } else if candidate.exists() {
            messages.text(MessageId::NetlistIncludeChainShadowed)
        } else {
            messages.text(MessageId::NetlistIncludeChainAbsent)
        };
        lines.push(format!(
            "{}  {}  \u{2014} {verdict}",
            chain_stage_text(messages, candidate.stage(), project_paths),
            crate::workbench::documents::deck_files::path_text(candidate.path())
        ));
    }
    lines.join("\n")
}

/// Offer the sections the row's library declares, so binding a corner is a
/// choice from what the file has rather than a name typed into the card.
///
/// The bound section is listed and disabled: a menu entry that re-selects what
/// is already selected states a choice that does nothing. A read-only document
/// disables every entry and says which, rather than hiding the catalog — what
/// the library offers is true whether or not this deck may be edited.
fn section_choice_menu(
    response: &Response,
    choice: &IncludeSectionChoice,
    editable: bool,
    messages: MessageCatalog,
    selection: &mut Option<(usize, String)>,
) {
    crate::ui::widgets::context_menu_popup(response)
        .show(|ui| section_choice_entries(ui, choice, editable, messages, selection));
}

/// The width of an include row's section select: one share of the row, the
/// same on every sectioned row so the selects stand in one column.
fn section_selector_width(row_width: f32) -> f32 {
    (row_width * 0.38).clamp(72.0, 150.0)
}

/// The include row's section select, at the row's right edge: the bound
/// section in its well, every section the library declares in its list with
/// what each declares. Choosing one rewrites the row's own card. A read-only
/// deck shows the select disabled and says why; a card naming a section the
/// library does not declare shows that name, with none of the list chosen.
fn section_selector(
    ui: &mut Ui,
    row: &Response,
    width: f32,
    include: &NetlistNavigatorRow,
    editable: bool,
    messages: MessageCatalog,
    selection: &mut Option<(usize, String)>,
) {
    let Some(choice) = include.sections.as_ref() else {
        return;
    };
    let t = Tokens::get(ui.ctx());
    let height = crate::ui::widgets::compact_height(&t.metrics).min(row.rect.height());
    let rect = egui::Rect::from_min_size(
        egui::pos2(
            row.rect.right() - NETLIST_OUTLINE_PADDING_X - width,
            row.rect.center().y - height * 0.5,
        ),
        egui::vec2(width, height),
    );
    if !ui.is_rect_visible(rect) {
        return;
    }
    let options = choice
        .available
        .iter()
        .map(|section| section.name.clone())
        .collect::<Vec<_>>();
    let details = choice
        .available
        .iter()
        .map(|section| section_detail_text(section, messages))
        .collect::<Vec<_>>();
    // The card's spelling of a declared section is the library's.
    let selected = choice.selected.as_deref().map_or_else(
        || messages.text(MessageId::NetlistLibSectionNone),
        |selected| {
            options
                .iter()
                .find(|name| name.eq_ignore_ascii_case(selected))
                .map_or_else(|| selected.to_owned(), String::clone)
        },
    );
    let label = messages.format(
        MessageId::NetlistLibSectionSelect,
        &[("name", &include.label), ("section", &selected)],
    );
    let picked = ui
        .scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
            ui.add_enabled_ui(editable, |ui| {
                let output = crate::ui::widgets::compact_select_mono_with_details(
                    ui,
                    &format!("netlist-lib-section-{}", choice.line),
                    &label,
                    &selected,
                    &options,
                    &details,
                    width,
                );
                let _ = output
                    .response
                    .on_disabled_hover_text(messages.text(MessageId::NetlistLibSectionReadOnly));
                output.picked
            })
            .inner
        })
        .inner;
    if let Some(name) = picked.and_then(|index| options.get(index))
        && choice
            .selected
            .as_deref()
            .is_none_or(|bound| !bound.eq_ignore_ascii_case(name))
    {
        *selection = Some((choice.line, name.clone()));
    }
}

/// The chooser's own rows, painted wherever the menu puts them.
pub(super) fn section_choice_entries(
    ui: &mut Ui,
    choice: &IncludeSectionChoice,
    editable: bool,
    messages: MessageCatalog,
    selection: &mut Option<(usize, String)>,
) {
    ui.label(
        egui::RichText::new(messages.text(MessageId::NetlistLibUseSection))
            .font(theme::mono(tokens::FS_0, FontWeight::Medium))
            .color(Tokens::get(ui.ctx()).color.text_faint),
    );
    for section in &choice.available {
        let bound = choice
            .selected
            .as_deref()
            .is_some_and(|selected| selected.eq_ignore_ascii_case(&section.name));
        let entry = ui.add_enabled(
            editable && !bound,
            egui::Button::new(section_row_text(section, messages)),
        );
        let entry = if bound {
            entry.on_disabled_hover_text(messages.text(MessageId::NetlistLibSectionAlreadyBound))
        } else if editable {
            entry
        } else {
            entry.on_disabled_hover_text(messages.text(MessageId::NetlistLibSectionReadOnly))
        };
        if entry.clicked() {
            *selection = Some((choice.line, section.name.clone()));
            ui.close();
        }
    }
}

/// One section's name and what it declares, for a tooltip line or a menu row.
///
/// A corner is chosen by what it holds, so the counts travel with the name
/// rather than being a second thing to go and look up. A section that declares
/// no subcircuits says so by omission: `0 subckts` on every row of a model
/// library would be noise on every row.
fn section_row_text(
    section: &rspice_core::library::LibSectionSummary,
    messages: MessageCatalog,
) -> String {
    format!(
        "{} · {}",
        section.name,
        section_detail_text(section, messages)
    )
}

/// What one section declares: its models, and its subcircuits when it has
/// any.
fn section_detail_text(
    section: &rspice_core::library::LibSectionSummary,
    messages: MessageCatalog,
) -> String {
    let models = messages.format(
        if section.model_count == 1 {
            MessageId::NetlistLibSectionModel
        } else {
            MessageId::NetlistLibSectionModels
        },
        &[("count", &section.model_count.to_string())],
    );
    if section.subcircuit_count == 0 {
        return models;
    }
    let subcircuits = messages.format(
        if section.subcircuit_count == 1 {
            MessageId::NetlistLibSectionSubcircuit
        } else {
            MessageId::NetlistLibSectionSubcircuits
        },
        &[("count", &section.subcircuit_count.to_string())],
    );
    format!("{models} · {subcircuits}")
}

/// Every section the library declares, with the bound one marked, for a row's
/// tooltip. The row itself has space for the bound name and nothing else.
fn section_catalog_text(
    locator: &str,
    choice: &IncludeSectionChoice,
    messages: MessageCatalog,
) -> String {
    let bound = messages.text(MessageId::NetlistLibSectionBoundMarker);
    let mut lines =
        vec![messages.format(MessageId::NetlistLibSectionsHeader, &[("name", locator)])];
    lines.extend(choice.available.iter().map(|section| {
        let row = section_row_text(section, messages);
        if choice
            .selected
            .as_deref()
            .is_some_and(|selected| selected.eq_ignore_ascii_case(&section.name))
        {
            format!("{row}  \u{2014} {bound}")
        } else {
            row
        }
    }));
    lines.join("\n")
}

/// What the canonical document knows about each retained dependency, keyed by
/// the locator its own card wrote. The section header states one verdict for
/// the whole closure; without this the row that earned an `error` cannot be
/// told from the ones that did not.
///
/// The chain each dependency resolved through comes from the engine's own
/// trace, retained when the closure was resolved, so no second resolver has to
/// be consulted to say where a file came from.
pub(super) fn retained_include_facts(
    model: &Model,
    netlist: &NetlistDocumentState,
    source_editing: &SourceEditingState,
    messages: MessageCatalog,
) -> Vec<IncludeRowFacts> {
    let project_paths = model.workspace.content.project.include_search_paths().len();
    if netlist.front.shows_deck() {
        // A deck is a file: its includes are the files the check read for
        // its lines, one row a line, so a library two lines name for two
        // sections is two rows and one tab. A line naming a file the check
        // could not read is marked missing, with what the check said.
        let buffer = &model.simulation.source.netlist_content;
        let missing = netlist.diagnostics.iter().filter_map(|finding| {
            let line = finding.line.filter(|_| {
                crate::workbench::documents::netlist_document::is_missing_file_finding(finding)
            })?;
            let raw = netlist.missing_file_line(line, buffer)?;
            let named = rspice_core::netlist::parse_include_directive(raw)
                .or_else(|| rspice_core::netlist::parse_lib_directive(raw).map(|(path, _)| path))?;
            Some(IncludeRowFacts {
                line: Some(line + 1),
                state: Some(MessageId::NetlistNavigatorDependencyMissing),
                via: None,
                chain: None,
                shadowed_by: None,
                sections: Vec::new(),
                locator: named.trim_matches(['\'', '"']).to_owned(),
                refusal: Some(finding.message.clone()),
                file: None,
            })
        });
        return netlist
            .diagnostics
            .includes()
            .iter()
            .map(|include| IncludeRowFacts {
                line: Some(include.line),
                state: None,
                // A file beside the file that names it is the ordinary case,
                // and for a deck kept as text a file kept with it; the row
                // names where else one was found.
                via: (include.resolution.stage()
                    != rspice_core::netlist::IncludeSearchStage::IncludingFile
                    && !kept_with_deck(netlist, &include.path))
                .then(|| chain_stage_text(messages, include.resolution.stage(), project_paths)),
                chain: Some(include_chain_text(
                    messages,
                    &include.requested,
                    &include.resolution,
                    project_paths,
                )),
                shadowed_by: include.resolution.shadowed().next().map(|candidate| {
                    crate::workbench::documents::deck_files::path_text(candidate.path())
                }),
                sections: include.sections.to_vec(),
                locator: include.requested.clone(),
                refusal: None,
                // Named as the index names it: a file kept with a deck the
                // project keeps as text by its path from the deck.
                file: Some(if kept_with_deck(netlist, &include.path) {
                    std::path::PathBuf::from(rspice_design::deck::stored_file_path(&include.path))
                        .to_string_lossy()
                        .into_owned()
                } else {
                    include.path.to_string_lossy().into_owned()
                }),
            })
            .chain(missing)
            .collect();
    }
    active_canonical_netlist_document(model, netlist).map_or_else(Vec::new, |document| {
        document
            .dependencies()
            .iter()
            .map(|dependency| {
                let locator = dependency.requested_locator().to_owned();
                let resolution = source_editing.include_resolutions.get(&locator);
                IncludeRowFacts {
                    line: None,
                    state: Some(match dependency.resolution() {
                        crate::state::DependencyResolution::Missing { .. } => {
                            MessageId::NetlistNavigatorDependencyMissing
                        }
                        crate::state::DependencyResolution::Unresolved => {
                            MessageId::NetlistNavigatorDependencyUnresolved
                        }
                        crate::state::DependencyResolution::Resolved { .. } => {
                            dependency_authority_message(dependency.authority())
                        }
                    }),
                    via: resolution.map(|resolution| {
                        chain_stage_text(messages, resolution.stage(), project_paths)
                    }),
                    chain: resolution.map(|resolution| {
                        include_chain_text(messages, &locator, resolution, project_paths)
                    }),
                    shadowed_by: resolution.and_then(|resolution| {
                        resolution.shadowed().next().map(|candidate| {
                            crate::workbench::documents::deck_files::path_text(candidate.path())
                        })
                    }),
                    sections: lib_sections::declared(source_editing, &locator),
                    file: dependency
                        .source()
                        .is_some()
                        .then(|| dependency.locator().logical_identity().to_owned()),
                    locator,
                    refusal: None,
                }
            })
            .collect()
    })
}

/// The catalog word for a retained dependency's provenance.
const fn dependency_authority_message(
    authority: crate::state::DependencySourceAuthority,
) -> MessageId {
    match authority {
        crate::state::DependencySourceAuthority::External => {
            MessageId::NetlistNavigatorAuthorityExternal
        }
        crate::state::DependencySourceAuthority::Vendor => {
            MessageId::NetlistNavigatorAuthorityVendor
        }
        crate::state::DependencySourceAuthority::StandardLibrary => {
            MessageId::NetlistNavigatorAuthorityStandard
        }
    }
}

/// What is wrong with the include graph, or `None` when nothing is.
///
/// Every include resolving is the ordinary case: the section used to head
/// itself "resolved", which is the heading reporting that there is nothing to
/// report.
pub(super) fn netlist_dependency_status(
    model: &Model,
    netlist: &NetlistDocumentState,
) -> Option<MessageId> {
    // A run snapshot and a comparison are text with no include graph of their
    // own: there is nothing wrong to report about one, so nothing is.
    let document = active_canonical_netlist_document(model, netlist)?;
    if document.dependencies().iter().any(|dependency| {
        matches!(
            dependency.resolution(),
            crate::state::DependencyResolution::Missing { .. }
        )
    }) {
        Some(MessageId::NetlistNavigatorDependencyError)
    } else if document.dependency_graph_is_sealed() {
        None
    } else {
        Some(MessageId::NetlistNavigatorDependencyUnresolved)
    }
}

/// One changed region of a revision comparison.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DiffHunk {
    pub(super) label: String,
    pub(super) meta: String,
    /// One-based line of the hunk header inside the comparison document.
    pub(super) line: usize,
    /// Last line of the hunk inside the comparison document.
    pub(super) end_line: usize,
}

impl DiffHunk {
    fn contains_line(&self, line: usize) -> bool {
        (self.line..=self.end_line).contains(&line)
    }
}

pub(super) fn netlist_diff(ui: &mut Ui, parts: &mut NetlistNavigator<'_>) {
    let messages = parts.messages;
    let query = NetlistNavigatorQuery::new(parts.filter);
    let hunks = diff_hunks(&parts.netlist.generated_diff_source, messages);
    let matching = hunks
        .iter()
        .filter(|hunk| query.matches_diff_hunk(hunk))
        .cloned()
        .collect::<Vec<_>>();
    let height = outline_row_height(ui);
    let active_line = parts.netlist.cursor_line.saturating_add(1);
    let mut goto = None;

    ScrollArea::vertical()
        .id_salt("workbench.netlist.diff.navigator")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            if hunks.is_empty() {
                muted(ui, &messages.text(MessageId::NetlistNavigatorNoDifference));
                return;
            }
            if matching.is_empty() {
                muted(
                    ui,
                    &messages.text(MessageId::NetlistNavigatorNoChangedRegion),
                );
                return;
            }
            let mut rail = LongRail::open(ui, egui::Id::new("workbench.netlist.diff.rows"));
            rail.rows(
                ui,
                height,
                matching.len(),
                |_| 0,
                |ui, index, _| {
                    let hunk = &matching[index];
                    let response = netlist_outline_row(
                        ui,
                        OutlineRowVisual {
                            label: &hunk.label,
                            meta: Some(&hunk.meta),
                            meta_tone: None,
                            // Every row in a comparison is a comparison; an icon
                            // repeating the section header decorates and no more.
                            icon: None,
                            shape: NetlistOutlineRowShape::Index,
                            selected: hunk.contains_line(active_line),
                            enabled: true,
                            height,
                            hover: None,
                            path: false,
                        },
                    );
                    if response.clicked() {
                        goto = Some(hunk.line);
                    }
                    response
                },
            );
            rail.close(ui);
        })
        .noted(ui.ctx());

    if let Some(line) = goto {
        parts.netlist.cursor_line = line.saturating_sub(1);
        parts.netlist.requested_line = Some(line);
    }
}

/// The changed regions of the comparison `diff`, addressed by their position
/// in it, which is what the page's rows are found by.
pub(super) fn diff_hunks(diff: &str, messages: MessageCatalog) -> Vec<DiffHunk> {
    /// A region as it is read.
    #[derive(Default)]
    struct Region<'a> {
        file: Option<&'a str>,
        line: usize,
        end_line: usize,
        /// The first and the last line of the newer text that changed.
        changed: Option<(usize, usize)>,
        additions: usize,
        removals: usize,
    }
    let mut regions = Vec::<Region<'_>>::new();
    let mut file = None;
    for (line, said) in diff_lines(diff) {
        if let DiffLine::File(name) = said {
            file = Some(name);
        } else if said == DiffLine::Region {
            regions.push(Region {
                file,
                line,
                end_line: line,
                ..Region::default()
            });
        }
        let Some(region) = regions.last_mut() else {
            continue;
        };
        let changed = match said {
            DiffLine::File(_) | DiffLine::Region | DiffLine::Said(_) => continue,
            DiffLine::Both { .. } => None,
            DiffLine::Added { right, .. } => {
                region.additions += 1;
                Some(right)
            }
            DiffLine::Removed { right, .. } => {
                region.removals += 1;
                Some(right)
            }
        };
        region.end_line = line;
        if let Some(at) = changed {
            region.changed = Some((region.changed.map_or(at, |(first, _)| first), at));
        }
    }
    regions
        .into_iter()
        .filter_map(|region| {
            Some(DiffHunk {
                label: changed_lines_label(
                    region.file,
                    region.changed?,
                    region.additions,
                    messages,
                ),
                meta: diff_totals_text((region.additions, region.removals), messages),
                line: region.line,
                end_line: region.end_line,
            })
        })
        .collect()
}

/// Where a region changed: the lines from its first change to its last in
/// the newer text, which is the side an engineer reads the comparison to
/// understand, or the line now standing where its lines were removed; in
/// which file, when the comparison is of several.
fn changed_lines_label(
    file: Option<&str>,
    (first, last): (usize, usize),
    additions: usize,
    messages: MessageCatalog,
) -> String {
    let (first_text, last_text) = (first.to_string(), last.to_string());
    let alone = file.is_none();
    let (message, lines): (_, &[(&str, &str)]) = if additions == 0 {
        let message = if alone {
            MessageId::NetlistNavigatorRemovedBeforeLine
        } else {
            MessageId::NetlistNavigatorFileRemovedBeforeLine
        };
        (message, &[("line", &first_text)])
    } else if first == last {
        let message = if alone {
            MessageId::NetlistNavigatorHunkLine
        } else {
            MessageId::NetlistNavigatorFileLine
        };
        (message, &[("line", &first_text)])
    } else {
        let message = if alone {
            MessageId::NetlistNavigatorHunkLines
        } else {
            MessageId::NetlistNavigatorFileLines
        };
        (message, &[("first", &first_text), ("last", &last_text)])
    };
    let name = file.map(|name| ("name", name));
    messages.format(
        message,
        &lines.iter().copied().chain(name).collect::<Vec<_>>(),
    )
}

/// How many lines a comparison, or a region of it, adds and takes away.
pub(super) fn diff_totals_text(
    (additions, removals): (usize, usize),
    messages: MessageCatalog,
) -> String {
    messages.format(
        MessageId::NetlistNavigatorDiffTotals,
        &[
            ("added", &additions.to_string()),
            ("removed", &removals.to_string()),
        ],
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NetlistNavigatorRowKind {
    Parameters,
    Subcircuits,
    Instances,
    Models,
    Analyses,
    Measurements,
    Options,
    Outputs,
    Functions,
    Globals,
    OtherCards,
    Include,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct NetlistNavigatorRow {
    pub(super) kind: NetlistNavigatorRowKind,
    pub(super) label: String,
    pub(super) meta: Option<String>,
    /// The full evidence behind `meta`, shown on hover rather than as a second
    /// line. Include rows carry their ordered search chain here.
    pub(super) tooltip: Option<String>,
    /// Whether the row's own meta carries a warning rather than a state word.
    pub(super) shadowed: bool,
    /// The library sections this row's own card can bind. Only an include of a
    /// sectioned `.lib` has any; every other row leaves it `None` and offers
    /// no section action.
    pub(super) sections: Option<IncludeSectionChoice>,
    pub(super) target_line: Option<usize>,
    pub(super) source_ranges: Vec<(usize, usize)>,
    /// Why the row opens nothing, though it names a line: an include whose
    /// file was not found, said as its press said it.
    pub(super) refusal: Option<String>,
    /// The file an include row opens into, as the deck's index knows it.
    pub(super) file: Option<String>,
}

/// The section an include card selects, against the sections its library
/// declares. Both halves are needed to say anything: the card alone cannot
/// name the alternatives, and the library alone cannot say which one is bound.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct IncludeSectionChoice {
    /// One-based line of the card in the visible source, which is the line the
    /// rewrite edits.
    pub(super) line: usize,
    /// Section the card names, `None` when the card is a plain `.include` of a
    /// file that happens to declare sections.
    pub(super) selected: Option<String>,
    /// Sections the library declares, in declaration order.
    pub(super) available: Vec<rspice_core::library::LibSectionSummary>,
}

impl NetlistNavigatorRow {
    pub(super) fn contains_line(&self, line: usize) -> bool {
        self.source_ranges
            .iter()
            .any(|(start, end)| (*start..=*end).contains(&line))
    }
}

/// One row under a structure group: a declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct NetlistOutlineChild {
    pub(super) label: String,
    pub(super) meta: Option<String>,
    pub(super) line: usize,
    pub(super) end_line: usize,
}

impl NetlistOutlineChild {
    fn contains_line(&self, line: usize) -> bool {
        (self.line..=self.end_line).contains(&line)
    }
}

/// A disclosable structure group and the declarations it holds.
///
/// The declarations are held as outline indices rather than as rows, and a
/// row is named only when it is drawn: a deck that declares fifty thousand
/// devices would otherwise pay for all of them on every frame to show forty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct NetlistOutlineGroup {
    pub(super) row: NetlistNavigatorRow,
    pub(super) section: OutlineSectionKind,
    /// Indices into the source index's entries, in source order: unfiltered,
    /// the section's own, shared with the outline rather than listed again.
    /// One row each: a declaration is listed once, wherever it is written.
    entries: std::sync::Arc<[usize]>,
    pub(super) expanded: bool,
}

impl NetlistOutlineGroup {
    /// How many declarations this group holds, which is what its count
    /// states.
    #[cfg(test)]
    pub(super) fn declarations(&self) -> usize {
        self.entries.len()
    }

    /// How many rows the group draws when disclosed: one a declaration.
    pub(super) fn row_count(&self) -> usize {
        self.entries.len()
    }

    /// The row at `position`, named from the index.
    pub(super) fn child(
        &self,
        position: usize,
        index: &crate::state::NetlistSourceIndex,
    ) -> Option<NetlistOutlineChild> {
        let entry = *self.entries.get(position)?;
        Some(outline_child(
            self.section,
            &index.outline().entries().get(entry)?,
        ))
    }

    /// Whether one of the declarations this group holds contains `line`.
    /// Entries are in source order, so this is a search: the group standing in
    /// for the caret must not cost the deck on every frame.
    pub(super) fn contains_line(
        &self,
        index: &crate::state::NetlistSourceIndex,
        line: usize,
    ) -> bool {
        let entries = index.outline().entries();
        self.entries
            .binary_search_by(|candidate| {
                let Some(entry) = entries.get(*candidate) else {
                    return std::cmp::Ordering::Less;
                };
                if entry.end_line() < line {
                    std::cmp::Ordering::Less
                } else if entry.line() > line {
                    std::cmp::Ordering::Greater
                } else {
                    std::cmp::Ordering::Equal
                }
            })
            .is_ok()
    }
}

struct GroupSpec {
    kind: NetlistNavigatorRowKind,
    section: OutlineSectionKind,
    label: MessageId,
}

/// The outline's groups, in the order a designer reads a deck: what it is
/// built from, then what it runs and reads out, then the rest. A deck's
/// `.if` blocks are read in its text, not listed.
const STRUCTURE_GROUPS: [GroupSpec; 11] = [
    GroupSpec {
        kind: NetlistNavigatorRowKind::Parameters,
        section: OutlineSectionKind::Parameters,
        label: MessageId::NetlistNavigatorParameters,
    },
    GroupSpec {
        kind: NetlistNavigatorRowKind::Subcircuits,
        section: OutlineSectionKind::Subcircuits,
        label: MessageId::NetlistNavigatorSubcircuits,
    },
    GroupSpec {
        kind: NetlistNavigatorRowKind::Instances,
        section: OutlineSectionKind::Devices,
        label: MessageId::NetlistNavigatorInstances,
    },
    GroupSpec {
        kind: NetlistNavigatorRowKind::Models,
        section: OutlineSectionKind::Models,
        label: MessageId::NetlistNavigatorModels,
    },
    GroupSpec {
        kind: NetlistNavigatorRowKind::Analyses,
        section: OutlineSectionKind::Analyses,
        label: MessageId::NetlistNavigatorAnalyses,
    },
    GroupSpec {
        kind: NetlistNavigatorRowKind::Measurements,
        section: OutlineSectionKind::Measurements,
        label: MessageId::NetlistNavigatorMeasurements,
    },
    GroupSpec {
        kind: NetlistNavigatorRowKind::Options,
        section: OutlineSectionKind::Options,
        label: MessageId::NetlistNavigatorOptions,
    },
    GroupSpec {
        kind: NetlistNavigatorRowKind::Outputs,
        section: OutlineSectionKind::Outputs,
        label: MessageId::NetlistNavigatorOutputs,
    },
    GroupSpec {
        kind: NetlistNavigatorRowKind::Functions,
        section: OutlineSectionKind::Functions,
        label: MessageId::NetlistNavigatorFunctions,
    },
    GroupSpec {
        kind: NetlistNavigatorRowKind::Globals,
        section: OutlineSectionKind::Globals,
        label: MessageId::NetlistNavigatorGlobals,
    },
    GroupSpec {
        kind: NetlistNavigatorRowKind::OtherCards,
        section: OutlineSectionKind::Controls,
        label: MessageId::NetlistNavigatorControls,
    },
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct NetlistNavigatorProjection {
    pub(super) line_count: usize,
    pub(super) groups: Vec<NetlistOutlineGroup>,
    pub(super) include_rows: Vec<NetlistNavigatorRow>,
}

impl NetlistNavigatorProjection {
    pub(super) fn from_index(
        index: &crate::state::NetlistSourceIndex,
        collapsed: &BTreeSet<OutlineSectionKind>,
        include_states: &[IncludeRowFacts],
        messages: MessageCatalog,
    ) -> Self {
        let outline = index.outline();
        let entries = outline.entries();
        let section = |kind: OutlineSectionKind| {
            outline
                .sections()
                .iter()
                .find(|section| section.kind() == kind)
        };
        let section_of = |kind: OutlineSectionKind| -> &[usize] {
            section(kind).map_or(&[][..], OutlineSection::entry_indices)
        };
        let resolved = |indices: &[usize]| -> Vec<OutlineEntry<'_>> {
            indices
                .iter()
                .filter_map(|index| entries.get(*index))
                .collect()
        };

        let groups = STRUCTURE_GROUPS
            .iter()
            .filter_map(|spec| {
                outline_group(spec, section(spec.section)?, entries, collapsed, messages)
            })
            .collect::<Vec<_>>();

        let include_rows = resolved(section_of(OutlineSectionKind::Dependencies))
            .into_iter()
            .map(|entry| {
                let label = include_entry_label(&entry.label());
                let facts = include_states.iter().find(|facts| {
                    facts.locator == label && facts.line.is_none_or(|line| line == entry.line())
                });
                // A locator the closure never retained is not "resolved" and
                // not "missing" either; the row says where it is written and
                // claims nothing about its fate.
                let Some(facts) = facts else {
                    return NetlistNavigatorRow {
                        kind: NetlistNavigatorRowKind::Include,
                        meta: Some(messages.format(
                            MessageId::NetlistNavigatorLine,
                            &[("line", &entry.line().to_string())],
                        )),
                        tooltip: Some(format!(
                            "{label}\n{}",
                            messages.text(MessageId::NetlistIncludeChainUntraced)
                        )),
                        shadowed: false,
                        sections: None,
                        label,
                        target_line: Some(entry.line()),
                        source_ranges: vec![(entry.line(), entry.end_line())],
                        refusal: None,
                        file: None,
                    };
                };
                // Which section the card binds comes from the card, not from
                // the library: a `.lib` file offers several and only the deck
                // says which one this deck takes.
                let sections = (!facts.sections.is_empty()).then(|| IncludeSectionChoice {
                    line: entry.line(),
                    selected: lib_sections::selected(&index.card(entry.line())),
                    available: facts.sections.clone(),
                });
                // The dock is 312 px wide and the include's own name is what
                // the row is for, so the meta column states one short phrase:
                // the warning if there is one, else which section of a
                // sectioned library is bound, else where the file came from,
                // else the closure's verdict. Everything else is the tooltip.
                let unresolved = matches!(
                    facts.state,
                    Some(
                        MessageId::NetlistNavigatorDependencyMissing
                            | MessageId::NetlistNavigatorDependencyUnresolved
                    )
                );
                let section_meta = sections.as_ref().map(|choice| match &choice.selected {
                    Some(name) => {
                        messages.format(MessageId::NetlistLibSectionBound, &[("name", name)])
                    }
                    None => messages.format(
                        MessageId::NetlistLibSectionUnbound,
                        &[("count", &choice.available.len().to_string())],
                    ),
                });
                let meta = match (&facts.shadowed_by, &section_meta, &facts.via) {
                    (Some(_), _, _) => messages.text(MessageId::NetlistIncludeShadowMarker),
                    (None, Some(section), _) if !unresolved => section.clone(),
                    (None, None, Some(via)) if !unresolved => via.clone(),
                    _ => facts.state.map_or_else(
                        || {
                            messages.format(
                                MessageId::NetlistNavigatorLine,
                                &[("line", &entry.line().to_string())],
                            )
                        },
                        |state| messages.text(state),
                    ),
                };
                // A file that was not found has nothing to open: the row is
                // greyed, its hover saying so where the state word stood. The
                // deck's check says it naming where the search looked, and
                // that sentence is the whole reason; elsewhere the press's
                // sentence stands above the search chain.
                let refusal = facts.refusal.clone().or_else(|| {
                    unresolved.then(|| {
                        messages.format(MessageId::NetlistIncludeNotFound, &[("name", &label)])
                    })
                });
                let mut tooltip = match &refusal {
                    Some(refusal) => refusal.clone(),
                    None => facts
                        .state
                        .map(|state| messages.text(state))
                        .unwrap_or_default(),
                };
                if facts.refusal.is_none() {
                    if !tooltip.is_empty() {
                        tooltip.push('\n');
                    }
                    tooltip.push_str(&facts.chain.clone().unwrap_or_else(|| {
                        format!(
                            "{label}\n{}",
                            messages.text(MessageId::NetlistIncludeChainUntraced)
                        )
                    }));
                }
                if let Some(shadowed_by) = &facts.shadowed_by {
                    tooltip.push('\n');
                    tooltip.push_str(shadowed_by);
                }
                if let Some(choice) = &sections {
                    tooltip.push('\n');
                    tooltip.push_str(&section_catalog_text(&label, choice, messages));
                }
                NetlistNavigatorRow {
                    kind: NetlistNavigatorRowKind::Include,
                    meta: Some(meta),
                    tooltip: Some(tooltip),
                    shadowed: facts.shadowed_by.is_some(),
                    sections,
                    label,
                    target_line: Some(entry.line()),
                    source_ranges: vec![(entry.line(), entry.end_line())],
                    file: facts.file.clone().filter(|_| refusal.is_none()),
                    refusal,
                }
            })
            .collect();

        Self {
            line_count: index.line_count(),
            groups,
            include_rows,
        }
    }
}

fn outline_group(
    spec: &GroupSpec,
    section: &OutlineSection,
    entries: crate::state::OutlineEntries<'_>,
    collapsed: &BTreeSet<OutlineSectionKind>,
    messages: MessageCatalog,
) -> Option<NetlistOutlineGroup> {
    // Both ends of a subcircuit share its section; the definition is the row.
    // The section's declarations and the rows they fall in were listed with
    // the outline, away from the frame, and the group shares them, so the
    // frame the outline lands in reads the deck's count of devices rather
    // than walking them.
    // A device a subcircuit's body writes is reached from an instance of
    // the subcircuit, one level at a time; Instances lists the file's own.
    let declared = if spec.section == OutlineSectionKind::Devices {
        section.top_level()
    } else {
        section.declarations()
    };
    // A group the deck declares nothing in is a row spent on nothing.
    let &first = declared.first()?;
    Some(NetlistOutlineGroup {
        row: NetlistNavigatorRow {
            kind: spec.kind,
            label: messages.text(spec.label),
            meta: Some(declared.len().to_string()),
            tooltip: None,
            shadowed: false,
            sections: None,
            target_line: entries.get(first).map(|entry| entry.line()),
            // Containment is answered by the group from its own entries. A
            // span per declaration here would allocate the whole deck once a
            // frame to settle one question about one line.
            source_ranges: Vec::new(),
            refusal: None,
            file: None,
        },
        section: spec.section,
        entries: std::sync::Arc::clone(declared),
        expanded: !collapsed.contains(&spec.section),
    })
}

/// Name one declaration and what it is bound to or written with, as the
/// engine's index of the deck reads them.
fn outline_child(section: OutlineSectionKind, entry: &OutlineEntry) -> NetlistOutlineChild {
    let (label, meta) = match section {
        OutlineSectionKind::Source | OutlineSectionKind::Dependencies => {
            (entry.label().into_owned(), None)
        }
        _ => (
            entry.name().into_owned(),
            entry.detail().map(std::borrow::Cow::into_owned),
        ),
    };
    NetlistOutlineChild {
        label,
        meta,
        line: entry.line(),
        end_line: entry.end_line(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct NetlistNavigatorQuery {
    pub(super) text: String,
    pub(super) line: Option<usize>,
}

impl NetlistNavigatorQuery {
    pub(super) fn new(query: &str) -> Self {
        let text = query.trim().to_lowercase();
        let line_literal = text
            .strip_prefix("line")
            .map(str::trim)
            .unwrap_or(&text)
            .trim_start_matches([':', '#']);
        let line = line_literal.parse::<usize>().ok().filter(|line| *line > 0);
        Self { text, line }
    }

    fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    fn matches_text(&self, text: &str) -> bool {
        self.is_empty() || contains_folded(text, &self.text)
    }

    fn matches_diff_hunk(&self, hunk: &DiffHunk) -> bool {
        self.matches_text(&hunk.label) || self.matches_text(&hunk.meta)
    }
}

/// Whether `text` contains an already-lowercased `needle`, ignoring case.
///
/// A filter is tested against every declaration in the deck on every frame,
/// and a lowercase copy of each label is a copy of the deck. ASCII text folds
/// in place; anything else takes the allocating path, where the answer has to
/// match `str::to_lowercase` exactly rather than merely closely.
fn contains_folded(text: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    if !text.is_ascii() || !needle.is_ascii() {
        return text.to_lowercase().contains(needle);
    }
    text.len() >= needle.len()
        && text
            .as_bytes()
            .windows(needle.len())
            .any(|window| window.eq_ignore_ascii_case(needle.as_bytes()))
}

pub(super) fn include_entry_label(label: &str) -> String {
    label
        .split_once(char::is_whitespace)
        .map_or(label, |(_, locator)| locator)
        .trim_matches(['\'', '"'])
        .to_owned()
}

/// How an outline row is placed: what occupies its left edge and where its
/// label starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NetlistOutlineRowShape {
    /// Icon and label, with the caret column left empty so a root or include
    /// row aligns with the groups above and below it.
    Leaf,
    /// A caret stating the current disclosure, then icon and label.
    Group { expanded: bool },
    /// A declaration under a group, one level in: monospaced label.
    Child,
    /// A search result under its file's heading: where a declaration sits,
    /// its label in the interface face, as it may be words ("Line 2").
    Found,
    /// A row that opens, or one beneath an opened row: a child's, `depth`
    /// levels further in, with a caret before its label when it opens
    /// (`open` says whether it is open).
    Nested { depth: usize, open: Option<bool> },
    /// A semantic-index row: label and count only, flush to the panel edge.
    Index,
}

pub(super) struct OutlineRowVisual<'a> {
    pub(super) label: &'a str,
    /// The label is a file's path. It gives way from its front, so the
    /// file's name stays in view, and the meta beside it keeps its place.
    pub(super) path: bool,
    pub(super) meta: Option<&'a str>,
    /// Severity tone for the meta column. `None` is the ordinary faint tone;
    /// a row states a colour only when the meta itself is a verdict.
    pub(super) meta_tone: Option<egui::Color32>,
    pub(super) icon: Option<WorkbenchIcon>,
    pub(super) shape: NetlistOutlineRowShape,
    pub(super) selected: bool,
    pub(super) enabled: bool,
    pub(super) height: f32,
    /// What the row says on hover. `None` says the row's whole text when the
    /// row had to cut it, and nothing when it did not.
    pub(super) hover: Option<&'a str>,
}

impl NetlistOutlineRowShape {
    /// Left edge of the label text, measured from the row's left edge.
    pub(super) fn label_left(self) -> f32 {
        match self {
            Self::Index => NETLIST_OUTLINE_PADDING_X,
            // A group's caret is the first level's; its icon starts the
            // label, under which its children's carets sit.
            Self::Leaf | Self::Group { .. } => {
                level_left(1) + NETLIST_OUTLINE_ICON_SIZE + NETLIST_OUTLINE_ICON_GAP
            }
            Self::Child | Self::Found => level_left(2),
            Self::Nested { depth, .. } => level_left(depth + 2),
        }
    }

    /// Where the caret of an opening row is centred, from the row's left
    /// edge: in the caret column before its label.
    fn caret_center(self) -> f32 {
        self.label_left() - NETLIST_OUTLINE_LEVEL_STEP * 0.5
    }
}

/// Where the caret column of a row `level` levels in starts, from the row's
/// left edge; the label of a row that has no icon starts a level further.
fn level_left(level: usize) -> f32 {
    NETLIST_OUTLINE_PADDING_X + level as f32 * NETLIST_OUTLINE_LEVEL_STEP
}

/// Whether a press on an opening row was on its caret, left of its label,
/// which opens or closes it; a press elsewhere goes to the row's card.
fn pressed_caret(response: &Response, shape: NetlistOutlineRowShape) -> bool {
    response.clicked()
        && response
            .interact_pointer_pos()
            .is_some_and(|at| at.x < response.rect.left() + shape.label_left())
}

pub(super) fn netlist_outline_row(ui: &mut Ui, row: OutlineRowVisual<'_>) -> Response {
    netlist_outline_row_beside(ui, row, 0.0)
}

/// An outline row whose last `trailing` points are a control's, drawn over
/// the row once it is laid: the label and the meta stop short of it.
fn netlist_outline_row_beside(ui: &mut Ui, row: OutlineRowVisual<'_>, trailing: f32) -> Response {
    let t = Tokens::get(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), row.height),
        if row.enabled {
            egui::Sense::click()
        } else {
            egui::Sense::hover()
        },
    );
    let label = row.label.to_owned();
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::SelectableLabel,
            row.enabled,
            row.selected,
            label.clone(),
        )
    });
    if !ui.is_rect_visible(rect) {
        return response;
    }
    if row.selected || (row.enabled && response.hovered()) {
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

    let foreground = if !row.enabled {
        t.color.text_faint
    } else if row.selected {
        t.color.text
    } else {
        t.color.text_dim
    };
    let icon_center_x = rect.left()
        + NETLIST_OUTLINE_PADDING_X
        + NETLIST_OUTLINE_CARET_COLUMN
        + NETLIST_OUTLINE_ICON_SIZE * 0.5;
    if let NetlistOutlineRowShape::Group { expanded } = row.shape {
        let caret = if expanded {
            WorkbenchIcon::ChevronDown
        } else {
            WorkbenchIcon::ChevronRight
        };
        caret.paint(
            ui.painter(),
            egui::Rect::from_center_size(
                egui::pos2(
                    rect.left() + NETLIST_OUTLINE_PADDING_X + NETLIST_OUTLINE_CARET_COLUMN * 0.5,
                    rect.center().y,
                ),
                egui::Vec2::splat(NETLIST_OUTLINE_CARET_SIZE),
            ),
            t.color.text_faint,
        );
    }
    if let NetlistOutlineRowShape::Nested {
        open: Some(open), ..
    } = row.shape
    {
        let caret = if open {
            WorkbenchIcon::ChevronDown
        } else {
            WorkbenchIcon::ChevronRight
        };
        caret.paint(
            ui.painter(),
            egui::Rect::from_center_size(
                egui::pos2(rect.left() + row.shape.caret_center(), rect.center().y),
                egui::Vec2::splat(NETLIST_OUTLINE_CARET_SIZE),
            ),
            t.color.text_faint,
        );
    }
    if let Some(icon) = row.icon {
        icon.paint(
            ui.painter(),
            egui::Rect::from_center_size(
                egui::pos2(icon_center_x, rect.center().y),
                egui::Vec2::splat(NETLIST_OUTLINE_ICON_SIZE),
            ),
            foreground,
        );
    }

    let meta_font = theme::mono(tokens::FS_0, FontWeight::Regular);
    let label_font = if matches!(
        row.shape,
        NetlistOutlineRowShape::Child | NetlistOutlineRowShape::Nested { .. }
    ) {
        theme::mono(tokens::FS_0, FontWeight::Regular)
    } else {
        theme::sans(tokens::FS_0, FontWeight::Regular)
    };
    let label_left = rect.left() + row.shape.label_left();
    // The control over the row's end keeps its `trailing` points.
    let right = rect.right() - trailing;
    let room = (right - NETLIST_OUTLINE_PADDING_X - label_left).max(0.0);
    let text_width = |text: &str, font: &egui::FontId| {
        ui.painter()
            .layout_no_wrap(text.to_owned(), font.clone(), foreground)
            .size()
            .x
    };
    let (label, meta) = if row.path {
        // A path is read by its file's name, and the meta says where the
        // card is written: the meta keeps its place, and the path gives way
        // from its front.
        let meta = row
            .meta
            .map(|meta| crate::ui::panels::elide_text(ui, meta, &meta_font, room));
        let beside = meta
            .as_deref()
            .filter(|meta| !meta.is_empty())
            .map_or(0.0, |meta| {
                text_width(meta, &meta_font) + NETLIST_OUTLINE_ICON_GAP
            });
        let label = crate::ui::panels::elide_path_front(ui, row.label, &label_font, room - beside);
        (label, meta)
    } else {
        // The name is what the row is: it keeps its whole width, and the
        // value beside it is what gives way, ending in an ellipsis.
        let label = crate::ui::panels::elide_text(ui, row.label, &label_font, room);
        let label_width = text_width(&label, &label_font);
        let meta = row.meta.map(|meta| {
            crate::ui::panels::elide_text(
                ui,
                meta,
                &meta_font,
                room - label_width - NETLIST_OUTLINE_ICON_GAP,
            )
        });
        (label, meta)
    };
    let cut = label != row.label || meta.as_deref() != row.meta;
    ui.painter().with_clip_rect(rect).text(
        egui::pos2(label_left, rect.center().y),
        egui::Align2::LEFT_CENTER,
        &label,
        label_font,
        foreground,
    );
    if let Some(meta) = meta.filter(|meta| !meta.is_empty()) {
        ui.painter().text(
            egui::pos2(right - NETLIST_OUTLINE_PADDING_X, rect.center().y),
            egui::Align2::RIGHT_CENTER,
            meta,
            meta_font,
            row.meta_tone.unwrap_or(t.color.text_faint),
        );
    }
    theme::paint_focus_ring(ui, &response, rect);
    match (row.hover, row.meta) {
        (Some(hover), _) => response.on_hover_text(hover),
        (None, Some(meta)) if cut => response.on_hover_text(format!("{} {meta}", row.label)),
        (None, None) if cut => response.on_hover_text(row.label),
        (None, _) => response,
    }
}

pub(super) fn netlist_outline_icon(kind: NetlistNavigatorRowKind) -> WorkbenchIcon {
    match kind {
        NetlistNavigatorRowKind::Parameters => WorkbenchIcon::Sliders,
        NetlistNavigatorRowKind::Instances => WorkbenchIcon::Component,
        NetlistNavigatorRowKind::Models => WorkbenchIcon::Models,
        NetlistNavigatorRowKind::Analyses => WorkbenchIcon::Simulate,
        NetlistNavigatorRowKind::Measurements => WorkbenchIcon::Target,
        NetlistNavigatorRowKind::Subcircuits => WorkbenchIcon::Layers,
        NetlistNavigatorRowKind::Options => WorkbenchIcon::Settings,
        NetlistNavigatorRowKind::Outputs => WorkbenchIcon::Probe,
        NetlistNavigatorRowKind::Functions => WorkbenchIcon::Format,
        NetlistNavigatorRowKind::Globals => WorkbenchIcon::Supply,
        NetlistNavigatorRowKind::OtherCards => WorkbenchIcon::More,
        NetlistNavigatorRowKind::Include => WorkbenchIcon::File,
    }
}

#[cfg(test)]
mod tests;
