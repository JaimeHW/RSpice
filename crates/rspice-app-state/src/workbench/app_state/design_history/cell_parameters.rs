//! The parameters a cell drawn as a schematic declares, given as one step
//! of Undo.
//!
//! A drawn cell's parameters stand on its drawing's cell view, where the
//! netlist reads them as the formals of the cell's `.subckt` line, the
//! property sheet of every placed copy reads its fields, and the symbol
//! reads the values its labels letter. A step holds what the view stated
//! before and after; a change made to it since refuses the step.

use super::*;
use crate::state::ViewType;
use rspice_design::library::metadata::{
    CellParameter, PARAMETER_CONTRACT_KEY, cell_parameter_contract, encode_parameter_contract,
};

/// One change to the parameters a cell's drawing declares.
#[derive(Debug, Clone)]
pub struct CellParametersRecord {
    description: String,
    drawing: CellViewRef,
    before: Option<String>,
    after: Option<String>,
}

impl Model {
    /// The drawing that declares the parameters of the cell in front: the
    /// schematic itself, or, from a symbol, its cell's schematic. `None` for
    /// a cell nothing can place, which has no symbol, and for one whose
    /// parameters a compiled module or a bound model declares.
    pub fn parameter_drawing(&self) -> Option<CellViewRef> {
        let front = &self.workspace.content.active_view;
        let cell = self
            .library_manager
            .get_library(&front.library)?
            .get_cell(&front.cell)?;
        let view = cell.get_view(&front.view)?;
        let drawing = match view.view_type {
            ViewType::Schematic => view,
            ViewType::Symbol if self.symbol_model_binding(front).is_none() => {
                cell.get_view("schematic")?
            }
            _ => return None,
        };
        let placed = (cell.views.values()).any(|view| view.view_type == ViewType::Symbol);
        (placed || drawing.metadata.contains_key(PARAMETER_CONTRACT_KEY))
            .then(|| CellViewRef::new(&front.library, &front.cell, &drawing.name))
    }

    /// The parameters the cell of `drawing` declares to its placed copies, in
    /// the order it declares them, or why they cannot be read.
    pub fn declared_cell_parameters(
        &self,
        drawing: &CellViewRef,
    ) -> Result<Vec<CellParameter>, String> {
        let cell = self
            .library_manager
            .get_library(&drawing.library)
            .and_then(|library| library.get_cell(&drawing.cell))
            .ok_or_else(|| format!("Cell {} no longer exists.", drawing.display_path()))?;
        cell_parameter_contract(cell, cell.get_view(&drawing.view))
    }

    /// Have the cell of `drawing` declare `parameters`, as one step of Undo.
    /// Whether that changed anything. Refused where the drawing takes no
    /// edit, and for names that cannot be one list.
    pub fn declare_cell_parameters(
        &mut self,
        drawing: &CellViewRef,
        parameters: &[CellParameter],
    ) -> Result<bool, String> {
        if self.view_read_only_cause(drawing).is_some() || self.drawing_read_only(drawing) {
            return Err(format!(
                "{} is open read-only, so its parameters cannot change.",
                drawing.display_path()
            ));
        }
        if self.declared_cell_parameters(drawing).as_deref() == Ok(parameters) {
            return Ok(false);
        }
        // A cell that declares none passes what its copies set through, as
        // one nobody gave parameters does.
        let after = if parameters.is_empty() {
            None
        } else {
            Some(encode_parameter_contract(parameters)?)
        };
        let before = stated(self, drawing).cloned();
        state_parameters(self, drawing, after.as_deref())?;
        self.push_project_record(
            RecordHeader::project_only(),
            ProjectDesignBody::CellParameters(Box::new(CellParametersRecord {
                description: format!("Set parameters of {}", drawing.cell),
                drawing: drawing.clone(),
                before,
                after,
            })),
        );
        Ok(true)
    }
}

impl CellParametersRecord {
    pub(super) fn description(&self) -> &str {
        &self.description
    }

    pub(super) fn after_design_matches(&self, state: &Model) -> bool {
        stated(state, &self.drawing) == self.after.as_ref()
    }

    pub(super) fn before_design_matches(&self, state: &Model) -> bool {
        stated(state, &self.drawing) == self.before.as_ref()
    }

    pub(super) fn validate_mutation(&self, state: &Model, operation: &str) -> Result<(), String> {
        if !state.project_open.is_open() {
            return Err(format!(
                "The change to the parameters of {} cannot be {operation} without an open project.",
                self.drawing.cell
            ));
        }
        if state.view_read_only_cause(&self.drawing).is_some() {
            return Err(format!(
                "The change to the parameters of {} cannot be {operation} while the cell is read-only.",
                self.drawing.cell
            ));
        }
        Ok(())
    }

    pub(super) fn apply_before(&mut self, state: &mut Model) -> Result<(), String> {
        self.validate_mutation(state, "undone")?;
        if !self.after_design_matches(state) {
            return Err(self.changed_since("undone"));
        }
        state_parameters(state, &self.drawing, self.before.as_deref())
    }

    pub(super) fn apply_after(&mut self, state: &mut Model) -> Result<(), String> {
        self.validate_mutation(state, "redone")?;
        if !self.before_design_matches(state) {
            return Err(self.changed_since("redone"));
        }
        state_parameters(state, &self.drawing, self.after.as_deref())
    }

    fn changed_since(&self, operation: &str) -> String {
        format!(
            "The change to the parameters of {} cannot be {operation} because they changed since.",
            self.drawing.cell
        )
    }
}

/// What the view `drawing` states its cell's parameters as.
fn stated<'a>(state: &'a Model, drawing: &CellViewRef) -> Option<&'a String> {
    state
        .library_manager
        .get_library(&drawing.library)?
        .get_cell(&drawing.cell)?
        .get_view(&drawing.view)?
        .metadata
        .get(PARAMETER_CONTRACT_KEY)
}

/// Have the view `drawing` state its cell's parameters as `contract`, or
/// state none.
fn state_parameters(
    state: &mut Model,
    drawing: &CellViewRef,
    contract: Option<&str>,
) -> Result<(), String> {
    let gone = || format!("Cell view {} no longer exists.", drawing.display_path());
    let mut library = state
        .library_manager
        .edit_library(&drawing.library)
        .ok_or_else(gone)?;
    let mut metadata = library
        .library()
        .get_cell(&drawing.cell)
        .and_then(|cell| cell.get_view(&drawing.view))
        .map(|view| view.metadata.clone())
        .ok_or_else(gone)?;
    match contract {
        Some(contract) => metadata.insert(PARAMETER_CONTRACT_KEY.to_owned(), contract.to_owned()),
        None => metadata.remove(PARAMETER_CONTRACT_KEY),
    };
    library.replace_view_metadata(&drawing.cell, &drawing.view, metadata);
    library.mark_view_modified(&drawing.cell, &drawing.view);
    state.workspace.content.project_metadata_dirty = true;
    state.design_execution_epoch = state.design_execution_epoch.wrapping_add(1);
    state.netlist_artifacts.current_generation_input_digest = None;
    Ok(())
}
