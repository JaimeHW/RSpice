//! Design ▸ Cell parameters: what a cell drawn as a schematic lets each
//! placed copy set.
//!
//! One row a parameter: its name, its default, the unit it is in and what it
//! is for. Under them wait the names the drawing reads and nothing gives a
//! value; one becomes a parameter once its default is typed. The last row
//! adds a parameter by name. Every row needs a default, as the cell's
//! `.subckt` line writes one for each. Save declares the list as one undo
//! step, and every placed copy then shows the parameters as fields.
//!
//! A parameter the cell already has keeps its name: the drawing's own values
//! and every placed copy read it by that name.

use egui::{Context, Ui};
use rspice_design::library::metadata::{CellParameter, validate_parameter_name};
use rspice_design::properties::value::{NumberSource, read_number_source, stored_number_text};
use rspice_design::schematic::component::InstanceMultiplicity;
use rspice_simulation_contract::design_variable_resolution::is_known_to_the_engine;
use rspice_ui_kit::panels::Problem;
use rspice_ui_kit::widgets::table::{
    Cell, CellEditor, Column, DataTable, EditOutcome, RowKey, TableState,
};

use crate::state::CellViewRef;
use crate::ui::widgets::{Dialog, DialogChoice, DialogHintTone, DialogSize, DialogTransactionTone};
use crate::workbench::app::actions::property_edit::declared_parameter_definition;
use crate::workbench::app_state::Model;
use crate::workbench::app_state::design_history::schematic_for_reference;
use crate::workbench::state::WorkbenchSession;
use rspice_app_state::simulation::design_parameter_uses::names_without_a_value;

pub const TITLE: &str = "Cell parameters";
const PRIMARY: &str = "Save";
/// The last row's words.
const ADD: &str = "Add parameter\u{2026}";
/// What a waiting row says of its name.
const WAITING: &str = "Used in the drawing and not declared.";
/// The tallest the table grows; past it the rows scroll.
const BODY_HEIGHT: f32 = 380.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Col {
    Name,
    Default,
    Unit,
    Description,
}

impl Col {
    const ALL: [Self; 4] = [Self::Name, Self::Default, Self::Unit, Self::Description];

    const fn head(self) -> &'static str {
        match self {
            Self::Name => "Name",
            Self::Default => "Default",
            Self::Unit => "Unit",
            Self::Description => "Description",
        }
    }
}

/// Which row a cell is on, each kind counted from its own first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Declared(usize),
    Waiting(usize),
    New,
}

/// A name the drawing reads and nothing on it gives a value.
#[derive(Debug, Clone)]
struct WaitingName {
    name: String,
    /// What the open test's variable of that name holds.
    in_the_test: Option<String>,
}

/// An open or a refused cell and what was typed in it.
#[derive(Debug, Clone)]
struct Typed {
    place: Place,
    col: Col,
    text: String,
}

/// What Cell parameters holds while it is open. Nothing is written until
/// Save.
#[derive(Debug, Clone, Default)]
pub struct CellParametersState {
    pub open: bool,
    drawing: Option<CellViewRef>,
    parameters: Vec<CellParameter>,
    /// How many of `parameters` the cell had when the dialog opened, first.
    held: usize,
    waiting: Vec<WaitingName>,
    table: TableState,
    /// The cell open for entry, and whether it takes the keyboard next.
    entry: Option<(Typed, bool)>,
    /// The cell whose last entry was refused, closed, and why.
    refused: Option<(Typed, String)>,
    /// Why the last Save was refused.
    refusal: Option<String>,
}

/// Why Cell parameters cannot open on what is in front, or `None` when it
/// can.
pub fn unavailable(model: &Model) -> Option<&'static str> {
    if model.schematic_edit_read_only() {
        Some("open a cell you can edit")
    } else if model.parameter_drawing().is_none() {
        Some("open the schematic or the symbol of a cell drawn as a schematic")
    } else {
        None
    }
}

