//! Which design the plan runs: the cell it simulates and the configuration
//! that cell elaborates under.
//!
//! A plan names its design as an ADE test names its cell and its config
//! view. It simulates the project's top cell until the reader picks another
//! cell, and follows the configuration the project marks "Used for runs"
//! until they pick another, so the selects on the page bar say what it
//! follows as well as what it would run.

use crate::state::CellViewRef;
use crate::workbench::app_state::Model;
use crate::workbench::app_state::design_history::SetupParts;
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::SimulateFeature;
use rspice_design::configuration_set::ConfigurationSet;
use rspice_simulation_contract::design_configuration::DesignConfiguration;

/// What the bar's configuration menu is called.
pub const CONFIGURATION_LABEL: &str = "Configuration";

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
