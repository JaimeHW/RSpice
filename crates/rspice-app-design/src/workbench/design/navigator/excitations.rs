//! The rows of the design's sources and RF ports, and what each says when
//! the pointer rests on it.

use egui::{Response, Ui};

use super::rows::{self, Column, Lead, Row};
use super::{WorkbenchIcon, lists::placed_part, object_menu};
use crate::simulation::placed_sources::{Following, PlacedRfPort, PlacedSource, SourceConsumer};
use crate::state::InstancePath;
use crate::workbench::app_state::Model;
use crate::workbench::design::DesignFeature;
use crate::workbench::framework::feature::Cx;

/// The part a pressed row goes to, and the block that draws it where that is
/// not the drawing in front.
pub(super) struct Ask {
    pub occurrence: Option<InstancePath>,
    pub component_id: u64,
}

/// `occurrence` where it is not the one on the canvas.
pub(super) fn elsewhere<'a>(
    model: &Model,
    occurrence: Option<&'a InstancePath>,
) -> Option<&'a InstancePath> {
    occurrence.filter(|occurrence| **occurrence != model.workspace.content.occurrence_path())
}

/// The way to another occurrence, in front of what is drawn there:
/// `X1 / X3 / `, and `/ ` for the top cell.
pub(super) fn path_to(occurrence: Option<&InstancePath>) -> String {
    let Some(occurrence) = occurrence else {
        return String::new();
    };
    if occurrence.is_root() {
        return "/ ".to_owned();
    }
    let mut path = String::new();
    for segment in occurrence.segments() {
        path.push_str(segment);
        path.push_str(" / ");
    }
    path
}

struct Excitation<'a> {
    kind: &'static str,
    component_id: u64,
    occurrence: Option<&'a InstancePath>,
    reference: &'a str,
    icon: WorkbenchIcon,
    meta: &'a str,
    alert: bool,
}

/// One source or port. A press selects it where it is drawn on the canvas,
/// and goes into its block where it is not; its menu acts on a part of the
/// drawing in front, so it is offered there alone.
fn excitation_row(
    ui: &mut Ui,
    cx: &mut Cx<'_, DesignFeature>,
    row: Excitation<'_>,
    tooltip: String,
) -> (Response, Option<Ask>) {
    let elsewhere = elsewhere(cx.model, row.occurrence).cloned();
    let selection = &cx.model.schematic.session.editor.selection;
    let id = (
        "navigator-excitation",
        row.kind,
        elsewhere.as_ref().map(InstancePath::fold_key),
        row.component_id,
    );
    let response = rows::draw(
        ui,
        Row {
            path: &path_to(elsewhere.as_ref()),
            meta: row.meta,
            alert: row.alert,
            selected: elsewhere.is_none() && selection.has_component(row.component_id),
            ..Row::new(
                egui::Id::new(id),
                Column::Plain,
                Lead::Icon(row.icon),
                row.reference,
            )
        },
    )
    .row
    .on_hover_text(tooltip);
    if elsewhere.is_none() {
        let id = row.component_id;
        object_menu(&response, cx, |model| placed_part(model, id), None);
    }
    let ask = response.clicked().then_some(Ask {
        occurrence: elsewhere,
        component_id: row.component_id,
    });
    (response, ask)
}

/// One RF port: its number, its impedance, what it does behind that and who
/// reads it, marked where another port claims the same number.
pub(super) fn rf_port_row(
    ui: &mut Ui,
    cx: &mut Cx<'_, DesignFeature>,
    port: &PlacedRfPort,
    collides: bool,
) -> (Response, Option<Ask>) {
    let row = Excitation {
        kind: "port",
        component_id: port.component_id,
        occurrence: port.occurrence.as_ref(),
        reference: &port.reference,
        // A coaxial face rather than a direction: an S-parameter run drives
        // and measures every port.
        icon: WorkbenchIcon::Target,
        meta: &rf_port_meta(port),
        alert: collides,
    };
    excitation_row(ui, cx, row, rf_port_tooltip(port, collides))
}