/// Open Cell parameters on the cell in front.
pub fn open_cell_parameters(
    state: &mut CellParametersState,
    model: &Model,
    workbench: &mut WorkbenchSession,
) {
    let Some(drawing) = model.parameter_drawing() else {
        workbench.prompt("The cell in front has no schematic to declare parameters for.");
        return;
    };
    let parameters = match model.declared_cell_parameters(&drawing) {
        Ok(parameters) => parameters,
        Err(refusal) => {
            workbench.prompt(refusal);
            return;
        }
    };
    let variables = model.test_variables();
    let waiting = names_the_drawing_reads(model, &drawing)
        .into_iter()
        .map(|name| WaitingName {
            in_the_test: variables
                .named(&name)
                .map(|(_, variable)| variable.deck_expression()),
            name,
        })
        .collect();
    *state = CellParametersState {
        open: true,
        drawing: Some(drawing),
        held: parameters.len(),
        parameters,
        waiting,
        ..CellParametersState::default()
    };
    state.leave_waiting_only_what_is_not_declared();
}

/// `typed` as the default of `parameter`, read as the field of a placed copy
/// reads a value and written as the cell's `.subckt` line takes it: a number
/// bare, any other expression in braces, since a bare one would end the
/// line's parameters at its first blank. `None` for an empty field.
fn default_of(
    parameter: &CellParameter,
    typed: &str,
    (model, workbench): (&Model, &WorkbenchSession),
) -> Result<Option<String>, String> {
    let definition = declared_parameter_definition(parameter, 0);
    let policy = model.preferences.quantity_presentation_policy();
    let source = read_number_source(&definition, typed, policy, workbench.number_locale)?;
    Ok(match &source {
        NumberSource::Empty => None,
        NumberSource::Quantity(_) => Some(stored_number_text(&definition, typed, &source)),
        NumberSource::Formula { source, .. } => Some(format!("{{{source}}}")),
    })
}

/// The names the drawing reads and nothing on it gives a value.
fn names_the_drawing_reads(model: &Model, drawing: &CellViewRef) -> Vec<String> {
    schematic_for_reference(model, drawing)
        .map(|schematic| {
            names_without_a_value(drawing, schematic.document(), &model.test_stimuli())
        })
        .unwrap_or_default()
}

impl CellParametersState {
    pub fn close(&mut self) {
        *self = Self::default();
    }

    fn leave_waiting_only_what_is_not_declared(&mut self) {
        let parameters = &self.parameters;
        self.waiting.retain(|waiting| {
            !parameters
                .iter()
                .any(|parameter| parameter.name.eq_ignore_ascii_case(&waiting.name))
        });
    }

    fn rows(&self) -> usize {
        self.parameters.len() + self.waiting.len() + 1
    }

    fn place(&self, row: usize) -> Option<Place> {
        let declared = self.parameters.len();
        let waiting = declared + self.waiting.len();
        match row {
            row if row < declared => Some(Place::Declared(row)),
            row if row < waiting => Some(Place::Waiting(row - declared)),
            row if row == waiting => Some(Place::New),
            _ => None,
        }
    }

    fn row(&self, place: Place) -> usize {
        match place {
            Place::Declared(index) => index,
            Place::Waiting(index) => self.parameters.len() + index,
            Place::New => self.parameters.len() + self.waiting.len(),
        }
    }

    /// Whether the cell at `place` and `col` takes an entry: a parameter the
    /// cell came with keeps its name, a waiting name takes its default
    /// first, and the last row its name.
    fn takes_entry(&self, place: Place, col: Col) -> bool {
        match place {
            Place::Declared(index) => index >= self.held || col != Col::Name,
            Place::Waiting(_) => col == Col::Default,
            Place::New => col == Col::Name,
        }
    }

    /// Open the cell of `place` that takes an entry, `col` where it does.
    fn open_cell(&mut self, place: Place, col: Col) {
        let col = match place {
            Place::Declared(_) if self.takes_entry(place, col) => col,
            Place::Declared(_) => return,
            Place::Waiting(_) => Col::Default,
            Place::New => Col::Name,
        };
        let text = match (&self.refused, place) {
            (Some((refused, _)), _) if refused.place == place && refused.col == col => {
                refused.text.clone()
            }
            (_, Place::Declared(index)) => text_of(&self.parameters[index], col),
            (_, Place::Waiting(index)) => {
                self.waiting[index].in_the_test.clone().unwrap_or_default()
            }
            (_, Place::New) => String::new(),
        };
        self.entry = Some((Typed { place, col, text }, true));
    }

