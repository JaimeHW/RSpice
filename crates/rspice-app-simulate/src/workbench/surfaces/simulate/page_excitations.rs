//! Excitations, and the analyses that read them.
//!
//! The design side of the plan: what this circuit is driven by. The plan's
//! other registry pages own something the plan itself holds, so they can edit
//! it in place. This one does not — a source is a placed instance, and the
//! sheet that owns it is the schematic. So the page reads: a press selects a
//! row where it stands, Simulate's bar offers the row's verbs, as does its
//! right-click menu, and a double-click shows the instance on the schematic
//! rather than pretending to edit it here.
//!
//! Both this page and the Design navigator's rail render
//! [`crate::simulation::placed_sources::design_sources`] and
//! [`crate::simulation::placed_sources::design_rf_ports`] and nothing else, so
//! the two can never disagree about which analysis reads which excitation.
//!
//! The two lists are one table, a band each. A reader asking what drives this
//! circuit is asking one question, and a port is an answer to it: the
//! Stimulus column states what each row applies, a waveform for a source and
//! a termination for a port, and each band says what its rows amount to.
//!
//! Both are whole-design lists. A run flattens the hierarchy, so a source drawn
//! inside a child master drives this circuit exactly as one drawn at the root
//! does, and the Occurrence column is what tells the two apart — including the
//! two rows one drawn source becomes when two instances reach its master.

use egui::Ui;

use crate::simulation::placed_sources::{
    PlacedRfPort, PlacedSource, SourceConsumer, duplicate_port_numbers,
};
use crate::state::InstancePath;
use crate::state::stimulus_library::provenance::ProvenanceState;
use crate::ui::widgets::table::{
    CELL_PAD, Cell, Column, DataTable, Group, RowKey, TABLE_EDGE_INSET, TableState, TextRun,
    Tone as Ink, fitted_standard_width,
};
use crate::ui::widgets::{Button, Problem};
use crate::workbench::app_state::Model;
use crate::workbench::framework::feature::Cx;
use crate::workbench::framework::requests::{OpenPropertyEditor, OpenStimulusDefinition};
use crate::workbench::simulate::SimulateFeature;

use super::page_kit::Tone;

/// The table's name, under which it keeps its state and its menu.
const TABLE_ID: &str = "simulation.stimuli";

/// The heads, in the page's order: reference, kind, the occurrence it is
/// reached through, what it applies, terminals, what reads it, and which
/// stimulus definition it copied.
///
/// The occurrence sits beside the reference because it qualifies it: `V1` is
/// not a name in a hierarchical design until the path in front of it is read,
/// and two rows can carry one reference. The kind is the card's own letter,
/// V, I or P, under a head that says what the letter is.
///
/// A row has no control of its own: its verbs stand on Simulate's bar, acting
/// on the selected row, and on its right-click menu, so no column of controls
/// stands apart from the facts it acts on.
const HEADS: [&str; 7] = [
    "Reference",
    "Kind",
    "Occurrence",
    "Stimulus",
    "Terminals",
    "Read by",
    "Definition",
];

/// The last column, which takes the spare width.
const LAST: usize = 6;

/// What each head stands for, on its hover.
const HEAD_HOVERS: [&str; 7] = [
    "Its reference on the schematic, such as V1 or P1.",
    "V for a voltage source, I for a current source, P for an RF port.",
    "The sheet the run reaches it through: the top cell, by name, or the path down \
     from it.",
    "A source's waveform and its key figure; a port's termination and its reference \
     impedance.",
    "The nets it connects, in pin order.",
    "The analyses that are switched on and read it, and the part it plays in each.",
    "The Stimulus Library definition the source copied, and whether the library has \
     changed it since.",
];

