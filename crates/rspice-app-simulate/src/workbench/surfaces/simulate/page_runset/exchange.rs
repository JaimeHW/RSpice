//! Import… and Export…: the axes and the named corners as a CSV file, one
//! line per row of the axes table under the table's own heads, that reads
//! back to the same table, with how the rows combine and each point that is
//! cleared: its corner under Sets, where one makes it, and its value on each
//! row it is swept over, in the rows' order.
//!
//! ```text
//! Row,Kind,Sets,Values,On,slow_hot,fast_cold
//! Enabled,,,,,yes,no
//! Combination,,,Every combination,,,
//! Temperature,Temperature,,"-40, 27, 125",yes,125,-40
//! VDD,Supply,VDD,0.9 to 1.1 step 0.1,yes,0.9,1.1
//! Point off,,,"125, 1.1",,,
//! ```
//!
//! A corner that holds a Monte Carlo trial has no place in a sheet, so it is
//! left out, and the export says so.

use rspice_formats::csv_sheet::{CsvSheetError, decode_csv_sheet};
use rspice_simulation_contract::run_set::{
    self, RunSetAction, RunSetComposition, RunSetCompositionMode, RunSetCorner,
    RunSetDimensionKind, RunSetState,
};
use rspice_vocabulary::property::deck_number_spelling;

use crate::io::file_exchange::{self, FileKind};
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::SimulateFeature;

use super::axes::{kind_word, values_from_words, values_words};
use super::bar::COMBINATIONS;
use super::commit_edit_refused_by;

/// The heads of the columns before the corners', in order.
const HEADS: [&str; 5] = ["Row", "Kind", "Sets", "Values", "On"];
/// The first row's name, where the corners' boxes stand.
const ENABLED: &str = "Enabled";
/// The name of the line that says how the rows combine, and of each line that
/// names a point that is cleared. Like [`ENABLED`]'s, their Kind is empty,
/// which a row's never is.
const COMBINATION: &str = "Combination";
const POINT_OFF: &str = "Point off";

/// What the picker offers, and how a refused import names the file.
const SHEET: FileKind = FileKind {
    label: "Corners and sweeps",
    extensions: &["csv"],
    subject: "The sheet",
    fallback_name: "corners.csv",
};

/// The frame-context slot the import's picker posts to.
fn import_id() -> egui::Id {
    egui::Id::new("simulation.run_set.import")
}

/// The frame-context slot the export's save posts to.
fn export_id() -> egui::Id {
    egui::Id::new("simulation.run_set.export")
}

/// The largest sheet the import reads: what this machine's memory holds, or
/// what a browser page can hold where the machine cannot say.
fn sheet_bytes() -> usize {
    let bytes = rspice_simulation::execution::run_memory::machine_memory()
        .map_or(file_exchange::BROWSER_PAGE_BYTES, |memory| {
            memory.installed_bytes
        });
    usize::try_from(bytes).unwrap_or(usize::MAX)
}

/// Start an import by asking for the sheet; it arrives at [`poll`].
pub(super) fn import_from_file(ctx: &egui::Context, cx: &mut Cx<'_, SimulateFeature>) {
    if let Err(error) = file_exchange::open_file(ctx, import_id(), SHEET, sheet_bytes()) {
        cx.model.report_failure(NOT_IMPORTED, error);
    }
}

/// Write the axes and corners to a CSV file. A save that lands says only what
/// the sheet leaves out; one that fails says why.
pub(super) fn export_to_file(ctx: &egui::Context, cx: &mut Cx<'_, SimulateFeature>) {
    let text = sheet_text(&cx.model.sim_setup.run_set);
    let saved = file_exchange::save_file(
        ctx,
        export_id(),
        SHEET,
        SHEET.fallback_name.to_owned(),
        text.into_bytes(),
    );
    if let Err(error) = saved {
        cx.model.report_failure(NOT_EXPORTED, error);
    }
}