    /// Take what the open cell was closed with. A refused entry stays in its
    /// cell, with why.
    fn take(&mut self, typed: Typed, reader: (&Model, &WorkbenchSession)) {
        self.refused = None;
        if let Err(reason) = self.enter(&typed, reader) {
            self.refused = Some((typed, reason));
        }
    }

    fn enter(&mut self, typed: &Typed, reader: (&Model, &WorkbenchSession)) -> Result<(), String> {
        let text = typed.text.trim();
        match typed.place {
            Place::New if text.is_empty() => Ok(()),
            Place::New => {
                self.add(parameter_named(text))?;
                self.open_cell(Place::Declared(self.parameters.len() - 1), Col::Default);
                Ok(())
            }
            Place::Waiting(_) if text.is_empty() => Ok(()),
            Place::Waiting(index) => {
                let mut parameter = parameter_named(&self.waiting[index].name);
                parameter.default_value = default_of(&parameter, text, reader)?;
                self.add(parameter)
            }
            Place::Declared(index) => {
                let said = || (!text.is_empty()).then(|| text.to_owned());
                match typed.col {
                    Col::Name => {
                        self.refuse_name(text, Some(index))?;
                        self.parameters[index].name = text.to_owned();
                        self.leave_waiting_only_what_is_not_declared();
                    }
                    Col::Default => {
                        let default = default_of(&self.parameters[index], text, reader)?;
                        self.parameters[index].default_value = default;
                    }
                    Col::Unit => {
                        let parameter = &mut self.parameters[index];
                        parameter.units = said();
                        // A default typed with this unit before the cell knew
                        // it, `10MHz`, is read again: with a unit, M is mega.
                        if let Some(default) = parameter.default_value.clone()
                            && !text.is_empty()
                            && default.ends_with(text)
                        {
                            parameter.default_value = default_of(parameter, &default, reader)?;
                        }
                    }
                    Col::Description => self.parameters[index].description = said(),
                }
                Ok(())
            }
        }
    }

    fn add(&mut self, parameter: CellParameter) -> Result<(), String> {
        self.refuse_name(&parameter.name, None)?;
        self.parameters.push(parameter);
        self.leave_waiting_only_what_is_not_declared();
        Ok(())
    }

    /// Refuse `name` for the parameter at `index`, or for a new one, when it
    /// cannot be written or another has it.
    fn refuse_name(&self, name: &str, index: Option<usize>) -> Result<(), String> {
        if self
            .parameters
            .iter()
            .enumerate()
            .any(|(other, parameter)| {
                Some(other) != index
                    && std::iter::once(&parameter.name)
                        .chain(&parameter.aliases)
                        .any(|taken| taken.eq_ignore_ascii_case(name))
            })
        {
            return Err(format!("The cell has a parameter {name} already."));
        }
        if is_known_to_the_engine(name) {
            return Err(format!(
                "{name} has a value in every circuit, so a parameter cannot take the name."
            ));
        }
        if name.eq_ignore_ascii_case(InstanceMultiplicity::PARAMETER_NAME) {
            return Err(
                "m is how many copies a placed part stands for, so a parameter cannot take the name."
                    .to_owned(),
            );
        }
        validate_parameter_name(name).map_err(|_| {
            "A parameter name is letters, digits and underscores, and starts with a letter or an underscore."
                .to_owned()
        })
    }

    fn remove(&mut self, rows: &[usize], model: &Model) {
        let removed = rows
            .iter()
            .filter(|row| **row < self.parameters.len())
            .copied()
            .collect::<Vec<_>>();
        self.held -= removed.iter().filter(|row| **row < self.held).count();
        let mut row = 0;
        let mut taken = Vec::new();
        self.parameters.retain(|parameter| {
            let keep = !removed.contains(&row);
            row += 1;
            if !keep {
                taken.push(parameter.name.clone());
            }
            keep
        });
        self.wait_for_what_the_drawing_reads(&taken, model);
        self.table.selection = None;
        self.table.others.clear();
        self.refused = None;
    }