/// The page renders the lists its own heading counted.
///
/// Lent by [`super::pages::show`] rather than resolved again here: resolving
/// either one walks the design's nets, and the heading above this table needs
/// the same answers, so one walk serves the frame.
pub(super) fn show(
    ui: &mut Ui,
    cx: &mut Cx<'_, SimulateFeature>,
    sources: &[PlacedSource],
    ports: &[PlacedRfPort],
) {
    if sources.is_empty() && ports.is_empty() {
        crate::workbench::design_system::empty_state(
            ui,
            crate::workbench::design_system::WorkbenchIcon::Source,
            "No sources placed",
            "This design places no independent sources. An analysis that names a source will \
             not resolve until one is drawn on the schematic.",
        );
        return;
    }
    let collisions = duplicate_port_numbers(ports);
    let ports_read = ports.iter().any(PlacedRfPort::is_read);
    let cells = sources
        .iter()
        .map(|source| source_cells(cx.model, source))
        .chain(
            ports
                .iter()
                .map(|port| port_cells(cx.model, port, &collisions, ports_read, sources)),
        )
        .collect::<Vec<_>>();
    let keys = sources
        .iter()
        .map(|source| row_key(source.occurrence.as_ref(), source.component_id))
        .chain(
            ports
                .iter()
                .map(|port| row_key(port.occurrence.as_ref(), port.component_id)),
        )
        .collect::<Vec<_>>();
    let columns = HEADS
        .iter()
        .zip(HEAD_HOVERS)
        .enumerate()
        .map(|(index, (head, hover))| {
            // The table's outer columns keep its edge inset, not a cell's
            // pad, between their words and the edge.
            let edge = if index == 0 || index == LAST {
                TABLE_EDGE_INSET - CELL_PAD
            } else {
                0.0
            };
            let width =
                fitted_standard_width(ui, head, cells.iter().filter_map(|row| row.get(index)))
                    + edge;
            // The definition is a name column: as wide as its longest
            // name, and the one that narrows where the table is short of room.
            let column = if index == LAST {
                Column::name(*head, width)
            } else {
                Column::words(*head, width)
            };
            if hover.is_empty() {
                column
            } else {
                column.tooltip(hover)
            }
        })
        .collect::<Vec<_>>();
    let mut groups = Vec::new();
    if !sources.is_empty() {
        groups.push(banded(Group::new("Sources", 0), source_verdict(sources)));
    }
    if !ports.is_empty() {
        groups.push(banded(
            Group::new("RF ports", sources.len()),
            port_verdict(sources, ports).or_else(|| {
                (!collisions.is_empty()).then(|| (shared_numbers(&collisions), Tone::Neutral))
            }),
        ));
    }

    let state_id = egui::Id::new((TABLE_ID, "state"));
    let mut state = ui
        .data(|data| data.get_temp::<TableState>(state_id))
        .unwrap_or_default();
    // The table selects the row the page has selected, which the row's menu
    // and a double-click set too.
    let wanted = cx
        .state
        .selected_stimulus
        .as_ref()
        .map(|(occurrence, id)| row_key(occurrence.as_ref(), *id))
        .and_then(|key| keys.iter().position(|held| *held == key));
    if let Some(row) = wanted
        && state.selected_row() != Some(row)
    {
        state.select(row, keys.get(row).cloned());
    }
    let response = DataTable::new(TABLE_ID, &columns, cells.len())
        .state(&mut state)
        .keys(&keys)
        .groups(&groups)
        .standard_rows()
        .max_height(ui.available_height())
        .show(ui, |index| cells.get(index).cloned().unwrap_or_default());
    // A right-click selects the row whose menu it opens.
    if let Some(request) = &response.context_menu
        && state.selected_row() != Some(request.cell.row)
    {
        state.select(request.cell.row, keys.get(request.cell.row).cloned());
    }
    let selected = state.selected_row();
    ui.data_mut(|data| data.insert_temp(state_id, state));
    if response.selection_changed || response.context_menu.is_some() {
        cx.state.selected_stimulus = selected.and_then(|row| {
            instance_at(sources, ports, row).map(|(occurrence, id)| (occurrence.cloned(), id))
        });
    }

    let menu_id = egui::Id::new((TABLE_ID, "menu"));
    if let Some(request) = &response.context_menu {
        ui.data_mut(|data| data.insert_temp(menu_id, (request.cell.row, request.position)));
        ui.ctx().request_repaint();
    } else if let Some(row) = response.activate
        && let Some((occurrence, component_id)) = instance_at(sources, ports, row)
    {
        // A double-click shows the instance; one on a row this page cannot
        // reach says why on the status line.
        let occurrence = occurrence.cloned();
        match unreachable(cx.model, occurrence.as_ref()) {
            Some(reason) => cx.wb.prompt(reason.to_owned()),
            None => show_in_schematic(cx, occurrence.as_ref(), component_id),
        }
    }
    verbs_menu(ui, cx, sources, ports);
}

/// The instance the row at `row` names, sources first and the ports after
/// them: the occurrence it is reached through and its id there.
fn instance_at<'a>(
    sources: &'a [PlacedSource],
    ports: &'a [PlacedRfPort],
    row: usize,
) -> Option<(Option<&'a InstancePath>, u64)> {
    match sources.get(row) {
        Some(source) => Some((source.occurrence.as_ref(), source.component_id)),
        None => ports
            .get(row - sources.len())
            .map(|port| (port.occurrence.as_ref(), port.component_id)),
    }
}

/// A row's key: the component, under the occurrence it is reached through,
/// since one drawn source reached twice is two rows.
fn row_key(occurrence: Option<&InstancePath>, component_id: u64) -> RowKey {
    RowKey::Text(format!(
        "{}#{component_id}",
        occurrence.map(ToString::to_string).unwrap_or_default()
    ))
}

/// A band with its verdict at the right end, in the warning's ink when it
/// is a finding.
fn banded(group: Group, verdict: Option<(String, Tone)>) -> Group {
    match verdict {
        Some((words, tone)) => group.facts(
            vec![TextRun::Value(words)],
            if tone == Tone::Warn {
                Ink::Caution
            } else {
                Ink::Neutral
            },
        ),
        None => group,
    }
}

/// What the Sources band says its rows amount to.
///
/// The library having published past what these instances copied outranks
/// a source no analysis reads: an unread source still drives the circuit,
/// while a source behind its definition drives it with a card the project no
/// longer describes. A band whose sources are all read says nothing: success
/// is the absence of a status.
fn source_verdict(sources: &[PlacedSource]) -> Option<(String, Tone)> {
    let unread = sources.iter().filter(|source| !source.is_read()).count();
    let adopted = sources
        .iter()
        .filter(|source| source.provenance != ProvenanceState::FromSchematic)
        .count();
    let behind = sources
        .iter()
        .filter(|source| {
            matches!(
                source.provenance,
                ProvenanceState::Behind { .. } | ProvenanceState::ModifiedBehind { .. }
            )
        })
        .count();
    if behind > 0 {
        Some((
            format!("{adopted} adopted \u{00b7} {behind} behind"),
            Tone::Warn,
        ))
    } else if unread > 0 {
        Some(("sources with no reader".to_owned(), Tone::Warn))
    } else {
        None
    }
}