/// Take a sheet the picker has finished reading, and say why a save failed.
pub(super) fn poll(ctx: &egui::Context, cx: &mut Cx<'_, SimulateFeature>) {
    match file_exchange::take_opened(ctx, import_id()) {
        Some(Ok(Some(sheet))) => {
            let _ = import_sheet(cx, &sheet.name, &sheet.text);
        }
        Some(Err(error)) => cx.model.report_failure(NOT_IMPORTED, error),
        // A cancelled pick is a choice, and there is nothing to report.
        Some(Ok(None)) | None => {}
    }
    match file_exchange::take_saved(ctx, export_id()) {
        Some(Err(error)) => cx.model.report_failure(NOT_EXPORTED, error),
        Some(Ok(Some(_))) => {
            if let Some(left_out) = left_out(&cx.model.sim_setup.run_set) {
                cx.model.report_warning(CORNERS_LEFT_OUT, left_out);
            }
        }
        Some(Ok(None)) | None => {}
    }
}

/// The corners of `state` a sheet carries: every one that holds no trial.
fn carried(state: &RunSetState) -> impl Iterator<Item = &RunSetCorner> {
    state
        .corners
        .iter()
        .filter(|corner| corner.sample.is_none())
}

/// Which corners the sheet of `state` leaves out and why, or `None` where it
/// carries every one.
pub(super) fn left_out(state: &RunSetState) -> Option<String> {
    let names: Vec<&str> = state
        .corners
        .iter()
        .filter(|corner| corner.sample.is_some())
        .map(|corner| corner.name.as_str())
        .collect();
    match names.as_slice() {
        [] => None,
        [name] => Some(format!(
            "The sheet leaves out the corner {name}. It holds a Monte Carlo trial, which a sheet \
             cannot carry."
        )),
        names => Some(format!(
            "The sheet leaves out these corners: {}. Each holds a Monte Carlo trial, which a \
             sheet cannot carry.",
            names.join(", ")
        )),
    }
}

/// A field as CSV writes it: quoted where it holds a comma, a quote or a
/// line break.
fn field(text: &str) -> String {
    if text.contains([',', '"', '\n', '\r']) || text != text.trim() {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_owned()
    }
}

/// The axes and corners as the import reads them: the table's heads, the
/// corners' boxes, how the rows combine, one line per axis in the run set's
/// order, then one per point that is cleared.
pub(super) fn sheet_text(state: &RunSetState) -> String {
    let yes = |on: bool| if on { "yes" } else { "no" };
    let mut lines = Vec::with_capacity(state.dimensions.len() + 2);
    let heads = HEADS
        .iter()
        .map(|head| (*head).to_owned())
        .chain(carried(state).map(|corner| field(&corner.name)));
    lines.push(heads.collect::<Vec<_>>().join(","));
    let blanks = ",".repeat(carried(state).count());
    if carried(state).next().is_some() {
        let boxes = [ENABLED, "", "", "", ""]
            .into_iter()
            .map(str::to_owned)
            .chain(carried(state).map(|corner| yes(corner.enabled).to_owned()));
        lines.push(boxes.collect::<Vec<_>>().join(","));
    }
    if let Some((word, _)) = COMBINATIONS
        .into_iter()
        .find(|(_, mode)| *mode == state.composition.mode)
    {
        lines.push(format!("{COMBINATION},,,{word},{blanks}"));
    }
    for dimension in &state.dimensions {
        let own = [
            field(&dimension.name),
            field(kind_word(dimension.kind())),
            field(&dimension.target.names_text()),
            field(&values_words(dimension.written())),
            yes(dimension.enabled).to_owned(),
        ];
        let corners = carried(state).map(|corner| {
            corner
                .value_for(&dimension.id)
                .map_or_else(String::new, |value| field(&value.lexical))
        });
        lines.push(own.into_iter().chain(corners).collect::<Vec<_>>().join(","));
    }
    for key in &state.composition.excluded_points {
        let Some(point) = run_set::point_of_key(state, key) else {
            continue;
        };
        if point.held_sample().is_some() {
            continue;
        }
        let values: Vec<&str> = point
            .coordinates
            .iter()
            .filter(|(_, value)| !value.follows_test())
            .map(|(_, value)| value.lexical.as_str())
            .collect();
        lines.push(format!(
            "{POINT_OFF},,{},{},{blanks}",
            point
                .corner
                .map_or_else(String::new, |corner| field(&corner.name)),
            field(&values.join(", "))
        ));
    }
    let mut text = lines.join("\n");
    text.push('\n');
    text
}

