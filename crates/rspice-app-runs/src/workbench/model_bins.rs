//! The bin each transistor of the design runs as, by the engine's own
//! selection over the deck the run executes.
//!
//! The decisions are the engine's, never a second reading of the cards: the
//! inspected design deck is the run's, with the cards of the model files the
//! test reads, flattened through the whole configured hierarchy and resolved
//! by the resolver circuit construction uses. A transistor no bin of its
//! family holds is a gap, which the run check reports on the drawn device as
//! its "Model-bin coverage" finding. Each decision is read back to the
//! occurrence that draws it, so a transistor on a sheet below the root is
//! found where it is drawn.

use std::collections::HashMap;

use rspice_core::engine::{ModelBinCardInspection, ModelBinCoverageGap, ModelBinDecisions};
use rspice_vocabulary::hierarchy_path::{InstancePath, ProbeTarget};

use crate::simulation::controller::SimulationController;
use crate::state::{CellViewRef, Component, ViewType};
use rspice_app_state::workbench::app_state::model::Model;

/// What one occurrence of a transistor runs as.
#[derive(Debug, Clone, PartialEq)]
pub enum InstanceBin {
    /// The bin card the engine runs it as, with that card's window.
    Runs(ModelBinCardInspection),
    /// No bin of its family holds its geometry; the gap names the card
    /// nearest to it.
    Outside(ModelBinCoverageGap),
}

/// Every binned transistor of the configured design, by where it is drawn.
#[derive(Debug, Clone, Default)]
pub struct DesignBins {
    /// By the drawing's cell view key and the element's name in it, folded
    /// to lower case: each occurrence's path and bin.
    drawn: HashMap<(String, String), Vec<(InstancePath, InstanceBin)>>,
}

impl DesignBins {
    /// The engine's bin decisions over the inspected design deck of `model`,
    /// read back to the drawings, each card named as the deck spells it. The
    /// reason, when the deck does not build or the engine refuses its cards.
    pub fn of(model: &Model) -> Result<Self, String> {
        let (source, decisions) = decided(model)?;
        let spelled = spelled_cards(&source);
        let spell = |name: &str| {
            spelled
                .get(&name.to_ascii_lowercase())
                .cloned()
                .unwrap_or_else(|| name.to_owned())
        };
        let projection = model.plan_execution_projection().ok();
        let place = |element: &str| drawn_place(projection.as_ref(), element);
        let cards: HashMap<String, &ModelBinCardInspection> = decisions
            .inspection
            .cards
            .iter()
            .map(|card| (card.model.to_ascii_lowercase(), card))
            .collect();
        let mut drawn: HashMap<(String, String), Vec<(InstancePath, InstanceBin)>> = HashMap::new();
        for instance in &decisions.inspection.instances {
            let (Some(card), Some((path, key, leaf))) = (
                cards.get(&instance.selected_model.to_ascii_lowercase()),
                place(&instance.element),
            ) else {
                continue;
            };
            let mut card = (*card).clone();
            card.model = spell(&card.model);
            drawn
                .entry((key, leaf))
                .or_default()
                .push((path, InstanceBin::Runs(card)));
        }
        for mut gap in decisions.gaps {
            let Some((path, key, leaf)) = place(&gap.element) else {
                continue;
            };
            gap.nearest.model = spell(&gap.nearest.model);
            // The family is spelled as its bins are: `nch` of `nch.1`.
            if let Some(family) = gap.nearest.model.get(..gap.family.len())
                && family.eq_ignore_ascii_case(&gap.family)
            {
                gap.family = family.to_owned();
            }
            drawn
                .entry((key, leaf))
                .or_default()
                .push((path, InstanceBin::Outside(gap)));
        }
        Ok(Self { drawn })
    }