/// What the RF ports band says its rows amount to.
///
/// An RF port is an excitation a plan can read, so a testbench whose every
/// excitation is a placed port is not a design with nothing placed on it.
///
/// Port readership is a finding only when the ports are all there is. A port
/// is a Z0 termination in every analysis, loading the design exactly as a
/// resistor does, so an unread port beside sources that are driving is the
/// ordinary state of an RF testbench swept in the time domain rather than a
/// finding.
///
/// Two ports sharing a number is a finding only once something indexes them:
/// it is a defect the moment a run addresses one by number, and until then
/// it is a bench still being drawn — flagging it before there is an `.sp` to
/// confuse would fire on every second port the moment it is placed.
fn port_verdict(sources: &[PlacedSource], ports: &[PlacedRfPort]) -> Option<(String, Tone)> {
    let read = ports.iter().any(PlacedRfPort::is_read);
    if read && !duplicate_port_numbers(ports).is_empty() {
        Some(("ports share a number".to_owned(), Tone::Warn))
    } else if sources.is_empty() && !read && !ports.is_empty() {
        Some(("ports with no S-parameter run".to_owned(), Tone::Warn))
    } else {
        None
    }
}

/// The port numbers more than one port claims, as the RF ports band states
/// them while nothing reads the ports.
fn shared_numbers(collisions: &[u32]) -> String {
    let numbers: Vec<String> = collisions.iter().map(u32::to_string).collect();
    if collisions.len() == 1 {
        format!("port number {} shared", numbers.join(", "))
    } else {
        format!("port numbers {} shared", numbers.join(", "))
    }
}

/// What a source's Read by cell says on its hover when no analysis that is
/// switched on reads it: what it still does.
fn unread_source_note() -> &'static str {
    "No analysis that is switched on reads this source. It is still in the netlist and still \
     drives the circuit."
}

/// What a port's Read by cell says on its hover when the ports are all the
/// design places and nothing reads them.
///
/// The note states what the port still is rather than only what it is not: a
/// terminator no run indexes is doing half its job, and a reader who has just
/// been told nothing reads it needs to know the other half is unaffected.
fn unread_port_note() -> &'static str {
    "No enabled S-parameter analysis in this test reads this port, and no other analysis \
     addresses a port by number. It is still netlisted, and still terminates the design into \
     the reference impedance it declares."
}

/// What a port's Reference cell says on its hover when another placed port
/// claims its number.
///
/// The number is named rather than counted: the reader's next action is to
/// open the ports carrying it. Which port wins, and whether the run is
/// refused, is the dispatching surface's answer to give — this only states
/// that the design asked one question twice.
fn duplicate_port_note(collisions: &[u32]) -> String {
    let numbers: Vec<String> = collisions.iter().map(u32::to_string).collect();
    let (subject, verb) = if collisions.len() == 1 {
        ("Port number", "is claimed")
    } else {
        ("Port numbers", "are claimed")
    };
    format!(
        "{subject} {} {verb} by more than one placed port. An S-parameter run \
         addresses a port by its number, so the ports sharing one cannot both be \
         the port that run measures.",
        numbers.join(", ")
    )
}

/// What the Occurrence column states for a row reached through `occurrence`:
/// the top cell's name for an instance the top cell places, and the path
/// down from it for one placed below.
///
/// The root's own spelling, a lone `/`, read as a glitch in a column of
/// words; the name says which cell the row stands in, as the bar above names
/// the design.
fn occurrence_words(model: &Model, occurrence: Option<&InstancePath>) -> String {
    match occurrence {
        Some(path) if !path.is_root() => path.to_string(),
        Some(_) => model.workspace.content.simulation_root_reference().cell,
        // Read from the open sheet alone, which is then its own top.
        None => model.workspace.content.active_schematic_reference().cell,
    }
}

/// One source's cells. The reader column carries the finding, so it is the
/// only cell besides the definition that takes a mark.
fn source_cells(model: &Model, source: &PlacedSource) -> Vec<Cell> {
    let (readers, tone) = readers_cell(&source.consumers, ("no reader", Tone::Warn));
    let summary = source.summary();
    let occurrence = occurrence_words(model, source.occurrence.as_ref());
    let identity = row_tooltip(
        &format!(
            "{occurrence} \u{00b7} {} \u{00b7} {summary} \u{00b7} {}",
            source.reference, source.definition_cell
        ),
        elsewhere(model, source.occurrence.as_ref()),
    );
    let mut reading = reader_lines(
        &source.consumers,
        "No analysis in this test names this source, and none reads every source.",
    );
    if !source.is_read() {
        reading.push('\n');
        reading.push_str(unread_source_note());
    }
    vec![
        Cell::text(source.reference.clone()).hint(identity),
        Cell::text(source.quantity()),
        Cell::code(occurrence),
        Cell::text(summary),
        Cell::code(source.nets.join(" \u{2192} ")),
        marked(Cell::text(readers), tone).hint(reading),
        marked(
            Cell::text(source.definition_cell.clone()),
            definition_tone(source.provenance),
        ),
    ]
}

