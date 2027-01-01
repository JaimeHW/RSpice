//! A working view: how one plan's results are drawn, or one deck's, or one
//! imported run's.
//!
//! It is a result document like any other, kept in the project beside the
//! saved ones and edited the same way; the document bar does not list it.
//! Each analysis has a pane that plots only the signals the reader plots.
//! Following a new run moves each pane onto the analysis of that run that
//! answers to its own and each trace onto the signal of the same name there;
//! a signal the new run lacks keeps its trace, marked missing.

use super::lookup::Entities;
use super::*;

/// Whose working view a document is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum WorkingViewSource {
    /// The runs of one simulation plan.
    Plan { plan_id: SimulationPlanId },
    /// The runs of one deck, however it is edited between them.
    Deck { deck_id: RunDeckId },
    /// One imported run, which neither a plan nor a deck produced.
    Imported { dataset_id: DatasetId },
}

/// The namespace a deck is known in by what its runs record of it.
#[cfg(feature = "engine-evidence")]
const DECKS: uuid::Uuid = uuid::Uuid::from_u128(0x6f1d_52c8_9a3e_4b07_8d14_2e90_c7b5_a361);

impl WorkingViewSource {
    /// Whose working view draws `run`.
    #[cfg(feature = "engine-evidence")]
    #[must_use]
    pub fn of<A>(run: &crate::run::SimulationRun<A>) -> Self {
        let imported = Self::Imported {
            dataset_id: run.dataset_id,
        };
        let Some(receipt) = run.prepared_receipt() else {
            return imported;
        };
        match (receipt.simulation_plan_id(), run.deck()) {
            (Some(plan_id), _) => Self::Plan { plan_id },
            (None, Some(deck)) => Self::of_deck(deck),
            (None, None) => imported,
        }
    }

    /// Whose working view draws the runs of `deck`, by the name they record.
    #[cfg(feature = "engine-evidence")]
    #[must_use]
    pub fn of_deck(deck: &str) -> Self {
        Self::Deck {
            deck_id: RunDeckId::from_namespace(DECKS, deck.as_bytes()),
        }
    }

    /// Whether its runs come one after another, so that its view follows the
    /// newest of them until the reader picks another.
    #[must_use]
    pub const fn is_run_again(self) -> bool {
        !matches!(self, Self::Imported { .. })
    }

    /// The title the view is kept under: unique in its project, and never
    /// shown, since the view is reached through its runs.
    #[must_use]
    pub fn title(self) -> String {
        match self {
            Self::Plan { plan_id } => format!("View of plan {plan_id}"),
            Self::Deck { deck_id } => format!("View of deck {deck_id}"),
            Self::Imported { dataset_id } => format!("View of run {dataset_id}"),
        }
    }
}

/// One analysis a working view gains: the pane that draws it and the signals
/// it plots to begin with.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkingPane {
    pub title: String,
    pub kind: PaneKind,
    pub viewer_id: String,
    pub analysis_id: AnalysisInstanceId,
    pub plotted: Vec<String>,
}

impl VisualizationDocument {
    /// The working view of `source` over `dataset`, a reference to one run,
    /// with one pane for each of `panes`, stacked in their order.
    pub fn new_working_view(
        source: WorkingViewSource,
        dataset: SourceDataset,
        tracking: ResultDocumentTracking,
        panes: Vec<WorkingPane>,
    ) -> Result<Self, VisualizationError> {
        tracking.validate(Some(source))?;
        let binding = dataset.binding();
        let mut document = Self::new(source.title(), vec![dataset])?;
        document.working_view = Some(source);
        document.tracking = tracking;
        // The generic constructor's unbound placeholder is not one of the
        // view's analyses.
        document.panes.retain(|_| false);
        document.add_view_panes(binding, panes, &mut Vec::new())?;
        document.validate()?;
        Ok(document)
    }

    /// Whose working view this is; `None` for a saved document.
    #[must_use]
    pub const fn working_view(&self) -> Option<WorkingViewSource> {
        self.working_view
    }

    /// Makes this working view the one of `source`, whose runs record their
    /// deck by another name now.
    pub fn follow_renamed_deck(&mut self, source: WorkingViewSource) {
        self.working_view = Some(source);
        self.title = source.title();
    }

