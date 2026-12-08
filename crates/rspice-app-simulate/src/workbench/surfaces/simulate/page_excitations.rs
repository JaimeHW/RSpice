//! Stimuli: what drives the design the open test runs, and what reads it.
//!
//! The rows are the open test's own: the design its configuration reaches,
//! every excitation it places at every occurrence, each source as this test
//! drives it. Two tests that run two configurations list two sets of rows.
//!
//! Beside what the drawing drives a source with, the Driven by cell says what
//! this test drives it with, and is the select that changes it: As drawn, or
//! a stimulus of the same quantity from the Stimulus Library. A choice
//! changes this test only, as one step of its Undo; the drawing is never
//! changed. A source drawn inside a cell is shared by every instance of that
//! cell, so its cell says which cell it is drawn in instead.
//!
//! A row has no control of its own beside that cell. Simulate's bar acts on
//! the selected rows, and so does a row's right-click menu: Show in schematic,
//! Assign stimulus… and Open in Stimulus Library. The selection is kept per
//! test, and the selected sources' waveforms are drawn under the table on one
//! time axis, to check the right stimulus is on the right input.
//!
//! The two lists are one table, a band each. A reader asking what drives this
//! circuit is asking one question, and a port is an answer to it: the Drawn
//! column states what each row applies, a waveform for a source and a
//! termination for a port, and each band says what its rows amount to.

use std::collections::HashMap;

use egui::Ui;

use crate::product::SimulationPlanId;
use crate::simulation::placed_sources::{
    Following, PlacedRfPort, PlacedSource, SourceConsumer, TestDrive, duplicate_port_numbers,
};
use crate::state::InstancePath;
use crate::ui::icons::Icon;
use crate::ui::widgets::Problem;
use crate::ui::widgets::table::{
    CELL_PAD, Cell, Column, DataTable, Group, RowKey, TABLE_EDGE_INSET, TableState, TextRun,
    Tone as Ink, fitted_standard_width,
};
use crate::workbench::app_state::Model;
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::SimulateFeature;
use rspice_simulation_contract::run_set::{AxisTarget, PRINCIPAL_VALUE, RunSetDimension};

use super::page_kit::Tone;

mod overlay;
#[cfg(test)]
mod tests;
mod verbs;

pub(super) use verbs::{bar, hold_presses};

/// The table's name, under which it keeps its menu.
const TABLE_ID: &str = "simulation.stimuli";

/// What the Driven by cell reads for a source this test drives as drawn.
const AS_DRAWN: &str = "As drawn";

/// The table's columns, in the page's order.
///
/// The occurrence sits beside the reference because it qualifies it: `V1` is
/// not a name in a hierarchical design until the path in front of it is read,
/// and two rows can carry one reference. What the drawing drives stands
/// beside what the test drives, so the two are read across one line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Col {
    Reference,
    Kind,
    Occurrence,
    Drawn,
    DrivenBy,
    Ac,
    Terminals,
    ReadBy,
}

impl Col {
    const ALL: [Self; 8] = [
        Self::Reference,
        Self::Kind,
        Self::Occurrence,
        Self::Drawn,
        Self::DrivenBy,
        Self::Ac,
        Self::Terminals,
        Self::ReadBy,
    ];

    const fn index(self) -> usize {
        self as usize
    }

    const fn head(self) -> &'static str {
        match self {
            Self::Reference => "Reference",
            Self::Kind => "Kind",
            Self::Occurrence => "Occurrence",
            Self::Drawn => "Drawn",
            Self::DrivenBy => "Driven by",
            Self::Ac => "AC",
            Self::Terminals => "Terminals",
            Self::ReadBy => "Read by",
        }
    }

    /// What the head stands for, on its hover.
    const fn hover(self) -> &'static str {
        match self {
            Self::Reference => "Its reference on the schematic, such as V1 or P1.",
            Self::Kind => "V for a voltage source, I for a current source, P for an RF port.",
            Self::Occurrence => {
                "The sheet the run reaches it through: the top cell, by name, or the path down \
                 from it."
            }
            Self::Drawn => {
                "What the drawing drives it with: its own waveform and key figure, or the \
                 Stimulus Library stimulus it follows; a port's termination and its reference \
                 impedance."
            }
            Self::DrivenBy => {
                "What this test drives it with: As drawn, or a stimulus of the same quantity \
                 this test chooses. A choice changes this test only, and the drawing stays as \
                 it is."
            }
            Self::Ac => {
                "The small-signal drive an AC analysis applies, as magnitude \u{2220} phase."
            }
            Self::Terminals => "The nets it connects, in pin order.",
            Self::ReadBy => {
                "The analyses that are switched on and read it, and the part it plays in each; \
                 then the Corners & sweeps rows that set it."
            }
        }
    }
}