/// One axis the sheet lists.
struct SheetAxis {
    line: u64,
    name: String,
    kind: RunSetDimensionKind,
    sets: String,
    values: String,
    on: bool,
    /// Its value at each corner, in the sheet's order; empty where the
    /// corner sweeps it.
    corners: Vec<String>,
}

/// One point the sheet clears.
struct SheetPoint {
    line: u64,
    /// The corner that makes it, by name; empty for a swept point.
    corner: String,
    /// Its value on each row it is swept over, in the rows' order.
    values: String,
}

/// What a sheet lists: its corners, each with whether it is on, its axes, how
/// they combine where it says, and the points it clears.
struct Sheet {
    corners: Vec<(String, bool)>,
    axes: Vec<SheetAxis>,
    combination: Option<RunSetCompositionMode>,
    off: Vec<SheetPoint>,
}

/// `text` as a yes or a no, or what to write instead.
fn yes_or_no(text: &str, line: u64, what: &str) -> Result<bool, String> {
    match text.trim().to_ascii_lowercase().as_str() {
        "yes" | "y" | "true" | "1" | "on" | "" => Ok(true),
        "no" | "n" | "false" | "0" | "off" => Ok(false),
        other => Err(format!(
            "Line {line}: {what} is \"{other}\"; write yes or no."
        )),
    }
}

/// `words` as a sentence offers them: "a, b or c".
fn one_of<'a>(words: impl IntoIterator<Item = &'a str>) -> String {
    let words: Vec<&str> = words.into_iter().collect();
    match words.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} or {last}", rest.join(", ")),
        _ => words.concat(),
    }
}

/// A Kind column's word as the kind of axis it names.
fn kind_named(text: &str) -> Option<RunSetDimensionKind> {
    RunSetDimensionKind::ALL
        .into_iter()
        .find(|kind| kind_word(*kind).eq_ignore_ascii_case(text.trim()))
}