    /// A saved document copied whole from this working view under `title`:
    /// every pane, trace (a hidden one stays hidden), marker, axis, cursor
    /// and expression, and whether it follows its plan's newest run or stays
    /// on the run it shows. A copy of a deck's view stays: a document follows
    /// a plan alone.
    pub fn saved_copy(&self, title: impl Into<String>) -> Result<Self, VisualizationError> {
        if self.working_view.is_none() {
            return Err(VisualizationError::InvalidValue {
                field: "visualization-document.working-view",
                message: "only a working view is saved as a document".to_owned(),
            });
        }
        let title = title.into();
        validate_label("visualization-document.title", &title)?;
        let mut document = self.clone();
        document.id = ResultDocumentId::new();
        document.revision = ObjectRevision::INITIAL;
        document.changes = journal::Changes::fresh();
        document.title = title;
        document.working_view = None;
        if document.tracking.simulation_plan_id.is_none() {
            document.tracking = ResultDocumentTracking::pinned();
        }
        document.validate()?;
        Ok(document)
    }

    /// The pane that draws `analysis_id`, an analysis of a run by the identity
    /// of its solve.
    #[must_use]
    pub fn pane_of_analysis(&self, analysis_id: AnalysisInstanceId) -> Option<&Pane> {
        self.panes.iter().find(|pane| {
            pane.binding
                .is_some_and(|binding| binding.analysis_id == analysis_id)
        })
    }

    /// The pane whose analysis the data browser last showed, which a run of
    /// the plan opens on.
    #[must_use]
    pub fn shown_pane(&self) -> Option<&Pane> {
        self.panes.iter().find(|pane| pane.shown)
    }

    /// A pane with its canonical axes for each of `panes`, analyses of the
    /// run `dataset`, plotting the signals it names. They go below the view's
    /// last pane in their order; that pane is looked for once, for a run
    /// solves an analysis at thousands of points and each has a pane.
    pub(super) fn add_view_panes(
        &mut self,
        dataset: DatasetBinding,
        panes: Vec<WorkingPane>,
        created: &mut Vec<EntityRef>,
    ) -> Result<(), VisualizationError> {
        let page_id = self.pages[0].id;
        let on_page = self.panes.iter().filter(|pane| pane.page_id == page_id);
        let mut last = on_page
            .max_by_key(|pane| pane.order)
            .map(|pane| (pane.id, pane.order));
        for pane in panes {
            let (placement, order) = match last {
                None => (PanePlacement::Primary, 0),
                Some((anchor_pane_id, order)) => (
                    PanePlacement::Below { anchor_pane_id },
                    order
                        .checked_add(1)
                        .ok_or(VisualizationError::IdentitySpaceExhausted)?,
                ),
            };
            let made = NewPane {
                page_id,
                title: pane.title,
                kind: pane.kind,
                viewer_id: pane.viewer_id.clone(),
                binding: Some(PaneDataBinding {
                    analysis_id: pane.analysis_id,
                    dataset,
                }),
                placement,
                plotted: Vec::new(),
            };
            let pane_id = self.push_pane(made, order)?;
            created.push(EntityRef::Pane(pane_id));
            self.provision_axes(pane_id, &pane.viewer_id, created)?;
            self.set_signals_plotted(pane_id, &pane.plotted, true, created)?;
            last = Some((pane_id, order));
        }
        Ok(())
    }