/// What the page keeps between frames. Runtime-only: the test holds its
/// choices, this holds how the reader is looking at them.
#[derive(Debug, Clone, Default)]
pub struct StimuliPage {
    /// Each test's table, by test: a test opened again finds the rows it
    /// left selected.
    tables: HashMap<Option<SimulationPlanId>, TableState>,
    /// The row whose menu is up, and where.
    menu: Option<(usize, egui::Pos2)>,
    /// The row whose Driven by select is open, and where.
    select: Option<(usize, egui::Pos2)>,
    /// Where the stimuli Assign stimulus… offers for the selection are up.
    assign: Option<egui::Pos2>,
}

impl StimuliPage {
    /// The components the selected rows of `test`'s table name, the lead
    /// first.
    #[must_use]
    pub fn selected(&self, test: Option<SimulationPlanId>) -> Vec<u64> {
        self.tables.get(&test).map_or_else(Vec::new, |table| {
            table
                .selected_keys()
                .into_iter()
                .filter_map(component_of)
                .collect()
        })
    }

    /// The selected rows of `test`'s table that are rows of `count`, in the
    /// page's order with the lead first.
    fn selected_rows(&self, test: Option<SimulationPlanId>, count: usize) -> Vec<usize> {
        self.tables.get(&test).map_or_else(Vec::new, |table| {
            table
                .selected_rows()
                .into_iter()
                .filter(|row| *row < count)
                .collect()
        })
    }
}

/// The test the page shows, by which its selection is kept.
fn open_test(model: &Model) -> Option<SimulationPlanId> {
    model.active_plan_revision().map(|(test, _)| test)
}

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
    let columns = columns(ui, &cells);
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

    let test = open_test(cx.model);
    let selected = cx.state.stimuli.selected_rows(test, cells.len());
    let drawn = overlay::Overlay::of(cx.model, sources, &selected);
    let status = (!sources.is_empty()).then(|| status_line(sources));
    let below = drawn.height() + if status.is_some() { STATUS_HEIGHT } else { 0.0 };
    let table = cx.state.stimuli.tables.entry(test).or_default();
    let response = DataTable::new(TABLE_ID, &columns, cells.len())
        .state(table)
        .keys(&keys)
        .groups(&groups)
        .standard_rows()
        .multi_select()
        .max_height((ui.available_height() - below).max(MIN_TABLE_HEIGHT))
        .show(ui, |index| cells.get(index).cloned().unwrap_or_default());
    // A right-click on a row outside the selection selects the row whose
    // menu it opens.
    if let Some(request) = &response.context_menu
        && !table.is_selected(request.cell.row)
    {
        table.select(request.cell.row, keys.get(request.cell.row).cloned());
    }

    let page = &mut cx.state.stimuli;
    if let Some(request) = &response.context_menu {
        page.menu = Some((request.cell.row, request.position));
        ui.ctx().request_repaint();
    } else if let Some((row, column)) = response.edit
        && column == Col::DrivenBy.index()
        && sources.get(row).is_some_and(PlacedSource::on_testbench)
    {
        // Under the cell, its left edge on the cell's; a row the table did
        // not draw this frame hangs it from the table's top left.
        let at = response
            .edit_rect
            .map_or_else(|| ui.min_rect().left_top(), |cell| cell.left_bottom());
        page.select = Some((row, at));
        ui.ctx().request_repaint();
    } else if let Some(row) = response.activate
        && let Some((occurrence, component_id)) = instance_at(sources, ports, row)
    {
        // A double-click shows the instance, in whichever sheet it is drawn.
        let occurrence = occurrence.cloned();
        verbs::show_in_schematic(cx, occurrence.as_ref(), component_id);
    }

    if let Some(status) = status {
        ui.add_space(STATUS_GAP);
        ui.horizontal(|ui| {
            ui.add_space(TABLE_EDGE_INSET);
            let _ = super::page_kit::note_line(ui, &status, Tone::Neutral);
        });
    }
    drawn.show(ui, cx.model);
    verbs::row_menu(ui, cx, sources, ports);
    verbs::driven_select(ui, cx, sources);
    verbs::assign_menu(ui, cx, sources, ports);
}

/// The least height the table keeps when the plot under it is tall.
const MIN_TABLE_HEIGHT: f32 = 120.0;
/// Air between the table and the status line.
const STATUS_GAP: f32 = 6.0;
/// The status line's height, its gap above it included.
const STATUS_HEIGHT: f32 = 26.0;