/// One RF port's cells, in the columns the source rows above it use.
///
/// The unread cell is stated rather than flagged. A port no `.sp` run indexes
/// is still terminating the design, which is not the case a `no reader` warning
/// was written for, and painting every termination in a time-domain testbench
/// as a finding is how a page stops being read.
fn port_cells(
    model: &Model,
    port: &PlacedRfPort,
    collisions: &[u32],
    read: bool,
    sources: &[PlacedSource],
) -> Vec<Cell> {
    let (readers, tone) = readers_cell(&port.consumers, ("no S-parameter run", Tone::Neutral));
    let summary = port.summary();
    let occurrence = occurrence_words(model, port.occurrence.as_ref());
    let mut identity = row_tooltip(
        &format!(
            "{occurrence} \u{00b7} {} \u{00b7} port {} \u{00b7} {summary}",
            port.reference, port.port_number
        ),
        elsewhere(model, port.occurrence.as_ref()),
    );
    let shared = collisions.contains(&port.port_number);
    if shared {
        identity.push('\n');
        identity.push_str(&duplicate_port_note(&[port.port_number]));
    }
    let mut reading = reader_lines(
        &port.consumers,
        "No S-parameter analysis in this test reads this port.",
    );
    if sources.is_empty() && !read {
        reading.push('\n');
        reading.push_str(unread_port_note());
    }
    let reference = Cell::text(port.reference.clone());
    let reference = if shared && read {
        reference.marked(Problem::Warning)
    } else {
        reference
    };
    vec![
        reference.hint(identity),
        Cell::text(port.quantity()),
        Cell::code(occurrence),
        Cell::text(summary),
        Cell::code(port.nets.join(" \u{2192} ")),
        marked(Cell::text(readers), tone).hint(reading),
        Cell::empty(),
    ]
}

/// A cell whose tone is a finding behind the warning's mark, its hint read
/// with the row.
fn marked(cell: Cell, tone: Tone) -> Cell {
    if tone == Tone::Warn {
        cell.marked(Problem::Warning)
    } else {
        cell
    }
}

/// What the Definition cell's mark says.
///
/// Only a state a reader has to act on takes a mark. `behind` and
/// `definition removed` are the library having moved out from under the
/// instance, which is a finding; `modified` is a deliberate local edit, which
/// the cell's words already state; everything else is the ordinary state and
/// stays in the metadata register with the cells beside it.
fn definition_tone(provenance: ProvenanceState) -> Tone {
    match provenance {
        ProvenanceState::Behind { .. }
        | ProvenanceState::ModifiedBehind { .. }
        | ProvenanceState::Removed { .. } => Tone::Warn,
        ProvenanceState::Modified { .. }
        | ProvenanceState::FromSchematic
        | ProvenanceState::Adopted { .. } => Tone::Neutral,
    }
}

/// One verb a source row offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SourceVerb {
    /// Show the drawing with the instance selected and centred, as a
    /// double-click on the row does.
    Show,
    /// Select the instance and open Component Properties on it.
    Properties,
    /// Show the named definition in the Stimulus Library workspace.
    OpenDefinition(String),
    /// Copy the library's current revision of the adopted definition back onto
    /// this instance, in one undo group.
    Readopt(String),
}

impl SourceVerb {
    /// The row a reader picks, in the words the menu shows.
    ///
    /// Named `row_label` rather than `label` because the studio's font guard
    /// scans this tree for `.label(` with an argument and flags every hit that
    /// names no font: a getter that hands back a word is not a call that paints
    /// one, and the guard is worth more than the shorter name.
    fn row_label(&self, provenance: ProvenanceState) -> String {
        match self {
            Self::Show => "Show in schematic".to_owned(),
            Self::Properties => "Properties".to_owned(),
            Self::OpenDefinition(_) => "Open in Stimulus Library".to_owned(),
            Self::Readopt(_) => match provenance {
                ProvenanceState::Behind { library, .. }
                | ProvenanceState::ModifiedBehind { library, .. } => {
                    format!("Re-adopt r{library}")
                }
                ProvenanceState::Modified { from } => format!("Re-adopt r{from}"),
                _ => "Re-adopt".to_owned(),
            },
        }
    }
}

/// The verbs this row offers, in the order they are listed.
///
/// Every source row offers to show its instance on the schematic and
/// Properties, because every source is drawn and has an editor. The other two
/// are the provenance's own answers — a definition the library still holds
/// can be opened, and an instance that has drifted can be re-adopted — so
/// nothing here re-derives a lifecycle word.
fn source_verbs(source: &PlacedSource) -> Vec<SourceVerb> {
    let mut verbs = vec![SourceVerb::Show, SourceVerb::Properties];
    let held = source.definition.as_ref().filter(|_| {
        !matches!(source.provenance, ProvenanceState::Removed { .. })
            && source.provenance != ProvenanceState::FromSchematic
    });
    if let Some(definition) = held {
        verbs.push(SourceVerb::OpenDefinition(definition.clone()));
        if source.provenance.offers_readoption() {
            verbs.push(SourceVerb::Readopt(definition.clone()));
        }
    }
    verbs
}