    /// Have the names among `removed` the drawing reads wait again.
    fn wait_for_what_the_drawing_reads(&mut self, removed: &[String], model: &Model) {
        let Some(drawing) = &self.drawing else {
            return;
        };
        self.waiting.extend(
            names_the_drawing_reads(model, drawing)
                .into_iter()
                .filter(|name| removed.iter().any(|taken| taken.eq_ignore_ascii_case(name)))
                .map(|name| WaitingName {
                    name,
                    in_the_test: None,
                }),
        );
    }

    /// What the line above the buttons says, and whether Save can be
    /// pressed.
    fn hint(&self) -> (String, DialogHintTone, bool) {
        if let Some((_, reason)) = &self.refused {
            return (reason.clone(), DialogHintTone::Error, false);
        }
        if let Some(parameter) = self
            .parameters
            .iter()
            .find(|parameter| parameter.default_value.is_none())
        {
            return (
                format!(
                    "{} needs a default, which a copy that sets no value runs with.",
                    parameter.name
                ),
                DialogHintTone::Neutral,
                false,
            );
        }
        let said = match self.parameters.len() {
            0 => "The cell declares no parameters.".to_owned(),
            _ => "A copy that sets no value runs with the default.".to_owned(),
        };
        (said, DialogHintTone::Neutral, true)
    }

    /// Whether Save can be pressed: a press on it closes the open cell
    /// first, so what is typed there counts as taken.
    fn can_save(&self, reader: (&Model, &WorkbenchSession)) -> bool {
        let Some((typed, _)) = &self.entry else {
            return self.hint().2;
        };
        let mut closed = self.clone();
        closed.entry = None;
        closed.take(typed.clone(), reader);
        closed.entry.is_none() && closed.hint().2
    }

    /// The cells of the row at `row`.
    fn cells(&self, row: usize) -> Vec<Cell> {
        let Some(place) = self.place(row) else {
            return Vec::new();
        };
        let mut cells = match place {
            Place::Declared(index) => {
                let parameter = &self.parameters[index];
                Col::ALL
                    .iter()
                    .map(|col| {
                        let text = text_of(parameter, *col);
                        let cell = match col {
                            Col::Name => Cell::code(text),
                            Col::Default => Cell::code(text),
                            Col::Unit | Col::Description => Cell::text(text),
                        };
                        if self.takes_entry(place, *col) {
                            cell.editable()
                        } else {
                            cell.hint("The drawing and every placed copy read the parameter by this name. To use another, remove it and add one.")
                        }
                    })
                    .collect::<Vec<_>>()
            }
            Place::Waiting(index) => {
                let waiting = &self.waiting[index];
                let default = waiting.in_the_test.as_ref().map_or_else(
                    || Cell::empty().hint("Type a default to declare it."),
                    |value| {
                        Cell::faint(value).hint(format!(
                            "The open test gives {} this value. A default typed here takes its place inside the cell.",
                            waiting.name
                        ))
                    },
                );
                vec![
                    Cell::faint(&waiting.name),
                    default.editable(),
                    Cell::empty(),
                    Cell::faint(WAITING),
                ]
            }
            Place::New => vec![
                Cell::faint(ADD).editable(),
                Cell::empty(),
                Cell::empty(),
                Cell::empty(),
            ],
        };
        if let Some((refused, reason)) = &self.refused
            && refused.place == place
            && let Some(cell) = cells.get_mut(refused.col as usize)
        {
            *cell = Cell::code(refused.text.clone())
                .marked(Problem::Failure)
                .hint(reason.clone())
                .editable();
        }
        cells
    }
}

/// A parameter `name` with nothing said of it yet.
fn parameter_named(name: &str) -> CellParameter {
    CellParameter {
        name: name.to_owned(),
        aliases: Vec::new(),
        required: false,
        default_value: None,
        units: None,
        description: None,
        declaration: None,
    }
}

/// What the cell of `col` in `parameter`'s row shows and opens holding.
fn text_of(parameter: &CellParameter, col: Col) -> String {
    match col {
        Col::Name => Some(parameter.name.clone()),
        Col::Default => parameter.default_value.clone(),
        Col::Unit => parameter.units.clone(),
        Col::Description => parameter.description.clone(),
    }
    .unwrap_or_default()
}