/// Every column as wide as its widest words. Read by takes the width the
/// others leave and is never narrower than its words; where the table is
/// short of room, Occurrence, Drawn and Terminals narrow instead.
fn columns(ui: &Ui, cells: &[Vec<Cell>]) -> Vec<Column> {
    Col::ALL
        .into_iter()
        .map(|col| {
            let index = col.index();
            // The table's outer columns keep its edge inset, not a cell's
            // pad, between their words and the edge.
            let edge = if col == Col::Reference || col == Col::ReadBy {
                TABLE_EDGE_INSET - CELL_PAD
            } else {
                0.0
            };
            let fitted = fitted_standard_width(
                ui,
                col.head(),
                cells.iter().filter_map(|row| row.get(index)),
            ) + edge;
            let column = match col {
                Col::Occurrence | Col::Drawn | Col::Terminals => Column::name(
                    col.head(),
                    fitted_standard_width(ui, col.head(), std::iter::empty()) + edge,
                ),
                Col::ReadBy => Column::reading(col.head(), fitted),
                Col::Reference | Col::Kind | Col::DrivenBy | Col::Ac => {
                    Column::words(col.head(), fitted)
                }
            };
            column.tooltip(col.hover())
        })
        .collect()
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

/// The component a [`row_key`] names.
fn component_of(key: &RowKey) -> Option<u64> {
    match key {
        RowKey::Text(key) => key.rsplit_once('#')?.1.parse().ok(),
        RowKey::Number(_) => None,
    }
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

/// How many sources this test drives differently from the drawing, and
/// which.
fn status_line(sources: &[PlacedSource]) -> String {
    let chosen = sources
        .iter()
        .filter(|source| source.test.is_chosen())
        .map(|source| source.reference.as_str())
        .collect::<Vec<_>>();
    let Some((last, rest)) = chosen.split_last() else {
        return "This test drives every source as drawn.".to_owned();
    };
    let named = if rest.is_empty() {
        (*last).to_owned()
    } else {
        format!("{} and {last}", rest.join(", "))
    };
    match (chosen.len(), sources.len()) {
        (_, 1) => {
            format!("This test drives its one source, {named}, differently from the drawing.")
        }
        (count, total) if count == total => {
            format!(
                "This test drives all {total} of its sources differently from the drawing: {named}."
            )
        }
        (count, total) => format!(
            "This test drives {count} of its {total} sources differently from the drawing: {named}."
        ),
    }
}

/// What the Sources band says its rows amount to.
///
/// A source following a stimulus the project no longer has outranks a source
/// no analysis reads: an unread source still drives the circuit, while one
/// whose stimulus is gone drives nothing and stops the run. A band whose
/// sources are all read says nothing: success is the absence of a status.
fn source_verdict(sources: &[PlacedSource]) -> Option<(String, Tone)> {
    let unread = sources.iter().filter(|source| !source.is_read()).count();
    let missing = sources.iter().any(|source| {
        source.follows == Following::Missing || matches!(source.test, TestDrive::Missing(_))
    });
    if missing {
        Some(("sources with a missing stimulus".to_owned(), Tone::Warn))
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
/// the testbench's name for an instance the testbench places, and the path
/// down from it for one placed below.
///
/// The root's own spelling, a lone `/`, read as a glitch in a column of
/// words; the name says which cell the row stands in, as the bar above names
/// the design.
fn occurrence_words(model: &Model, occurrence: Option<&InstancePath>) -> String {
    match occurrence {
        Some(path) if !path.is_root() => path.to_string(),
        Some(_) => model.plan_root_reference().cell,
        // Read from the open sheet alone, which is then its own top.
        None => model.workspace.content.active_schematic_reference().cell,
    }
}

/// The cell a source is drawn in, by name.
fn drawn_in(model: &Model, source: &PlacedSource) -> String {
    source.cell_view.as_ref().map_or_else(
        || occurrence_words(model, source.occurrence.as_ref()),
        |cell_view| cell_view.cell.clone(),
    )
}

/// One source's cells. The reader column carries the finding, so it is the
/// only cell besides the two drives that takes a mark.
fn source_cells(model: &Model, source: &PlacedSource) -> Vec<Cell> {
    let spell = reading(super::page_variables::significant_digits(model));
    let (readers, tone) = readers_cell(&source.consumers, ("no reader", Tone::Warn));
    let setters = run_set_rows(model, source);
    let occurrence = occurrence_words(model, source.occurrence.as_ref());
    let identity = format!(
        "{occurrence} \u{00b7} {} \u{00b7} {}\nDouble-click to show it on the schematic.",
        source.reference,
        source.driven_summary_spelled(spell)
    );
    let mut reading = reader_lines(
        &source.consumers,
        "No analysis in this test names this source, and none reads every source.",
    );
    if !source.is_read() {
        reading.push('\n');
        reading.push_str(unread_source_note());
    }
    let readers = if setters.is_empty() {
        readers
    } else {
        for dimension in &setters {
            reading.push('\n');
            reading.push_str(&setter_line(dimension));
        }
        let named = setters
            .iter()
            .filter(|dimension| dimension.enabled)
            .map(|dimension| dimension.name.as_str())
            .collect::<Vec<_>>();
        if named.is_empty() {
            readers
        } else {
            format!("{readers} \u{00b7} set by {}", named.join(", "))
        }
    };
    vec![
        Cell::text(source.reference.clone()).hint(identity),
        Cell::text(source.quantity()),
        Cell::code(occurrence),
        drawn_cell(source, spell),
        driven_cell(model, source, spell),
        ac_cell(source, spell),
        Cell::code(source.nets.join(" \u{2192} ")),
        marked(Cell::text(readers), tone).hint(reading),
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
    let mut identity = format!(
        "{occurrence} \u{00b7} {} \u{00b7} port {} \u{00b7} {summary}\nDouble-click to show it \
         on the schematic.",
        port.reference, port.port_number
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
        Cell::empty(),
        Cell::empty(),
        Cell::code(port.nets.join(" \u{2192} ")),
        marked(Cell::text(readers), tone).hint(reading),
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

/// A number on this page, spelled as a Results readout spells it: `3.3 V`,
/// `1 kHz`, to the reader's significant digits.
///
/// The deck's own spelling, `3.300V`, is a netlist's; a page that reads a
/// source's level beside a plot's axis and the run's readouts spells it the
/// way they do.
fn reading(digits: usize) -> impl Fn(f64, &str) -> String + Copy {
    move |value: f64, unit: &str| rspice_results::number_format::fmt_reading(value, unit, digits)
}

/// What the drawing drives the source with: its own waveform, or the stimulus
/// it follows, and whether that is a finding.
///
/// Only a state a reader has to act on takes a mark: a source whose stimulus
/// the project no longer has drives nothing.
fn drawn_words(
    source: &PlacedSource,
    spell: impl Fn(f64, &str) -> String + Copy,
) -> (String, Tone) {
    match &source.follows {
        Following::Nothing => (source.summary_spelled(spell), Tone::Neutral),
        Following::Stimulus { name, .. } => (name.clone(), Tone::Neutral),
        Following::Missing => ("missing stimulus".to_owned(), Tone::Warn),
    }
}

/// The Drawn cell, with what its words mean for this source on its hover.
fn drawn_cell(source: &PlacedSource, spell: impl Fn(f64, &str) -> String + Copy) -> Cell {
    let (words, tone) = drawn_words(source, spell);
    let note = match &source.follows {
        Following::Nothing => format!(
            "The drawing drives {} with its own fields.",
            source.reference
        ),
        Following::Stimulus { name, .. } => format!(
            "The drawing follows {name}, {}: editing {name} in the Stimulus Library changes it.",
            source.summary_spelled(spell)
        ),
        Following::Missing => "The stimulus the drawing followed is no longer in the project, so \
                               the source drives nothing and a run refuses it."
            .to_owned(),
    };
    let cell = match &source.follows {
        Following::Stimulus { .. } => Cell::text(words).suffix(source.summary_spelled(spell)),
        Following::Nothing | Following::Missing => Cell::text(words),
    };
    marked(cell, tone).hint(note)
}

/// The Driven by cell: the select of what this test drives the source with,
/// or, for a source drawn inside a cell, which cell.
fn driven_cell(
    model: &Model,
    source: &PlacedSource,
    spell: impl Fn(f64, &str) -> String + Copy,
) -> Cell {
    if !source.on_testbench() {
        let cell = drawn_in(model, source);
        return Cell::text(format!("drawn in {cell}")).hint(format!(
            "{} is drawn inside {cell}, and every copy of {cell} drives it as drawn, so a \
             test chooses no stimulus for it. Show in schematic opens {cell} with it selected.",
            source.reference
        ));
    }
    let select = |words: &str| Cell::text(words).trailing(Icon::ChevronDown).editable();
    match &source.test {
        TestDrive::AsDrawn => select(AS_DRAWN).hint(format!(
            "This test drives {} as drawn. Choose a stimulus here to drive it otherwise in this \
             test only.",
            source.reference
        )),
        TestDrive::Chosen(chosen) => select(&chosen.name).hint(format!(
            "This test drives {} with {}, {}. The drawing is unchanged.",
            source.reference,
            chosen.name,
            source.driven_summary_spelled(spell)
        )),
        TestDrive::Missing(name) => select(name).marked(Problem::Warning).hint(format!(
            "This test chose {name}, which the project no longer has, so a run is refused. \
             Choose another stimulus for {}, or As drawn.",
            source.reference
        )),
        TestDrive::OtherQuantity(name) => {
            let quantity = if source.is_voltage {
                "voltage"
            } else {
                "current"
            };
            select(name).marked(Problem::Warning).hint(format!(
                "{} is a {quantity} source, and {name} is not a {quantity} stimulus. Choose a \
                 {quantity} stimulus, or As drawn.",
                source.reference
            ))
        }
    }
}

/// The small-signal drive the source applies in this test, as its magnitude
/// in the source's own unit and its phase in degrees; `None` for a source
/// that carries none.
///
/// A magnitude held by a design variable is not a number until the run
/// resolves it, so it is stated as written, beside its unit.
fn ac_words(
    source: &PlacedSource,
    spell: impl Fn(f64, &str) -> String,
) -> Option<(String, String)> {
    let (magnitude, phase) = source.driven_ac();
    if magnitude.is_empty() {
        return None;
    }
    let unit = if source.is_voltage { "V" } else { "A" };
    let magnitude = crate::quantity::parse_engineering_value(magnitude).map_or_else(
        |_| format!("{magnitude} {unit}"),
        |value| spell(value, unit),
    );
    let phase = if phase.is_empty() { "0" } else { phase };
    Some((magnitude, phase.to_owned()))
}

/// The AC cell: [`ac_words`] as magnitude ∠ phase; empty for a source that
/// carries none.
fn ac_cell(source: &PlacedSource, spell: impl Fn(f64, &str) -> String) -> Cell {
    let Some((magnitude, phase)) = ac_words(source, spell) else {
        return Cell::empty().hint(format!(
            "{} carries no AC drive: an AC analysis reads it at its operating point only.",
            source.reference
        ));
    };
    Cell::text(format!("{magnitude} \u{2220} {phase}\u{b0}")).hint(format!(
        "An AC analysis drives {} at magnitude {magnitude}, phase {phase}\u{b0}.",
        source.reference
    ))
}

/// The Corners & sweeps rows that set `source`: a Source row naming it, a
/// Supply row scaling it, or a part row setting one of its parameters.
fn run_set_rows<'a>(model: &'a Model, source: &PlacedSource) -> Vec<&'a RunSetDimension> {
    let reference = source.reference.as_str();
    let part = match source.occurrence.as_ref().filter(|path| !path.is_root()) {
        Some(occurrence) => format!("{occurrence}/{reference}"),
        None => format!("/{reference}"),
    };
    model
        .sim_setup
        .run_set
        .dimensions
        .iter()
        .filter(|dimension| match &dimension.target {
            AxisTarget::Source { name: Some(name) } => {
                source.on_testbench() && name.eq_ignore_ascii_case(reference)
            }
            AxisTarget::Supply { sources } => {
                source.on_testbench()
                    && sources
                        .iter()
                        .any(|name| name.eq_ignore_ascii_case(reference))
            }
            AxisTarget::InstanceParameter {
                part: Some(path), ..
            } => path.to_string().eq_ignore_ascii_case(&part),
            _ => false,
        })
        .collect()
}

/// One Corners & sweeps row's line on the Read by hover: what it sets, over
/// how many values.
fn setter_line(dimension: &RunSetDimension) -> String {
    let sets = match &dimension.target {
        AxisTarget::Supply { .. } => "scales it as a supply".to_owned(),
        AxisTarget::InstanceParameter { parameter, .. } if parameter != PRINCIPAL_VALUE => {
            format!("sets its {parameter}")
        }
        AxisTarget::InstanceParameter { .. } => "sets its value".to_owned(),
        _ => "sets its DC level".to_owned(),
    };
    let count = dimension.values().len();
    let values = if count == 1 { "value" } else { "values" };
    format!(
        "Corners & sweeps \u{00b7} {} {sets} over {count} {values}{}",
        dimension.name,
        if dimension.enabled {
            ""
        } else {
            " \u{00b7} switched off"
        }
    )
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