    /// Plot or take off the signals `names` of the analysis `pane_id` draws.
    /// Plotting shows each one's traces, or adds a trace for a signal the
    /// pane has none of; taking off hides every trace of each. Each signal's
    /// traces are looked up, not searched for, and its dataset's signals are
    /// read once, so the edit costs what it names, not what the view holds.
    pub(super) fn set_signals_plotted(
        &mut self,
        pane_id: PaneId,
        names: &[String],
        plotted: bool,
        created: &mut Vec<EntityRef>,
    ) -> Result<(), VisualizationError> {
        let pane = self.pane(pane_id)?;
        let (binding, viewer_id) = (pane.binding, pane.viewer_id.clone());
        for name in names {
            validate_label("trace.signal", name)?;
        }
        let mut new = Vec::new();
        for name in names {
            if !self.traces.show_signal(pane_id, name, plotted) {
                new.push(name);
            }
        }
        if !plotted || new.is_empty() {
            return Ok(());
        }
        // A signal named twice is drawn once.
        if new.len() > 1 {
            let mut added = HashSet::with_capacity(new.len());
            new.retain(|name| added.insert(name.as_str()));
        }
        if let Some(preparation) = self.plot_preparation(pane_id) {
            let prepared = preparation.prepare(new.into_iter().cloned().collect())?;
            return self.plot_prepared(prepared, created);
        }
        let binding = binding.ok_or_else(|| VisualizationError::InvalidValue {
            field: "pane.binding",
            message: "only a pane bound to an analysis plots its signals".to_owned(),
        })?;
        let mut traces = Vec::with_capacity(new.len());
        {
            let dataset = self.dataset_for_binding(binding.dataset)?;
            let signals = apply::SignalNames::of(dataset, binding.analysis_id, "pane's")?;
            let coordinate = dataset
                .columns
                .iter()
                .find(|column| column.role == ColumnRole::Coordinate);
            for name in new {
                let trace = if !signals.is_wide() {
                    signals
                        .predicates(name, SignalComponent::Display)
                        .map(|predicates| ("y".to_owned(), "x".to_owned(), predicates))
                } else {
                    dataset
                        .columns
                        .iter()
                        .find(|column| column.role == ColumnRole::Signal && column.label == *name)
                        .zip(coordinate)
                        .map(|(signal, coordinate)| {
                            (signal.key.clone(), coordinate.key.clone(), Vec::new())
                        })
                };
                let (signal_key, coordinate_key, row_predicates) =
                    trace.ok_or_else(|| VisualizationError::InvalidValue {
                        field: "trace.signal",
                        message: format!("the pane's analysis has no signal named {name:?}"),
                    })?;
                traces.push((name.clone(), signal_key, coordinate_key, row_predicates));
            }
        }
        let (x_axis_id, y_axis_id) = self.provision_axes(pane_id, &viewer_id, created)?;
        for (label, signal_key, coordinate_key, row_predicates) in traces {
            self.add_trace(
                NewTrace {
                    pane_id,
                    binding: binding.dataset,
                    signal_key,
                    coordinate_key,
                    row_predicates,
                    x_axis_id,
                    y_axis_id,
                    label,
                },
                created,
            )?;
        }
        Ok(())
    }

    /// What making traces for `pane_id` away from the document needs: the
    /// run and analysis the pane reads. `None` for a pane that reads no
    /// run, whose traces are made from its table where it stands.
    #[must_use]
    pub fn plot_preparation(&self, pane_id: PaneId) -> Option<PlotPreparation> {
        let binding = self.pane(pane_id).ok()?.binding?;
        self.datasets
            .iter()
            .find(|dataset| dataset.binding == binding.dataset)?
            .run
            .as_ref()?;
        Some(PlotPreparation {
            pane_id,
            binding: binding.dataset,
            analysis_id: binding.analysis_id,
        })
    }

    /// Whether pane `pane_id` draws `signal`, and if so whether every
    /// trace of it is shown; `None` when it has no trace of it.
    #[must_use]
    pub fn signal_drawn(&self, pane_id: PaneId, signal: &str) -> Option<bool> {
        self.traces.drawn(pane_id, signal)
    }