pub(in crate::workbench) fn render_cell_parameters_dialog(
    state: &mut CellParametersState,
    model: &mut Model,
    workbench: &mut WorkbenchSession,
    ctx: &Context,
) {
    if !state.open {
        return;
    }
    let Some(drawing) = state.drawing.clone() else {
        state.close();
        return;
    };
    let (hint, tone, _) = state.hint();
    let entering = state.entry.is_some();
    let mut dialog = Dialog::new(TITLE, PRIMARY)
        .description(format!(
            "What each placed copy of {} can set. The drawing reads a parameter by its name in braces.",
            drawing.cell
        ))
        .size(DialogSize::Manager)
        .flush_body()
        .overlay_scrollbar()
        .ghost("Cancel")
        .primary_enabled(state.can_save((&*model, &*workbench)))
        .primary_on_enter(!entering)
        .hint(hint)
        .hint_tone(tone);
    if let Some(refusal) = state.refusal.as_deref() {
        dialog = dialog.transaction_state(
            DialogTransactionTone::Error,
            "The parameters were not saved",
            refusal,
        );
    }
    let choice = dialog.show(ctx, |ui| table(ui, state, model, workbench));
    match choice {
        DialogChoice::Primary if state.entry.is_none() && state.hint().2 => {
            match model.declare_cell_parameters(&drawing, &state.parameters) {
                Ok(_) => {
                    let said = match state.parameters.len() {
                        0 => format!("{} declares no parameters.", drawing.cell),
                        1 => format!("{} declares 1 parameter.", drawing.cell),
                        count => format!("{} declares {count} parameters.", drawing.cell),
                    };
                    workbench.prompt(said);
                    state.close();
                }
                Err(refusal) => state.refusal = Some(refusal),
            }
        }
        DialogChoice::Ghost | DialogChoice::Cancelled => state.close(),
        DialogChoice::Primary | DialogChoice::Secondary | DialogChoice::None => {}
    }
}

fn table(
    ui: &mut Ui,
    state: &mut CellParametersState,
    model: &Model,
    workbench: &WorkbenchSession,
) {
    let columns = [
        Column::name(Col::Name.head(), 140.0).unsortable(),
        Column::name(Col::Default.head(), 140.0).unsortable(),
        Column::words(Col::Unit.head(), 72.0).unsortable(),
        Column::words(Col::Description.head(), 320.0).unsortable(),
    ];
    let count = state.rows();
    let rows = (0..count).map(|row| state.cells(row)).collect::<Vec<_>>();
    let keys = (0..count as u64).map(RowKey::Number).collect::<Vec<_>>();
    let row = state
        .entry
        .as_ref()
        .map(|(typed, _)| state.row(typed.place));
    let editor = row
        .zip(state.entry.as_mut())
        .map(|(row, (typed, focus))| CellEditor {
            row,
            column: typed.col as usize,
            text: &mut typed.text,
            focus: std::mem::take(focus),
        });
    let max_height = ui.available_height().min(BODY_HEIGHT);
    let response = DataTable::new("design.cell-parameters", &columns, count)
        .state(&mut state.table)
        .keys(&keys)
        .standard_rows()
        .cell_selection()
        .multi_select()
        .editing(editor)
        .max_height(max_height)
        .show(ui, |row| rows.get(row).cloned().unwrap_or_default());
    match response.edited {
        Some(EditOutcome::Commit | EditOutcome::Left) => {
            if let Some((typed, _)) = state.entry.take() {
                state.take(typed, (model, workbench));
            }
        }
        Some(EditOutcome::Cancel) => {
            state.entry = None;
            state.refused = None;
        }
        None => {}
    }
    if let Some((row, column)) = response.edit
        && state.entry.is_none()
        && let (Some(place), Some(col)) = (state.place(row), Col::ALL.get(column))
    {
        state.open_cell(place, *col);
    }
    if response.delete && state.entry.is_none() {
        let rows = state.table.selected_rows();
        state.remove(&rows, model);
    }
}