/// Read a sheet, or say which line does not read and what to write.
fn read_sheet(text: &str) -> Result<Sheet, String> {
    let sheet = decode_csv_sheet(text, sheet_bytes(), usize::MAX).map_err(|error| {
        let line = error.line();
        match error {
            CsvSheetError::ByteLimit { .. } | CsvSheetError::RowLimit { .. } => {
                "The sheet is larger than this machine's memory.".to_owned()
            }
            CsvSheetError::Empty => "The sheet names its columns but lists no rows.".to_owned(),
            CsvSheetError::Csv(_) if line > 0 => format!(
                "Line {line} does not have the same number of fields as the heads; give every \
                 line one field for each head."
            ),
            CsvSheetError::Csv(_) => "The file does not read as CSV.".to_owned(),
        }
    })?;
    let fixed = sheet
        .headers
        .iter()
        .take(HEADS.len())
        .map(String::as_str)
        .collect::<Vec<_>>();
    let heads_match = fixed.len() == HEADS.len()
        && fixed
            .iter()
            .zip(HEADS)
            .all(|(found, head)| found.eq_ignore_ascii_case(head));
    if !heads_match {
        return Err(format!(
            "Line 1 heads the columns {}; start it with {}, then one column for each corner.",
            fixed.join(", "),
            HEADS.join(", ")
        ));
    }
    let names = sheet.headers[HEADS.len()..].to_vec();
    if let Some(blank) = names.iter().position(|name| name.trim().is_empty()) {
        return Err(format!(
            "Line 1: column {} has no head; name the corner it holds.",
            HEADS.len() + blank + 1
        ));
    }
    let mut corners: Vec<(String, bool)> = names.into_iter().map(|name| (name, true)).collect();
    let mut axes = Vec::with_capacity(sheet.rows.len());
    let mut combination = None;
    let mut off = Vec::new();
    for (line, fields) in &sheet.rows {
        let line = *line;
        let at = |index: usize| fields.get(index).map_or("", String::as_str);
        let name = at(0);
        if name.eq_ignore_ascii_case(ENABLED) && at(1).is_empty() {
            for (index, corner) in corners.iter_mut().enumerate() {
                corner.1 = yes_or_no(at(HEADS.len() + index), line, &corner.0)?;
            }
            continue;
        }
        if name.eq_ignore_ascii_case(COMBINATION) && at(1).is_empty() {
            let word = at(3).trim();
            let mode = COMBINATIONS
                .into_iter()
                .find(|(held, _)| held.eq_ignore_ascii_case(word))
                .map(|(_, mode)| mode)
                .ok_or_else(|| {
                    format!(
                        "Line {line}: the rows do not combine as \"{word}\"; write {}.",
                        one_of(COMBINATIONS.map(|(held, _)| held))
                    )
                })?;
            combination = Some(mode);
            continue;
        }
        if name.eq_ignore_ascii_case(POINT_OFF) && at(1).is_empty() {
            off.push(SheetPoint {
                line,
                corner: at(2).trim().to_owned(),
                values: at(3).to_owned(),
            });
            continue;
        }
        if name.is_empty() {
            return Err(format!("Line {line} has no row name; name the row."));
        }
        let kind = kind_named(at(1)).ok_or_else(|| {
            format!(
                "Line {line}, {name}: the kind \"{}\" is not a kind of row; write {}.",
                at(1),
                one_of(RunSetDimensionKind::ALL.map(kind_word))
            )
        })?;
        axes.push(SheetAxis {
            line,
            name: name.to_owned(),
            kind,
            sets: at(2).to_owned(),
            values: at(3).to_owned(),
            on: yes_or_no(at(4), line, "On")?,
            corners: (0..corners.len())
                .map(|index| at(HEADS.len() + index).to_owned())
                .collect(),
        });
    }
    Ok(Sheet {
        corners,
        axes,
        combination,
        off,
    })
}

/// The title of the notice an import that lands nothing raises.
const NOT_IMPORTED: &str = "Rows and corners not imported";

/// The title of the notice an export that writes nothing raises.
const NOT_EXPORTED: &str = "Rows and corners not exported";

/// The title of the notice an export raises where the sheet has no place for
/// a corner.
const CORNERS_LEFT_OUT: &str = "Some corners are not in the sheet";