    /// Take in traces made away from the document for one pane. What they
    /// share is checked here, once; what each names was checked as it was
    /// made. A signal the pane has drawn since is shown, not drawn twice.
    pub(super) fn plot_prepared(
        &mut self,
        prepared: PreparedPlot,
        created: &mut Vec<EntityRef>,
    ) -> Result<(), VisualizationError> {
        let PreparedPlot {
            pane_id,
            binding,
            analysis_id,
            traces,
        } = prepared;
        let pane = self.pane(pane_id)?;
        if pane
            .binding
            .is_none_or(|bound| bound.dataset != binding || bound.analysis_id != analysis_id)
        {
            return Err(VisualizationError::InvalidValue {
                field: "trace.binding",
                message: "the pane reads another analysis than its traces were made for".to_owned(),
            });
        }
        let Some(first) = traces.first() else {
            return Ok(());
        };
        let viewer_id = pane.viewer_id.clone();
        if let Some(policy) = &pane.family_policy {
            apply::validate_family_source(&*self, binding, policy)?;
        }
        // Every trace reads the same columns of the same run's analysis by
        // the same predicates but for the signal's name: checking the first
        // checks them all.
        validate_key("trace.signal-key", &first.signal_key)?;
        validate_key("trace.coordinate-key", &first.coordinate_key)?;
        let dataset = self.dataset_for_binding(binding)?;
        if dataset.run.is_none()
            || !trace_columns_are_drawable(dataset, &first.signal_key, &first.coordinate_key)?
        {
            return Err(VisualizationError::InvalidValue {
                field: "trace.source-columns",
                message: "invalid signal or coordinate column role".to_owned(),
            });
        }
        validate_trace_row_predicates(dataset, &first.row_predicates, &self.row_index)?;
        let (x_axis_id, y_axis_id) = self.provision_axes(pane_id, &viewer_id, created)?;
        created.reserve(traces.len());
        for mut trace in traces {
            if self.traces.drawn(pane_id, &trace.label).is_some() {
                for index in self.traces.reading(pane_id, &trace.label) {
                    if !self.traces[index].visible {
                        self.traces.update_at(index, |held| held.visible = true);
                    }
                }
                continue;
            }
            trace.id = TraceId::allocate(self.allocate_serial()?)?;
            trace.x_axis_id = x_axis_id;
            trace.y_axis_id = y_axis_id;
            created.push(EntityRef::Trace(trace.id));
            self.traces.push_checked(trace);
        }
        Ok(())
    }

    /// Read `next`, a newer run, wherever `analyses` names an analysis of
    /// `next` that answers to one this document reads of another run: each
    /// pane onto that analysis and each trace onto its signal of the same
    /// name, a trace whose signal `next` lacks kept and marked missing. A pane
    /// whose analysis is not named stays on the run it reads, and the
    /// document holds `next` even when it solves none of the analyses the
    /// panes draw, so a pane can be made over each of its analyses. `next` may be the run the document
    /// reads already, grown since (it kept running, or finished): it is read
    /// again in place, with the signals it has now, and the panes still on
    /// an older run move onto the analyses it has solved since.
    pub(super) fn follow_run(
        &mut self,
        next: SourceDataset,
        analyses: &[FollowedAnalysis],
    ) -> Result<(), VisualizationError> {
        let next_binding = next.binding();
        let solved: HashSet<AnalysisInstanceId> = next
            .run
            .as_ref()
            .ok_or_else(|| VisualizationError::InvalidValue {
                field: "visualization-document.datasets",
                message: "a view follows a run reference".to_owned(),
            })?
            .analyses()
            .iter()
            .map(RunSourceAnalysis::id)
            .collect();
        let answers: HashMap<PaneDataBinding, AnalysisInstanceId> = analyses
            .iter()
            .map(|answer| (answer.read, answer.next))
            .collect();
        if answers.values().any(|next| !solved.contains(next)) {
            return Err(VisualizationError::InvalidValue {
                field: "visualization-document.datasets",
                message: "a pane is moved onto an analysis its new run did not solve".to_owned(),
            });
        }
        let mut next = Some(next);
        if let Some(held) = self.datasets.iter().position(|dataset| {
            dataset.binding.dataset_id == next_binding.dataset_id && dataset.binding != next_binding
        }) && let Some(grown) = next.take()
        {
            grown.validate()?;
            if self.datasets[held].run.is_none() {
                return Err(VisualizationError::InvalidValue {
                    field: "visualization-document.datasets",
                    message: "a view follows a run reference".to_owned(),
                });
            }
            let grown_from = self.datasets[held].binding;
            self.datasets.edit()[held] = grown;
            self.rebind_consumers(
                grown_from,
                next_binding,
                |analysis| analysis,
                "grown",
                apply::RebindMode::Follow,
            )?;
        }
        let mut previous: Vec<DatasetBinding> = answers
            .keys()
            .map(|read| read.dataset)
            .filter(|dataset| dataset.dataset_id != next_binding.dataset_id)
            .collect();
        previous.sort_by_key(|binding| binding.dataset_id.as_uuid());
        previous.dedup();
        if let Some(next) = next {
            if !self
                .datasets
                .iter()
                .any(|dataset| dataset.binding.dataset_id == next_binding.dataset_id)
            {
                // Held even when no pane moves onto it: a run set that gained
                // an axis solves every point as a new analysis, and the panes
                // made over its analyses read it.
                self.attach_dataset(next)?;
            } else if !previous.is_empty() {
                self.merge_dataset_projection(next)?;
            }
        }
        for previous in previous {
            self.rebind_consumers(
                previous,
                next_binding,
                |analysis| {
                    let read = PaneDataBinding {
                        analysis_id: analysis?,
                        dataset: previous,
                    };
                    answers.get(&read).copied()
                },
                "new",
                apply::RebindMode::Follow,
            )?;
            if !self.reads_dataset(previous) {
                self.drop_unreferenced_dataset(previous);
            }
        }
        Ok(())
    }

