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
//! found where it is drawn, and one inside a part's own subcircuit, as a
//! foundry kit's is, at the part.

use std::collections::HashMap;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use rspice_core::engine::{ModelBinCardInspection, ModelBinCoverageGap, ModelBinDecisions};
use rspice_core::netlist::card_as_written;
use rspice_design::projection::ConfigurationExecutionProjection;
use rspice_vocabulary::hierarchy_path::{InstancePath, ProbeTarget};

use crate::simulation::controller::SimulationController;
#[cfg(not(target_arch = "wasm32"))]
use crate::simulation::controller::prepared_run::InspectedDesignDeck;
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
        Ok(Self::read_back(
            &source,
            decisions,
            model.plan_execution_projection().ok().as_ref(),
        ))
    }

    /// `decisions`, made over the deck `source`, read back to the drawings
    /// of `projection` that draw each element.
    fn read_back(
        source: &str,
        decisions: ModelBinDecisions,
        projection: Option<&ConfigurationExecutionProjection>,
    ) -> Self {
        let spelled = spelled_cards(source);
        let spell = |name: &str| {
            spelled
                .get(&name.to_ascii_lowercase())
                .cloned()
                .unwrap_or_else(|| name.to_owned())
        };
        let place = |element: &str| drawn_place(projection, element);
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
            card.model = spell(&card_as_written(&card.model, &instance.element));
            drawn
                .entry((key, leaf))
                .or_default()
                .push((path, InstanceBin::Runs(card)));
        }
        for mut gap in decisions.gaps {
            let Some((path, key, leaf)) = place(&gap.element) else {
                continue;
            };
            let written = card_as_written(&gap.nearest.model, &gap.element);
            gap.family = card_as_written(&gap.family, &gap.element);
            gap.nearest.model = spell(&written);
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
        Self { drawn }
    }

    /// What `component`, drawn in `cell_view`, runs as at each of its
    /// occurrences: at `occurrence` alone where the drawing is open at one
    /// place in the configured design, else wherever the design places it.
    /// Empty for a transistor whose model is not binned, and for a drawing
    /// the design does not reach.
    pub fn component(
        &self,
        model: &Model,
        cell_view: &CellViewRef,
        occurrence: Option<&InstancePath>,
        component: &Component,
    ) -> Vec<(&InstancePath, &InstanceBin)> {
        let key = (
            cell_view.key(),
            model.element_run_as(component).to_ascii_lowercase(),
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

/// What [`DesignBins::of`] reads of a model, taken from it so the bins can be
/// worked out on another thread: the design deck, netlisted, with what
/// binding it to the model files reads, and the configured design its
/// elements are read back to.
#[cfg(not(target_arch = "wasm32"))]
pub struct DesignBinsRequest {
    deck: InspectedDesignDeck,
    projection: Option<ConfigurationExecutionProjection>,
}

#[cfg(not(target_arch = "wasm32"))]
impl DesignBinsRequest {
    /// What working out the bins of `model` reads. The reason, when the
    /// design does not netlist.
    pub fn of(model: &Model) -> Result<Self, String> {
        Ok(Self {
            deck: InspectedDesignDeck::of(model).map_err(|error| error.to_string())?,
            projection: model.plan_execution_projection().ok(),
        })
    }

    /// [`DesignBins::of`] the model this was taken from, as it stood. `None`
    /// once `abort` is set: nothing reads the answer any more.
    fn answer_unless(self, abort: &AtomicBool) -> Option<Result<DesignBins, String>> {
        let source = match self.deck.build() {
            Ok(source) => source,
            Err(error) => return Some(Err(error.to_string())),
        };
        if abort.load(Ordering::Relaxed) {
            return None;
        }
        Some(
            decide(&source).map(|decisions| {
                DesignBins::read_back(&source, decisions, self.projection.as_ref())
            }),
        )
    }
}

/// [`DesignBins`] worked out off the frame, beside the runs, so a view that states a transistor's bin keeps its frame
/// while the design deck is built and every transistor resolved. Dropping
/// the job lets its answer go.
#[cfg(not(target_arch = "wasm32"))]
pub struct DesignBinsJob {
    abort: Arc<AtomicBool>,
    /// The answer once it is ready, and the signal that it is.
    answer: Arc<(Mutex<Answered>, Condvar)>,
}

/// What a [`DesignBinsJob`] has answered.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct Answered {
    /// The answer, until it is taken.
    answer: Option<Result<DesignBins, String>>,
    /// Whether the job has answered, taken or not.
    done: bool,
}

#[cfg(not(target_arch = "wasm32"))]
impl DesignBinsJob {
    /// Start working out what `request` asks. `wake` is called once, from
    /// the working thread, when the answer is ready: a view asks for its
    /// next frame.
    pub fn start(request: DesignBinsRequest, wake: impl Fn() + Send + Sync + 'static) -> Self {
        let job = Self {
            abort: Arc::new(AtomicBool::new(false)),
            answer: Arc::new((Mutex::new(Answered::default()), Condvar::new())),
        };
        let abort = Arc::clone(&job.abort);
        let answer = Arc::clone(&job.answer);
        rspice_simulation::runner::spawn_for_view(
            "Resolving the model bins",
            move || {
                (!abort.load(Ordering::Relaxed))
                    .then(|| request.answer_unless(&abort))
                    .flatten()
            },
            move |outcome| {
                if let Some(outcome) = outcome.unwrap_or_else(|stopped| Some(Err(stopped))) {
                    answered(&answer, outcome);
                    wake();
                }
            },
        );
        job
    }

    /// The answer, once it is ready; `None` while the job works. The answer
    /// is handed over once.
    pub fn take(&self) -> Option<Result<DesignBins, String>> {
        self.answer
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .answer
            .take()
    }

    /// Block until the job has answered.
    pub fn wait(&self) {
        let (slot, ready) = &*self.answer;
        let _answered = ready
            .wait_while(
                slot.lock().unwrap_or_else(PoisonError::into_inner),
                |answered| !answered.done,
            )
            .unwrap_or_else(PoisonError::into_inner);
    }
}

/// Hand `outcome` to the job whose answer `slot` holds.
#[cfg(not(target_arch = "wasm32"))]
fn answered(slot: &(Mutex<Answered>, Condvar), outcome: Result<DesignBins, String>) {
    let (answer, ready) = slot;
    *answer.lock().unwrap_or_else(PoisonError::into_inner) = Answered {
        answer: Some(outcome),
        done: true,
    };
    ready.notify_all();
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for DesignBinsJob {
    fn drop(&mut self) {
        self.abort.store(true, Ordering::Relaxed);
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl std::fmt::Debug for DesignBinsJob {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DesignBinsJob")
            .field("aborted", &self.abort.load(Ordering::Relaxed))
            .finish_non_exhaustive()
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
    let decisions = decide(&source)?;
    Ok((source, decisions))
}

/// The engine's bin decisions over the design deck `source`.
fn decide(source: &str) -> Result<ModelBinDecisions, String> {
    let netlist = rspice_core::Netlist::parse(source).map_err(|error| error.to_string())?;
    rspice_core::Engine::new(rspice_core::SimulationConfig::default())
        .inspect_model_bin_decisions(&netlist)
        .map_err(|error| error.to_string())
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
    projection: Option<&ConfigurationExecutionProjection>,
    element: &str,
) -> Option<(InstancePath, String, String)> {
    let drawn = drawn_element(projection?, element)?;
    Some((
        drawn.path,
        drawn.cell_view.key(),
        drawn.element.to_ascii_lowercase(),
    ))
}

/// The drawing that draws an element of the deck, and the element there.
pub(super) struct DrawnElement {
    /// The occurrence, as the design spells its path.
    pub(super) path: InstancePath,
    pub(super) cell_view: CellViewRef,
    /// The name the deck writes there: the element's own, or the part's whose
    /// subcircuit holds it.
    pub(super) element: String,
    /// Whether the element is inside that part's subcircuit.
    pub(super) inside: bool,
}

/// Where the engine's element `element` is drawn in the configured design.
/// One inside a part's own subcircuit, which no schematic draws, is drawn as
/// the part.
pub(super) fn drawn_element(
    projection: &ConfigurationExecutionProjection,
    element: &str,
) -> Option<DrawnElement> {
    let target = ProbeTarget::parse(element.trim()).ok()?;
    let mut scope = target.scope;
    let mut leaf = target.leaf;
    let mut inside = false;
    loop {
        let drawn = if scope.is_root() {
            Some((InstancePath::root(), projection.root().clone()))
        } else {
            projection
                .plan()
                .engine_occurrence(&scope)
                .filter(|binding| {
                    matches!(
                        binding.resolved_view_type(),
                        ViewType::Schematic | ViewType::Testbench
                    )
                })
                .map(|binding| {
                    (
                        binding.instance_path().clone(),
                        binding.resolved_reference().clone(),
                    )
                })
        };
        if let Some((path, cell_view)) = drawn {
            return Some(DrawnElement {
                path,
                cell_view,
                element: leaf,
                inside,
            });
        }
        leaf = scope.segments().last()?.clone();
        scope = scope.parent()?;
        inside = true;
    }
}

/// The record of the run check's finding that `component` of `cell_view`
/// falls in no bin, as the Problems page lists it, when the last check
/// found it.
#[cfg(any(test, feature = "test-support"))]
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