    /// What `component`, drawn in `cell_view`, runs as at each of its
    /// occurrences: at `occurrence` alone where the drawing is open at one
    /// place in the configured design, else wherever the design places it.
    /// Empty for a transistor whose model is not binned, and for a drawing
    /// the design does not reach.
    pub fn component(
        &self,
        cell_view: &CellViewRef,
        occurrence: Option<&InstancePath>,
        component: &Component,
    ) -> Vec<(&InstancePath, &InstanceBin)> {
        let key = (
            cell_view.key(),
            component.engine_element_name().to_ascii_lowercase(),
        );
        self.drawn
            .get(&key)
            .into_iter()
            .flatten()
            .filter(|(path, _)| occurrence.is_none_or(|open| open.same_engine_scope(path)))
            .map(|(path, bin)| (path, bin))
            .collect()
    }
}

/// The engine's bin decisions over the inspected design deck of `model`, the
/// run's own deck: what each transistor runs as, and each one no bin of its
/// family holds, in the engine's names. The reason, when the deck does not
/// build or the engine refuses its cards.
pub fn design_bin_decisions(model: &Model) -> Result<ModelBinDecisions, String> {
    decided(model).map(|(_, decisions)| decisions)
}

/// [`design_bin_decisions`], with the deck they were made over.
fn decided(model: &Model) -> Result<(String, ModelBinDecisions), String> {
    let source = SimulationController::prepare_design_netlist_for_inspection(model)
        .map_err(|error| error.to_string())?;
    let netlist = rspice_core::Netlist::parse(&source).map_err(|error| error.to_string())?;
    let decisions = rspice_core::Engine::new(rspice_core::SimulationConfig::default())
        .inspect_model_bin_decisions(&netlist)
        .map_err(|error| error.to_string())?;
    Ok((source, decisions))
}

/// Every `.model` card of `deck` by its name folded to lower case, as the
/// deck spells it: the engine folds the names it reads to upper case.
fn spelled_cards(deck: &str) -> HashMap<String, String> {
    deck.lines()
        .filter_map(|line| {
            let mut tokens = line.split(|c: char| c.is_whitespace() || c == '(');
            let directive = tokens.next()?;
            directive.eq_ignore_ascii_case(".model").then_some(())?;
            let name = tokens.find(|token| !token.is_empty())?;
            Some((name.to_ascii_lowercase(), name.to_owned()))
        })
        .collect()
}

/// Where the engine's element `element` is drawn: the occurrence's path, the
/// key of the cell view that draws it, and its name there, folded to lower
/// case. `None` for an element no schematic draws.
fn drawn_place(
    projection: Option<&rspice_design::projection::ConfigurationExecutionProjection>,
    element: &str,
) -> Option<(InstancePath, String, String)> {
    let projection = projection?;
    let target = ProbeTarget::parse(element.trim()).ok()?;
    let (path, cell_view) = if target.scope.is_root() {
        (InstancePath::root(), projection.root().clone())
    } else {
        let binding = projection.plan().engine_occurrence(&target.scope)?;
        if !matches!(
            binding.resolved_view_type(),
            ViewType::Schematic | ViewType::Testbench
        ) {
            return None;
        }
        (
            binding.instance_path().clone(),
            binding.resolved_reference().clone(),
        )
    };
    Some((path, cell_view.key(), target.leaf.to_ascii_lowercase()))
}

/// The record of the run check's finding that `component` of `cell_view`
/// falls in no bin, as the Problems page lists it, when the last check
/// found it.
pub fn uncovered_bin_finding<'a>(
    model: &'a Model,
    cell_view: &CellViewRef,
    component: u64,
) -> Option<&'a rspice_app_state::workbench::app_state::diagnostic_store::DiagnosticRecord> {
    use crate::state::{DrawnObject, PreflightRemediation};
    use rspice_app_state::workbench::app_state::diagnostic_store::{
        DiagnosticInputs, DiagnosticRoute,
    };
    model
        .diagnostics
        .batch(&DiagnosticInputs::Dispatch)?
        .records
        .iter()
        .find(|record| {
            super::preflight::is_uncovered_bin_code(&record.key.code)
                && matches!(
                    &record.route,
                    Some(DiagnosticRoute::Repair(PreflightRemediation::Drawing {
                        cell_view: drawn,
                        object: DrawnObject::Component { id, .. },
                    })) if drawn == cell_view && *id == component
                )
        })
}