    /// Whether a pane, a trace or an expression still reads `binding`.
    fn reads_dataset(&self, binding: DatasetBinding) -> bool {
        self.panes
            .iter()
            .any(|pane| pane.binding.is_some_and(|bound| bound.dataset == binding))
            || self.traces.iter().any(|trace| trace.binding == binding)
            || self
                .expression_traces
                .iter()
                .any(|expression| expression.datasets.contains(&binding))
    }
}

/// What making the traces of one pane that reads a run needs, held apart
/// from the document so they can be made away from it.
#[derive(Debug, Clone)]
pub struct PlotPreparation {
    pane_id: PaneId,
    binding: DatasetBinding,
    analysis_id: AnalysisInstanceId,
}

/// Traces made away from a document for one pane, each one's signal
/// checked as it was made, for [`DocumentEdit::PlotPrepared`] to take in.
#[derive(Debug, Clone, PartialEq)]
pub struct PreparedPlot {
    pane_id: PaneId,
    binding: DatasetBinding,
    analysis_id: AnalysisInstanceId,
    traces: Vec<Trace>,
}

impl PreparedPlot {
    /// The pane the traces were made for.
    #[must_use]
    pub const fn pane_id(&self) -> PaneId {
        self.pane_id
    }

    /// How many traces were made.
    #[must_use]
    pub fn len(&self) -> usize {
        self.traces.len()
    }

    /// Whether none was.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.traces.is_empty()
    }
}

impl PlotPreparation {
    /// Make a shown trace for each of `names`, reading the run as the pane
    /// reads it. It reads nothing of the document, so it runs anywhere.
    pub fn prepare(self, names: Vec<String>) -> Result<PreparedPlot, VisualizationError> {
        let analysis = self.analysis_id.to_string();
        let signal_key: Arc<str> = Arc::from("y");
        let coordinate_key: Arc<str> = Arc::from("x");
        // Stand-ins: the document gives each trace its identity and its
        // pane's axes as it takes them in.
        let trace_id = TraceId::allocate(1)?;
        let axis_id = AxisId::allocate(1)?;
        let mut traces = Vec::with_capacity(names.len());
        for name in names {
            validate_label("trace.signal", &name)?;
            run_source::validate_signal_name(&name)?;
            let row_predicates =
                run_source::run_signal_predicates_of(&analysis, &name, SignalComponent::Display);
            traces.push(Trace {
                id: trace_id,
                pane_id: self.pane_id,
                binding: self.binding,
                signal_key: Arc::clone(&signal_key),
                coordinate_key: Arc::clone(&coordinate_key),
                row_predicates: row_predicates.into(),
                x_axis_id: axis_id,
                y_axis_id: axis_id,
                label: name,
                visible: true,
                color: None,
                lane: TraceLane::default(),
                style: TraceStyle::default(),
                missing: false,
            });
        }
        Ok(PreparedPlot {
            pane_id: self.pane_id,
            binding: self.binding,
            analysis_id: self.analysis_id,
            traces,
        })
    }
}