/// The menu a right-click opened on a row, where it pressed, and the verb
/// taken from it acted on. A port's row offers only to show the port.
///
/// The verbs that act on the instance need it on the sheet in front of the
/// reader, so they are greyed, with why, on a row drawn inside another sheet;
/// the library's definition opens from anywhere.
fn verbs_menu(
    ui: &Ui,
    cx: &mut Cx<'_, SimulateFeature>,
    sources: &[PlacedSource],
    ports: &[PlacedRfPort],
) {
    let menu_id = egui::Id::new((TABLE_ID, "menu"));
    let Some((row, at)) = ui.data(|data| data.get_temp::<(usize, egui::Pos2)>(menu_id)) else {
        return;
    };
    let Some((occurrence, component_id)) = instance_at(sources, ports, row) else {
        ui.data_mut(|data| data.remove::<(usize, egui::Pos2)>(menu_id));
        return;
    };
    let occurrence = occurrence.cloned();
    let source = sources.get(row);
    let (verbs, provenance) = source.map_or_else(
        || (vec![SourceVerb::Show], ProvenanceState::FromSchematic),
        |source| (source_verbs(source), source.provenance),
    );
    let unreachable = unreachable(cx.model, occurrence.as_ref());
    let mut open = true;
    let mut taken = None;
    crate::ui::widgets::menu_popup_at(
        menu_id,
        ui.ctx().clone(),
        egui::PopupAnchor::Position(at),
        egui::LayerId::new(egui::Order::Foreground, menu_id),
    )
    .open_bool(&mut open)
    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
    .show(|ui| {
        for verb in &verbs {
            let unavailable = verb_unavailable(verb, unreachable);
            let response = ui.add_enabled(
                unavailable.is_none(),
                egui::Button::new(verb.row_label(provenance)),
            );
            let response = match unavailable {
                Some(reason) => response.on_disabled_hover_text(reason),
                None => response,
            };
            if response.clicked() {
                taken = Some(verb.clone());
            }
        }
    });
    if !open || taken.is_some() {
        ui.data_mut(|data| data.remove::<(usize, egui::Pos2)>(menu_id));
    }
    if let Some(verb) = taken {
        take(cx, occurrence, component_id, verb);
    }
}

/// Act on the instance `component_id` reached through `occurrence`.
fn take(
    cx: &mut Cx<'_, SimulateFeature>,
    occurrence: Option<InstancePath>,
    component_id: u64,
    verb: SourceVerb,
) {
    match verb {
        SourceVerb::Show => show_in_schematic(cx, occurrence.as_ref(), component_id),
        SourceVerb::Properties => cx.wb.outbox.push(OpenPropertyEditor {
            component_id,
            occurrence,
        }),
        SourceVerb::OpenDefinition(definition) => {
            cx.wb.outbox.push(OpenStimulusDefinition(definition));
        }
        SourceVerb::Readopt(definition) => {
            readopt(cx, occurrence.as_ref(), component_id, &definition);
        }
    }
}

/// The page's verbs on Simulate's bar, acting on the selected row, in the
/// order its menu lists them: each greyed, with why, while the row does not
/// offer it.
pub(super) fn bar(ui: &mut Ui, cx: &Cx<'_, SimulateFeature>) -> Option<SourceVerb> {
    let (sources, ports) = super::pages::design_excitations(cx.model);
    let row = cx
        .state
        .selected_stimulus
        .as_ref()
        .and_then(|(occurrence, id)| {
            (0..sources.len() + ports.len()).find(|row| {
                instance_at(&sources, &ports, *row)
                    .is_some_and(|(held, held_id)| held == occurrence.as_ref() && held_id == *id)
            })
        });
    let source = row.and_then(|row| sources.get(row));
    let offered = match (row, source) {
        (Some(_), Some(source)) => source_verbs(source),
        (Some(_), None) => vec![SourceVerb::Show],
        (None, _) => Vec::new(),
    };
    let provenance = source.map_or(ProvenanceState::FromSchematic, |source| source.provenance);
    let unreachable = row
        .and_then(|row| instance_at(&sources, &ports, row))
        .and_then(|(occurrence, _)| unreachable(cx.model, occurrence));
    let definition = source
        .and_then(|source| source.definition.clone())
        .unwrap_or_default();
    let verbs = [
        SourceVerb::Show,
        SourceVerb::Properties,
        SourceVerb::OpenDefinition(definition.clone()),
        SourceVerb::Readopt(definition),
    ];
    let mut taken = None;
    for (index, verb) in verbs.into_iter().enumerate() {
        let why = if row.is_none() {
            Some("Select a source first.")
        } else if !offered.contains(&verb) {
            Some(match (&verb, source) {
                (_, None) => "An RF port is only shown on the schematic.",
                (SourceVerb::Readopt(_), Some(_)) => {
                    "The source is as its Stimulus Library definition has it."
                }
                _ => "The source copied no Stimulus Library definition.",
            })
        } else {
            verb_unavailable(&verb, unreachable)
        };
        let label = verb.row_label(provenance);
        let pressed = ui
            .push_id(("stimuli verb", index), |ui| {
                Button::new(&label).unavailable(why).show(ui).clicked()
            })
            .inner;
        if pressed {
            taken = Some(verb);
        }
    }
    taken
}

/// Act on the selected row with the verb its bar pressed.
pub(super) fn hold_presses(cx: &mut Cx<'_, SimulateFeature>, verb: Option<SourceVerb>) {
    if let (Some(verb), Some((occurrence, component_id))) =
        (verb, cx.state.selected_stimulus.clone())
    {
        take(cx, occurrence, component_id, verb);
    }
}