/// The number an S-parameter run addresses the port by, the impedance it
/// presents, what it does behind that impedance, and who reads it.
///
/// `Z0 50` rather than `50 Ω`, as [`PlacedRfPort::summary`] names the
/// quantity on the Excitations page.
pub fn rf_port_meta(port: &PlacedRfPort) -> String {
    let mut meta = format!("#{}", port.port_number);
    if !port.z0.is_empty() {
        meta.push_str(&format!(" \u{00b7} Z0 {}", port.z0));
    }
    // An analysis turned off is not in the run. A port no analysis reads
    // still terminates the design, so that is said and not marked.
    let mut reading = port.consumers.iter().filter(|consumer| consumer.reads());
    let readers = match (reading.next(), reading.count()) {
        (None, _) => "unused".to_owned(),
        (Some(reader), 0) => reader.role.to_owned(),
        (Some(_), others) => format!("{} analyses", others + 1),
    };
    meta.push_str(&format!(
        " \u{00b7} {} \u{00b7} {readers}",
        port.mode.label()
    ));
    meta
}

/// What the port presents, the nets it sits across, and every analysis that
/// reads it. A number claimed twice is named last, because the next step is
/// to open the other port that carries it.
pub fn rf_port_tooltip(port: &PlacedRfPort, collides: bool) -> String {
    let mut lines = vec![format!("{} \u{00b7} {}", port.reference, port.summary())];
    if !port.nets.is_empty() {
        lines.push(port.nets.join(" \u{2192} "));
    }
    if port.consumers.is_empty() {
        lines.push("No S-parameter analysis in this test reads this port.".to_owned());
    }
    lines.extend(port.consumers.iter().map(consumer_line));
    if collides {
        lines.push(format!(
            "Port number {} is claimed by more than one placed port, and an S-parameter run \
             addresses a port by its number.",
            port.port_number
        ));
    }
    lines.join("\n")
}

/// One source and what drives it. The row worth finding is the source that
/// is drawn and netlisted and that no analysis of the test reads, so that
/// takes the place of what drives it.
pub(super) fn source_row(
    ui: &mut Ui,
    cx: &mut Cx<'_, DesignFeature>,
    source: &PlacedSource,
) -> (Response, Option<Ask>) {
    let (meta, alert) = source_meta(source);
    let row = Excitation {
        kind: "source",
        component_id: source.component_id,
        occurrence: source.occurrence.as_ref(),
        reference: &source.reference,
        icon: WorkbenchIcon::Source,
        meta: &meta,
        alert,
    };
    excitation_row(ui, cx, row, source_tooltip(source))
}

/// What a source's row says at its right end, and whether it is a warning:
/// the stimulus it follows or its own waveform, unless it follows a stimulus
/// the project no longer has or no analysis uses it.
fn source_meta(source: &PlacedSource) -> (String, bool) {
    if source.follows == Following::Missing {
        return ("deleted stimulus".to_owned(), true);
    }
    if !source.is_read() {
        return ("no analysis uses it".to_owned(), true);
    }
    let drive = match &source.follows {
        Following::Stimulus { name, .. } => name.clone(),
        Following::Nothing | Following::Missing => source.summary(),
    };
    (drive, false)
}

/// The full reading of one source: what drives it, the nets it sits across,
/// and every analysis that names it with the part it plays there.
fn source_tooltip(source: &PlacedSource) -> String {
    let quantity = if source.is_voltage {
        "voltage source"
    } else {
        "current source"
    };
    let mut lines = vec![format!(
        "{}, {quantity} \u{00b7} {}",
        source.reference,
        source.summary()
    )];
    match &source.follows {
        Following::Stimulus { name, .. } => lines.push(format!("Follows the stimulus {name}.")),
        Following::Missing => lines.push(
            "Follows a stimulus this project no longer has, so it drives nothing. Use another \
             stimulus on it, or choose Make local copy in its menu to give it its own default \
             values."
                .to_owned(),
        ),
        Following::Nothing => {}
    }
    if !source.nets.is_empty() {
        lines.push(source.nets.join(" \u{2192} "));
    }
    if source.consumers.is_empty() {
        lines.push(
            "No analysis in the test names this source, and none reads every source.".to_owned(),
        );
    }
    lines.extend(source.consumers.iter().map(consumer_line));
    lines.join("\n")
}

fn consumer_line(consumer: &SourceConsumer) -> String {
    let off = if consumer.reads() {
        ""
    } else {
        " \u{00b7} disabled"
    };
    format!("{} \u{00b7} {}{off}", consumer.analysis, consumer.role)
}
