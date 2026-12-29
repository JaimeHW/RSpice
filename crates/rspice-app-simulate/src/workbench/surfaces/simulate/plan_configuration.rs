//! Which design the plan runs: the cell it simulates and the configuration
//! that cell elaborates under.
//!
//! A plan names its design as an ADE test names its cell and its config
//! view. It simulates the project's top cell until the reader picks another
//! cell, and follows the configuration the project marks "Used for runs"
//! until they pick another, so the selects on the page bar say what it
//! follows as well as what it would run.

use crate::state::{CellViewRef, PlanRootRefusal};
use crate::workbench::app_state::Model;
use crate::workbench::app_state::design_history::SetupParts;
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::SimulateFeature;
use rspice_design::configuration_set::ConfigurationSet;
use rspice_simulation_contract::design_configuration::{DesignConfiguration, PlanDesign};

#[cfg(test)]
pub(super) mod tests;

/// What the bar's menu of cells is called.
pub const CELL_LABEL: &str = "Simulates";

/// What the bar's configuration menu is called.
pub const CONFIGURATION_LABEL: &str = "Configuration";

/// What the select says after the name of a cell the project has no more.
const NOT_IN_PROJECT: &str = " (not in the project)";

/// The cells a plan can simulate and the one it simulates now. Offered only
/// where there is a choice: a project with one drawing says its cell and
/// view, as a test there has nothing to choose.
///
/// The project's top cell is listed once, as the cell a plan follows, and by
/// its own name only for a plan that names it.
pub struct CellChoices {
    /// The name of the cell simulated now, and what is said after it.
    name: String,
    note: &'static str,
    pub options: Vec<String>,
    values: Vec<Option<CellViewRef>>,
}

impl CellChoices {
    /// `None` where the project has one drawing and the plan simulates it.
    /// Whether it still does is asked as Run asks it.
    pub fn of(model: &Model) -> Option<Self> {
        let cells = model.workspace.drawn_cells(&model.library_manager);
        let chosen = model.sim_setup.simulated_cell.as_ref();
        let same =
            |cell: &CellViewRef, other: &CellViewRef| cell.key().eq_ignore_ascii_case(&other.key());
        let gone = matches!(
            model.plan_root_refusal(),
            Some(PlanRootRefusal::Gone { .. })
        );
        if cells.len() < 2 && !gone {
            return None;
        }
        let top = model.workspace.plan_simulation_root(PlanDesign {
            cell: None,
            configuration: model.sim_setup.design_configuration,
        });
        let mut options = vec![format!("Top cell \u{b7} {}", top.cell)];
        let mut values = vec![None];
        let (mut name, mut note) = match chosen {
            None => (options[0].clone(), ""),
            Some(chosen) => (chosen.cell.clone(), NOT_IN_PROJECT),
        };
        for cell in &cells {
            let is_chosen = chosen.is_some_and(|chosen| same(cell, chosen));
            if same(cell, &top) && !is_chosen {
                continue;
            }
            // Two views or two libraries may hold a cell of one name.
            let alike = cells
                .iter()
                .filter(|other| other.cell.eq_ignore_ascii_case(&cell.cell))
                .count();
            let option = if alike > 1 {
                cell.display_path()
            } else {
                cell.cell.clone()
            };
            if is_chosen {
                (name, note) = (option.clone(), "");
            }
            options.push(option);
            values.push(Some(cell.clone()));
        }
        Some(Self {
            name,
            note,
            options,
            values,
        })
    }

    /// What the select says: the cell simulated now, and whether it is gone.
    pub fn selected(&self) -> String {
        format!("{}{}", self.name, self.note)
    }

    /// Whether the project has the cell simulated now no more.
    pub fn gone(&self) -> bool {
        !self.note.is_empty()
    }

    /// [`Self::selected`] with the name as `shorten` leaves it, given what is
    /// said after the name. That is never shortened: it is what is wrong.
    pub fn selected_with(&self, shorten: impl FnOnce(&str, &str) -> String) -> String {
        format!("{}{}", shorten(&self.name, self.note), self.note)
    }

    /// The cell option `index` names, `None` for the project's top cell.
    pub fn value(&self, index: usize) -> Option<Option<CellViewRef>> {
        self.values.get(index).cloned()
    }
}

/// The configurations a plan can name, in the order the Configuration page
/// lists them, and the one it names now. A configuration belongs to its top
/// cell, so a plan that names a cell can name only that cell's.
pub struct ConfigurationChoices {
    pub selected: String,
    pub options: Vec<String>,
    values: Vec<DesignConfiguration>,
}

