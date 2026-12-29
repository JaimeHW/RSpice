//! The sources a Source or Supply row may name.
//!
//! A run sets a source per corner by rewriting the DC level on its card at
//! the top of the deck. A source drawn inside a cell is written inside that
//! cell's subcircuit, where no row reaches it, and a card with no DC level
//! has nothing to rewrite. The menus list every source the run reaches, a
//! cell's by its occurrence path so two drawn alike are told apart, and give
//! each one a row cannot set the reason.

use rspice_simulation_contract::run_set::RunSetDimension;

use super::super::run_points::SupplyShares;
use crate::state::{CellViewRef, Component};
use crate::workbench::app_state::Model;

/// One independent source, as the Source and Supply menus list it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AxisSource {
    /// What the menus list: the name of a source drawn on the testbench, the
    /// occurrence path of one drawn inside a cell.
    pub label: String,
    /// The deck name a row naming it holds.
    pub reference: String,
    /// Whether it is drawn on the testbench, where a row can name it.
    pub on_testbench: bool,
    /// Whether it is a voltage source, which a Supply row may name.
    pub voltage: bool,
    /// Why a Source row cannot set it, `None` when one can.
    pub source_refusal: Option<String>,
    /// Why a Supply row cannot scale it, `None` when one can.
    pub supply_refusal: Option<String>,
    /// The DC level the test drives it at, as written, where a Supply row can
    /// scale it.
    pub level: Option<String>,
}

/// Every independent source the open test's run reaches, the testbench's
/// own first, each with why a row cannot set it, as the test drives it.
#[must_use]
pub fn axis_sources(model: &Model) -> Vec<AxisSource> {
    let (sources, _) = model.test_excitations();
    let stimuli = model.test_stimuli();
    let testbench = model.plan_root_reference();
    let drawn = model.workspace.schematic_of_root(
        &testbench,
        &model.workspace.content.active_view,
        &model.schematic,
    );
    sources
        .into_iter()
        .map(|source| {
            if let Some(occurrence) = source.occurrence.as_ref().filter(|path| !path.is_root()) {
                let label = format!("{occurrence}/{}", source.reference);
                let inside = format!(
                    "{label} is drawn inside {occurrence}, and a run can set only the \
                     sources drawn on {}.",
                    testbench.cell
                );
                return AxisSource {
                    label,
                    reference: source.reference,
                    on_testbench: false,
                    voltage: source.is_voltage,
                    source_refusal: Some(inside.clone()),
                    supply_refusal: Some(inside),
                    level: None,
                };
            }
            // A list read from the sheet in front, when the design does not
            // resolve, finds its sources there.
            let placed = drawn
                .as_ref()
                .and_then(|drawn| placed(drawn.design.document().components.iter(), &source))
                .or_else(|| placed(model.schematic.document().components.iter(), &source));
            let (source_refusal, supply_refusal, level) = placed
                .map_or((None, None, None), |placed| {
                    refusals(&stimuli, &testbench, placed, &source.reference)
                });
            AxisSource {
                label: source.reference.clone(),
                reference: source.reference,
                on_testbench: true,
                voltage: source.is_voltage,
                source_refusal,
                supply_refusal,
                level,
            }
        })
        .collect()
}

/// The component `source` names among `components`.
fn placed<'a>(
    mut components: impl Iterator<Item = &'a Component>,
    source: &crate::simulation::placed_sources::PlacedSource,
) -> Option<&'a Component> {
    components.find(|component| component.id == source.component_id)
}

/// What each source of every Supply row that names several is set to against
/// the row's value, where the design states each one's voltage as a number.
#[must_use]
pub fn supply_shares(model: &Model) -> SupplyShares {
    let state = &model.sim_setup.run_set;
    let several = |axis: &&RunSetDimension| axis.enabled && axis.target.supply_sources().len() > 1;
    if !state.dimensions.iter().any(|axis| several(&axis)) {
        return SupplyShares::default();
    }
    let levels = SupplyLevels::of(model);
    let rows = state.dimensions.iter().filter(several);
    SupplyShares::of(rows.filter_map(|axis| {
        let sources = axis.target.supply_sources();
        let volts = sources
            .iter()
            .map(|name| levels.volts(name))
            .collect::<Option<Vec<_>>>()?;
        let first = volts.first()?.abs();
        let shares = sources
            .iter()
            .cloned()
            .zip(volts.iter().map(|volts| volts / first));
        Some((axis.id.clone(), shares.collect()))
    }))
}

/// The voltage the design gives each source a Supply row can scale.
pub struct SupplyLevels(Vec<(String, f64)>);

impl SupplyLevels {
    #[must_use]
    pub fn of(model: &Model) -> Self {
        let variables = model.test_variables();
        let axes = &model.sim_setup.run_set.dimensions;
        let swept = |name: &str| {
            axes.iter().filter(|axis| axis.enabled).any(|axis| {
                axis.target
                    .variable()
                    .is_some_and(|swept| swept.eq_ignore_ascii_case(name))
            })
        };
        let levels = axis_sources(model).into_iter().filter_map(|source| {
            let volts = variables.voltage(source.level.as_deref()?, swept)?;
            (volts != 0.0).then_some((source.reference, volts))
        });
        Self(levels.collect())
    }

    /// The voltage of the source `name`, where it is one number and not 0 V,
    /// which nothing can be scaled from.
    #[must_use]
    pub fn volts(&self, name: &str) -> Option<f64> {
        self.0
            .iter()
            .find(|(source, _)| source.eq_ignore_ascii_case(name))
            .map(|(_, volts)| *volts)
    }
}

/// Why a Source row, and a Supply row, cannot set `placed`, drawn on
/// `testbench`, as the open test drives it, and the DC level a Supply row
/// scales it from.
fn refusals(
    stimuli: &rspice_design::stimulus_library::test_choice::TestStimuli<'_>,
    testbench: &CellViewRef,
    placed: &Component,
    reference: &str,
) -> (Option<String>, Option<String>, Option<String>) {
    let driven = stimuli.driven(Some(testbench), placed);
    let source = (!rspice_simulation::netlist_gen::source_card_states_dc(&driven))
        .then(|| format!("{reference} has no DC level for a run to set."));
    let scales = rspice_simulation::netlist_gen::supply_card_scales(&driven);
    let supply = (!scales).then(|| {
        format!("{reference} is not a DC source, and a supply row scales only a DC source.")
    });
    let level = scales
        .then(|| rspice_simulation::netlist_gen::source_card_dc_level(&driven))
        .flatten();
    (source, supply, level)
}