/// Replace the run set's axes and corners with the ones `text` lists, as one
/// step of Undo. A sheet that does not say how the rows combine leaves that as
/// it is, and every point it does not clear runs. Nothing lands when any line is refused; the refusal names
/// the line and what to change, in one notice.
pub(super) fn import_sheet(
    cx: &mut Cx<'_, SimulateFeature>,
    file: &str,
    text: &str,
) -> Result<(), String> {
    let sheet = match read_sheet(text) {
        Ok(sheet) => sheet,
        // The notice's title says nothing was imported; its words say why.
        Err(reason) => {
            cx.model.report_failure(NOT_IMPORTED, reason.clone());
            return Err(reason);
        }
    };
    let file = file.to_owned();
    let refuse =
        |cx: &mut Cx<'_, SimulateFeature>, reason| cx.model.report_failure(NOT_IMPORTED, reason);
    commit_edit_refused_by(
        cx,
        |edit| {
            let refused = |line: u64| move |reason: String| format!("Line {line}: {reason}");
            let held = edit.state().clone();
            let mut composition = RunSetComposition {
                mode: sheet.combination.unwrap_or(held.composition.mode),
                ..RunSetComposition::default()
            };
            edit.apply(RunSetAction::SetComposition(composition.clone()))?;
            for corner in &held.corners {
                edit.apply(RunSetAction::RemoveCorner {
                    id: corner.id.clone(),
                })?;
            }
            for dimension in &held.dimensions {
                edit.apply(RunSetAction::RemoveDimension {
                    id: dimension.id.clone(),
                })?;
            }
            let mut ids = Vec::with_capacity(sheet.axes.len());
            for axis in &sheet.axes {
                let refused = refused(axis.line);
                edit.apply(RunSetAction::AddDimension(axis.kind))
                    .map_err(refused)?;
                let id = edit
                    .state()
                    .dimensions
                    .last()
                    .map(|dimension| dimension.id.clone())
                    .unwrap_or_default();
                edit.apply(RunSetAction::Rename {
                    id: id.clone(),
                    name: axis.name.clone(),
                })
                .map_err(refused)?;
                if !axis.sets.trim().is_empty() {
                    edit.apply(RunSetAction::SetTarget {
                        id: id.clone(),
                        text: axis.sets.clone(),
                    })
                    .map_err(refused)?;
                }
                edit.apply(RunSetAction::SetValues {
                    id: id.clone(),
                    text: values_from_words(&deck_number_spelling(&axis.values)),
                })
                .map_err(refused)?;
                if !axis.on {
                    edit.apply(RunSetAction::SetEnabled {
                        id: id.clone(),
                        enabled: false,
                    })
                    .map_err(refused)?;
                }
                ids.push(id);
            }
            for (index, (name, on)) in sheet.corners.iter().enumerate() {
                edit.apply(RunSetAction::AddCorner { name: name.clone() })
                    .map_err(refused(1))?;
                let corner = edit
                    .state()
                    .corners
                    .last()
                    .map(|corner| corner.id.clone())
                    .unwrap_or_default();
                for (axis, id) in sheet.axes.iter().zip(&ids) {
                    let value = axis.corners.get(index).map_or("", String::as_str);
                    if value.is_empty() {
                        continue;
                    }
                    edit.apply(RunSetAction::SetCornerValue {
                        id: corner.clone(),
                        dimension_id: id.clone(),
                        text: deck_number_spelling(value),
                    })
                    .map_err(refused(axis.line))?;
                }
                if !on {
                    edit.apply(RunSetAction::SetCornerEnabled {
                        id: corner,
                        enabled: false,
                    })
                    .map_err(refused(1))?;
                }
            }
            for point in &sheet.off {
                let values: Vec<&str> = point
                    .values
                    .split(',')
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .collect();
                let corner = Some(point.corner.as_str()).filter(|name| !name.is_empty());
                let key = run_set::point_at(edit.state(), corner, &values)
                    .map_err(|reason| format!("Line {}, {POINT_OFF}: {reason}", point.line))?
                    .space_key();
                composition.excluded_points.insert(key);
            }
            if composition.filters() {
                edit.apply(RunSetAction::SetComposition(composition))?;
            }
            // A sheet lists no corner that holds a trial, so those the table
            // had are gone with the rest, which the plan's line says.
            let mut trials = held.corners.iter().filter(|corner| corner.sample.is_some());
            let gone = match (trials.next(), trials.count()) {
                (None, _) => String::new(),
                (Some(corner), 0) => format!(
                    ", and removed the corner {}, which held a Monte Carlo trial",
                    corner.name
                ),
                (Some(_), more) => format!(
                    ", and removed {} corners that held Monte Carlo trials",
                    more + 1
                ),
            };
            Ok(format!("Imported the rows and corners of {file}{gone}"))
        },
        refuse,
    )
}