impl ConfigurationChoices {
    pub fn of(model: &Model) -> Self {
        let catalog = &*model.workspace.content.configuration_sets;
        let cell = model.sim_setup.simulated_cell.as_ref();
        let of_the_cell = |configuration: &&ConfigurationSet| {
            cell.is_none_or(|cell| starts_from(configuration, cell))
        };
        let marked = catalog
            .active()
            .filter(of_the_cell)
            .map_or("Default", |configuration| configuration.name());
        let mut options = vec![
            format!("Used for runs \u{b7} {marked}"),
            "Default".to_owned(),
        ];
        let mut values = vec![
            DesignConfiguration::UsedForRuns,
            DesignConfiguration::BuiltIn,
        ];
        for configuration in catalog.configurations().iter().filter(of_the_cell) {
            options.push(configuration.name().to_owned());
            values.push(DesignConfiguration::Named(configuration.id()));
        }
        let design = model.sim_setup.design_configuration;
        let selected = values
            .iter()
            .position(|value| *value == design)
            .map_or_else(
                || {
                    // One of another cell, which the run refuses, or gone.
                    let named = match design {
                        DesignConfiguration::Named(id) => catalog.find(id),
                        _ => None,
                    };
                    named
                        .map_or("Deleted configuration", ConfigurationSet::name)
                        .to_owned()
                },
                |index| options[index].clone(),
            );
        Self {
            selected,
            options,
            values,
        }
    }

    /// The configuration option `index` names.
    pub fn value(&self, index: usize) -> Option<DesignConfiguration> {
        self.values.get(index).copied()
    }
}

/// Whether `configuration` is one of `cell`'s: its instance paths start
/// there.
fn starts_from(configuration: &ConfigurationSet, cell: &CellViewRef) -> bool {
    configuration.root().key().eq_ignore_ascii_case(&cell.key())
}

/// Make `cell` the cell the active plan simulates, `None` for the project's
/// top cell, as one step of the setup's Undo and a change to the plan with
/// its receipt. A configuration belongs to its top cell, so one the plan
/// named for another cell goes back to "Used for runs" in the same step.
/// Returns whether it changed anything; why the plan refused it is the error.
pub fn commit_simulated_cell(
    cx: &mut Cx<'_, SimulateFeature>,
    cell: Option<CellViewRef>,
) -> Result<bool, String> {
    if cx.model.sim_setup.simulated_cell == cell {
        return Ok(false);
    }
    let step = cx.model.setup_snapshot(SetupParts::DESIGN);
    let mut setup = cx.model.sim_setup.clone();
    if let (DesignConfiguration::Named(id), Some(cell)) = (setup.design_configuration, &cell)
        && cx
            .model
            .workspace
            .content
            .configuration_sets
            .find(id)
            .is_none_or(|configuration| !starts_from(configuration, cell))
    {
        setup.design_configuration = DesignConfiguration::UsedForRuns;
    }
    let name = cell.as_ref().map_or_else(
        || "the project's top cell".to_owned(),
        |cell| cell.cell.clone(),
    );
    setup.simulated_cell = cell;
    let receipt = setup
        .commit_active_plan_configuration_change(format!("The test simulates {name}."))
        .map_err(|error| error.to_string())?;
    cx.model.sim_setup = setup;
    cx.model.record_setup_change("cell to simulate", step);
    crate::workbench::simulate::invalidate_preflight(cx);
    cx.model.record_plan_receipt(receipt.status_line());
    Ok(true)
}

/// Make `design` the configuration the active plan runs, as one step of the
/// setup's Undo and a change to the plan with its receipt. Returns whether it
/// changed anything; why the plan refused it is the error.
pub fn commit_design_configuration(
    cx: &mut Cx<'_, SimulateFeature>,
    design: DesignConfiguration,
) -> Result<bool, String> {
    if cx.model.sim_setup.design_configuration == design {
        return Ok(false);
    }
    let step = cx.model.setup_snapshot(SetupParts::DESIGN);
    let name = match design {
        DesignConfiguration::UsedForRuns => "the configuration used for runs".to_owned(),
        DesignConfiguration::BuiltIn => "Default".to_owned(),
        DesignConfiguration::Named(id) => cx
            .model
            .workspace
            .content
            .configuration_sets
            .find(id)
            .map(|configuration| configuration.name().to_owned())
            .ok_or_else(|| "That configuration no longer exists.".to_owned())?,
    };
    let mut setup = cx.model.sim_setup.clone();
    setup.design_configuration = design;
    let receipt = setup
        .commit_active_plan_configuration_change(format!("The test runs {name}."))
        .map_err(|error| error.to_string())?;
    cx.model.sim_setup = setup;
    cx.model.record_setup_change("configuration", step);
    crate::workbench::simulate::invalidate_preflight(cx);
    cx.model.record_plan_receipt(receipt.status_line());
    Ok(true)
}