/// Why `verb` cannot act on a row whose instance is drawn inside another
/// sheet, which `unreachable` says: the verbs that act on the instance need
/// it on the sheet in front of the reader, and the library's definition does
/// not.
fn verb_unavailable(verb: &SourceVerb, unreachable: Option<&'static str>) -> Option<&'static str> {
    match verb {
        SourceVerb::Show | SourceVerb::Properties | SourceVerb::Readopt(_) => unreachable,
        SourceVerb::OpenDefinition(_) => None,
    }
}

/// Why the instance of a row reached through `occurrence` cannot be selected
/// from here: it is drawn inside a sheet other than the one on screen.
fn unreachable(model: &Model, occurrence: Option<&InstancePath>) -> Option<&'static str> {
    elsewhere(model, occurrence).is_some().then_some(
        "It is drawn inside another sheet. Open that sheet from the design navigator's \
         Excitations rail first.",
    )
}

/// The occurrence a row is drawn in when that is not the one on screen.
///
/// `None` means the row's instance is in the buffer in front of the reader, so
/// the page's own select-and-centre transaction reaches it.
fn elsewhere<'a>(model: &Model, occurrence: Option<&'a InstancePath>) -> Option<&'a InstancePath> {
    occurrence.filter(|occurrence| **occurrence != model.workspace.content.occurrence_path())
}

/// The `Read by` cell: who reads this row, and whether that is a finding.
///
/// Only the instances the run contains are counted. A disabled one is named in
/// the hover, marked disabled, because it is the thing a reader re-enables to
/// change this answer — and it still shows here, because a plan holding a
/// disabled reader is a different situation from one holding none.
///
/// `nothing_reads` is the one part the two row kinds disagree on: a source no
/// analysis reads is a finding, and a port no analysis reads is a termination.
fn readers_cell(
    consumers: &[SourceConsumer],
    nothing_reads: (&'static str, Tone),
) -> (String, Tone) {
    let reading: Vec<&SourceConsumer> = consumers
        .iter()
        .filter(|consumer| consumer.reads())
        .collect();
    let disabled = consumers.len() - reading.len();
    match reading.len() {
        0 if disabled > 0 => (
            format!("no reader \u{00b7} {disabled} disabled"),
            Tone::Warn,
        ),
        0 => (nothing_reads.0.to_owned(), nothing_reads.1),
        1 => (
            format!("{} \u{00b7} {}", reading[0].analysis, reading[0].role),
            Tone::Neutral,
        ),
        // The roles differ once whole-design readers are listed beside named
        // ones, and naming the first consumer's role for all of them would
        // state a part the other analyses do not play. The hover has room
        // for the full reading.
        count => {
            let first = reading[0].role;
            let uniform = reading.iter().all(|consumer| consumer.role == first);
            (
                if uniform {
                    format!("{count} analyses \u{00b7} {first}")
                } else {
                    format!("{count} analyses")
                },
                Tone::Neutral,
            )
        }
    }
}

/// Everything the Read by cell had to shorten: every reader and the part it
/// plays, a disabled one marked so.
fn reader_lines(consumers: &[SourceConsumer], nothing_reads: &str) -> String {
    if consumers.is_empty() {
        return nothing_reads.to_owned();
    }
    consumers
        .iter()
        .map(|consumer| {
            format!(
                "{} \u{00b7} {}{}",
                consumer.analysis,
                consumer.role,
                if consumer.reads() {
                    ""
                } else {
                    " \u{00b7} disabled"
                }
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The Reference cell's hover: the row's whole identity, and what a
/// double-click does.
///
/// The closing line follows the occurrence. A row on the sheet in front of the
/// reader is shown on the schematic by a double-click; a row inside a child
/// master is reached by descending to that occurrence first, which the Design
/// navigator's excitation rail does — so the line names the occurrence rather
/// than promising a selection this page cannot make.
fn row_tooltip(identity: &str, elsewhere: Option<&InstancePath>) -> String {
    let click = elsewhere.map_or_else(
        || "Double-click to show it on the schematic.".to_owned(),
        |occurrence| {
            format!(
                "It is drawn inside {occurrence}. Open that occurrence from the design \
                 navigator's Excitations rail to select it."
            )
        },
    );
    format!("{identity}\n{click}")
}

/// Select the row, select the instance and centre the drawing on it, then
/// show the drawing.
///
/// The transaction itself is
/// [`rspice_app_workbench::workbench::app::reveal::placed_instance_in`], which every
/// list that names an instance elsewhere comes through; the hover on this
/// page is what says which occurrence to descend to when the row's instance is
/// not in the buffer on screen.
fn show_in_schematic(
    cx: &mut Cx<'_, SimulateFeature>,
    occurrence: Option<&InstancePath>,
    component_id: u64,
) {
    cx.state.selected_stimulus = Some((occurrence.cloned(), component_id));
    rspice_app_workbench::workbench::app::reveal::placed_instance_in(
        cx.model,
        cx.wb,
        occurrence,
        component_id,
    );
}

/// Show the instance in the design and re-adopt `definition` onto it, as the
/// model's one re-adoption transaction, with its sentence on the status bar.
/// The row's other verbs open the property editor or the Stimulus Library,
/// which the shell answers as requests.
fn readopt(
    cx: &mut Cx<'_, SimulateFeature>,
    occurrence: Option<&InstancePath>,
    component_id: u64,
    definition: &str,
) {
    show_in_schematic(cx, occurrence, component_id);
    match cx.model.readopt_stimulus(component_id, definition) {
        Ok(line) | Err(line) => cx.wb.prompt(line),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ProvenanceState, SourceVerb, Tone, definition_tone, duplicate_port_note, port_verdict,
        readers_cell, source_verbs, source_verdict,
    };
    use crate::simulation::placed_sources::{placed_rf_ports, placed_sources};
    use crate::simulation::plan::{AnalysisKind, SimulationPlan};
    use crate::state::stimulus_library::definition::StimulusDefinition;
    use crate::state::stimulus_library::draft::DefinitionDraft;
    use crate::state::{Component, ComponentType, Point, SchematicState, StimulusLibrary};

    fn schematic_with(components: Vec<Component>) -> SchematicState {
        let mut schematic = SchematicState::default();
        schematic.document_mut_for_test().components = components;
        schematic
    }

    fn rf_port(id: u64, name: &str, params: &str) -> Component {
        let mut component =
            Component::new(id, ComponentType::RfPort, Point::origin()).with_name_value(name, "");
        component.params = params.to_owned();
        component
    }

    fn plan_with(kind: AnalysisKind, enabled: bool) -> SimulationPlan {
        let mut plan = SimulationPlan::empty();
        let (instance, _) = plan.insert(kind).expect("the fixture analysis inserts");
        plan.set_enabled(instance, enabled)
            .expect("the fixture analysis takes its enabled flag");
        plan
    }

    /// An S-parameter testbench places its excitations as RF ports, and this
    /// page told the reader the design places no sources at all — a warning, on
    /// the correct setup of the flow the product is sharpest at. Driven is the
    /// normal state, so the card says nothing.
    #[test]
    fn an_s_parameter_bench_driven_by_ports_states_nothing() {
        let schematic =
            schematic_with(vec![rf_port(1, "P1", "port=1"), rf_port(2, "P2", "port=2")]);
        let ports = placed_rf_ports(&schematic, Some(&plan_with(AnalysisKind::SParameter, true)));
        assert_eq!(port_verdict(&[], &ports), None);
    }

    /// The note names the numbers, because they are what the reader opens next.
    #[test]
    fn the_duplicate_port_note_names_the_numbers_it_found() {
        let one = duplicate_port_note(&[2]);
        assert!(one.starts_with("Port number 2 is claimed"), "{one}");

        let many = duplicate_port_note(&[1, 3]);
        assert!(many.starts_with("Port numbers 1, 3 are claimed"), "{many}");
    }

    /// A collision is a finding once something indexes the ports, and a bench
    /// still being drawn is not.
    #[test]
    fn colliding_port_numbers_are_a_finding_only_once_a_run_reads_them() {
        let schematic =
            schematic_with(vec![rf_port(1, "P1", "port=1"), rf_port(2, "P2", "port=1")]);

        let read = placed_rf_ports(&schematic, Some(&plan_with(AnalysisKind::SParameter, true)));
        assert_eq!(
            port_verdict(&[], &read),
            Some(("ports share a number".to_owned(), Tone::Warn))
        );

        let unread = placed_rf_ports(&schematic, None);
        assert_eq!(
            port_verdict(&[], &unread),
            Some(("ports with no S-parameter run".to_owned(), Tone::Warn)),
            "with nothing indexing them the bench is unfinished, not miswired"
        );
    }

    /// Ports and no run that reads them is the one finding a ports-only bench
    /// can carry, and a disabled `.sp` is the same finding: the run this plan
    /// would dispatch does not contain it.
    #[test]
    fn ports_are_a_finding_when_nothing_reads_them_and_they_are_all_there_is() {
        let schematic = schematic_with(vec![rf_port(1, "P1", "port=1")]);
        for plan in [
            None,
            Some(plan_with(AnalysisKind::SParameter, false)),
            Some(plan_with(AnalysisKind::Transient, true)),
        ] {
            let ports = placed_rf_ports(&schematic, plan.as_ref());
            assert_eq!(
                port_verdict(&[], &ports),
                Some(("ports with no S-parameter run".to_owned(), Tone::Warn)),
                "{plan:?}"
            );
        }
    }

    /// The source verdicts are unchanged by any of this, including beside a
    /// port that nothing reads: a termination in a transient testbench is the
    /// ordinary state, not a finding.
    #[test]
    fn the_source_verdicts_are_what_they_were() {
        let schematic = schematic_with(vec![
            Component::new(1, ComponentType::VoltageSourcePulse, Point::origin())
                .with_name_value("V1", "0"),
            rf_port(2, "P1", "port=1"),
        ]);
        let transient = plan_with(AnalysisKind::Transient, true);
        let sources = placed_sources(&schematic, &StimulusLibrary::default(), Some(&transient));
        let ports = placed_rf_ports(&schematic, Some(&transient));
        assert_eq!(
            source_verdict(&sources),
            None,
            "every source read is the normal state, and states nothing"
        );
        assert_eq!(
            port_verdict(&sources, &ports),
            None,
            "a termination beside driving sources is the ordinary state"
        );
    }

    /// An AC analysis solves an operating point, which reads the supply's DC
    /// value: a plan with only AC reads VDD, and the page warns about nothing.
    #[test]
    fn a_plan_with_only_ac_reads_the_supply_and_warns_about_nothing() {
        let schematic = schematic_with(vec![
            Component::new(1, ComponentType::VoltageSource, Point::origin())
                .with_name_value("VDD", "1.8"),
        ]);
        let ac_only = plan_with(AnalysisKind::Ac, true);
        let ac = ac_only.instances()[0].display_name().to_owned();
        let sources = placed_sources(&schematic, &StimulusLibrary::default(), Some(&ac_only));

        assert_eq!(source_verdict(&sources), None);
        assert_eq!(
            readers_cell(&sources[0].consumers, ("no reader", Tone::Warn)),
            (format!("{ac} \u{00b7} DC bias"), Tone::Neutral)
        );
    }

    /// A design fixture whose one source has adopted `definition`, with the
    /// library holding `library_revision` of it.
    fn adopted_design(library_revision: u32) -> (SchematicState, StimulusLibrary) {
        let mut definition = StimulusDefinition::new(
            "sensor_drive",
            ComponentType::VoltageSourceSin,
            crate::state::stimulus_library::now_unix_ms,
        )
        .expect("definition");
        definition.value = "0".to_owned();
        definition.params = "va=3m freq=1k".to_owned();
        let mut component = Component::new(1, ComponentType::VoltageSourceSin, Point::origin())
            .with_name_value("V1", "0");
        definition
            .adopt_onto(&mut component)
            .expect("the fixture instance is of the definition's own type");
        let mut library = StimulusLibrary::default();
        library.insert(definition.clone()).expect("insert");
        // Published through the library itself: `apply` is the one verb that
        // advances a revision, so a fixture that moved the number some other
        // way would be testing a state the product cannot reach.
        let mut draft = DefinitionDraft::new(definition);
        for revision in 1..library_revision {
            draft.edit(|working| working.params = format!("va={revision}m freq=1k"));
            library.apply(&mut draft, crate::state::stimulus_library::now_unix_ms);
        }
        (schematic_with(vec![component]), library)
    }

    /// The Definition column states which definition an instance copied and
    /// where it stands, in the library's own words rather than the page's.
    #[test]
    fn the_definition_cell_is_the_provenance_state_the_library_reports() {
        let (schematic, library) = adopted_design(1);
        let sources = placed_sources(&schematic, &library, None);
        let source = sources.first().expect("the fixture places one source");
        assert_eq!(source.definition.as_deref(), Some("sensor_drive"));
        assert_eq!(source.provenance, ProvenanceState::Adopted { revision: 1 });
        assert_eq!(source.definition_cell, "sensor_drive · r1");
        assert_eq!(definition_tone(source.provenance), Tone::Neutral);

        let (schematic, library) = adopted_design(3);
        let sources = placed_sources(&schematic, &library, None);
        let source = sources.first().expect("the fixture places one source");
        assert_eq!(
            source.provenance,
            ProvenanceState::Behind {
                adopted: 1,
                library: 3
            }
        );
        assert_eq!(source.definition_cell, "sensor_drive · r1 · library r3");
        assert_eq!(definition_tone(source.provenance), Tone::Warn);
    }

    /// An instance drawn on the sheet adopted nothing, so its cell says so and
    /// its verbs are the ones every source has: its place on the schematic
    /// and its editor.
    #[test]
    fn a_source_that_adopted_nothing_offers_only_its_place_and_its_editor() {
        let schematic = schematic_with(vec![
            Component::new(1, ComponentType::VoltageSourcePulse, Point::origin())
                .with_name_value("V1", "0"),
        ]);
        let sources = placed_sources(&schematic, &StimulusLibrary::default(), None);
        let source = sources.first().expect("the fixture places one source");
        assert_eq!(source.provenance, ProvenanceState::FromSchematic);
        assert_eq!(source.definition_cell, "From schematic");
        assert_eq!(
            source_verbs(source),
            vec![SourceVerb::Show, SourceVerb::Properties]
        );
        assert_eq!(
            SourceVerb::Show.row_label(source.provenance),
            "Show in schematic"
        );
    }

    /// Re-adoption is offered exactly when the model says it would change
    /// something, and the verb names the revision it would copy.
    #[test]
    fn the_readopt_verb_appears_only_once_the_library_has_moved_past_the_copy() {
        let (schematic, library) = adopted_design(1);
        let current = placed_sources(&schematic, &library, None);
        let current = current.first().expect("one source");
        assert_eq!(
            source_verbs(current),
            vec![
                SourceVerb::Show,
                SourceVerb::Properties,
                SourceVerb::OpenDefinition("sensor_drive".to_owned())
            ],
            "an instance holding the library's own revision has nothing to re-adopt"
        );

        let (schematic, library) = adopted_design(4);
        let behind = placed_sources(&schematic, &library, None);
        let behind = behind.first().expect("one source");
        assert_eq!(
            source_verbs(behind),
            vec![
                SourceVerb::Show,
                SourceVerb::Properties,
                SourceVerb::OpenDefinition("sensor_drive".to_owned()),
                SourceVerb::Readopt("sensor_drive".to_owned())
            ]
        );
        assert_eq!(
            SourceVerb::Readopt("sensor_drive".to_owned()).row_label(behind.provenance),
            "Re-adopt r4"
        );
    }

    /// The chip counts the drift, because that is the finding a reader can act
    /// on from this page. An unread source still drives the circuit; a source
    /// behind its definition drives it with a card the project no longer holds.
    #[test]
    fn the_chip_counts_adopters_that_are_behind_their_definition() {
        let (schematic, library) = adopted_design(2);
        let sources = placed_sources(&schematic, &library, None);
        assert_eq!(
            source_verdict(&sources),
            Some(("1 adopted · 1 behind".to_owned(), Tone::Warn))
        );

        let (schematic, library) = adopted_design(1);
        let sources = placed_sources(&schematic, &library, None);
        assert_eq!(
            source_verdict(&sources),
            Some(("sources with no reader".to_owned(), Tone::Warn)),
            "with nothing behind, the page states the finding it always stated"
        );
    }
}
