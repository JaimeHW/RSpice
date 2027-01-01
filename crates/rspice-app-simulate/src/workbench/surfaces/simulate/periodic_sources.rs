//! The circuit of the open test as the forms that read it see it: its
//! periodic sources, which a periodic steady state tones on and an envelope
//! modulates, and the two ports a transfer function may measure.
//!
//! Listing them netlists the design, expands its includes and builds its
//! circuit, so it is done once for each change of the design, away from the
//! frame, and only for an analysis that reads them. Until it is done a form
//! shows the last list and says that the design is being read; what checks
//! or writes an analysis waits for the list of the design as it stands.

use std::sync::{Arc, OnceLock};

use rspice_app_runs::simulation::controller::prepared_run::InspectedDesignDeck;

use super::*;

/// What a form reads of the circuit: the sources it lists, or why it lists
/// none.
pub(crate) struct EnvelopeSourceCatalog {
    /// What the list was read from ([`design_key`]).
    pub(super) source_digest: ContentDigest,
    pub(super) names: Vec<String>,
    pub(super) netlist_source: Option<String>,
    pub(super) diagnostic: Option<String>,
    /// The same list as the plan's prerequisites are checked by, with the
    /// circuit it was read from.
    pub(super) context: OnceLock<AnalysisDependencyRepairContext>,
    /// What the transfer-function form's "Infer from deck" fills in, or why
    /// the design offers it nothing.
    pub(super) tf_inference: Result<TfRunConfig, String>,
}

impl std::fmt::Debug for EnvelopeSourceCatalog {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("EnvelopeSourceCatalog")
            .field("names", &self.names)
            .field("diagnostic", &self.diagnostic)
            .finish_non_exhaustive()
    }
}

impl EnvelopeSourceCatalog {
    /// The list of `deck`, whose reading `key` names.
    fn read(key: ContentDigest, deck: Result<InspectedDesignDeck, String>) -> Self {
        let source = deck.and_then(|deck| deck.build().map_err(|error| error.to_string()));
        let circuit = source.and_then(|source| {
            let circuit =
                rspice_core::Netlist::parse(&source).map_err(|error| error.to_string())?;
            Ok((source, circuit))
        });
        let (source, circuit) = match circuit {
            Ok(read) => read,
            Err(reason) => return Self::refused(key, reason),
        };
        let tf_inference = infer_tf_run_config(&circuit);
        let listed = AnalysisDependencyRepairContext::of_circuit(circuit);
        let names = listed
            .as_ref()
            .ok()
            .and_then(|context| context.periodic_sources().ok())
            .map(<[String]>::to_vec)
            .unwrap_or_default();
        Self {
            source_digest: key,
            names,
            netlist_source: listed.is_ok().then_some(source),
            diagnostic: listed.as_ref().err().cloned(),
            context: listed.map(OnceLock::from).unwrap_or_default(),
            tf_inference,
        }
    }

    /// No list, for `reason`.
    fn refused(key: ContentDigest, reason: String) -> Self {
        Self {
            source_digest: key,
            names: Vec::new(),
            netlist_source: None,
            diagnostic: Some(reason.clone()),
            context: OnceLock::new(),
            tf_inference: Err(reason),
        }
    }

    /// What stands in for the list where none is read, or not yet.
    pub(super) fn unread() -> Self {
        Self {
            source_digest: ContentDigest::from_bytes([0; 32]),
            names: Vec::new(),
            netlist_source: None,
            diagnostic: None,
            context: OnceLock::from(AnalysisDependencyRepairContext::periodic_sources_being_read()),
            tf_inference: Err(String::new()),
        }
    }

    /// Whether this is the list of a design, not what stands in for it.
    pub(super) fn is_read(&self) -> bool {
        self.source_digest != ContentDigest::from_bytes([0; 32])
    }

    pub(super) fn dependency_repair_context(&self) -> AnalysisDependencyRepairContext {
        self.context
            .get_or_init(|| {
                if let Some(diagnostic) = &self.diagnostic {
                    return AnalysisDependencyRepairContext::periodic_sources_unavailable(format!(
                        "the netlist's periodic sources could not be listed: {diagnostic}"
                    ));
                }
                let Some(source) = &self.netlist_source else {
                    return AnalysisDependencyRepairContext::periodic_sources_unavailable(
                        "the netlist is not available, so its periodic sources cannot be listed",
                    );
                };
                AnalysisDependencyRepairContext::exact_periodic_sources(source.clone())
                    .unwrap_or_else(AnalysisDependencyRepairContext::periodic_sources_unavailable)
            })
            .clone()
    }

    pub(super) fn selection_error(&self, requested: &[String]) -> Option<String> {
        if requested.is_empty() {
            return None;
        }
        if let Some(diagnostic) = &self.diagnostic {
            return Some(format!(
                "The circuit modulation-source catalog is unavailable: {diagnostic}"
            ));
        }
        let missing = requested
            .iter()
            .filter(|requested| {
                !self
                    .names
                    .iter()
                    .any(|available| available.eq_ignore_ascii_case(requested))
            })
            .cloned()
            .collect::<Vec<_>>();
        (!missing.is_empty()).then(|| {
            format!(
                "Unknown or DC-only circuit modulation source{}: {}",
                if missing.len() == 1 { "" } else { "s" },
                missing.join(", ")
            )
        })
    }

    #[cfg(test)]
    pub(super) fn exact_periodic_selection_error(&self, requested: &[String]) -> Option<String> {
        if let Some(error) = self.selection_error(requested) {
            return Some(error.replace("modulation source", "periodic tone source"));
        }
        if let Some(diagnostic) = &self.diagnostic {
            return Some(format!(
                "The circuit periodic-source catalog is unavailable: {diagnostic}"
            ));
        }
        let omitted = self
            .names
            .iter()
            .filter(|available| {
                !requested
                    .iter()
                    .any(|requested| available.eq_ignore_ascii_case(requested))
            })
            .cloned()
            .collect::<Vec<_>>();
        (!omitted.is_empty()).then(|| {
            format!(
                "PSS Tones must include every elaborated periodic source; omitted: {}",
                omitted.join(", ")
            )
        })
    }
}

/// The list as a frame shows it.
pub(super) struct ShownSources {
    pub(super) sources: Arc<EnvelopeSourceCatalog>,
    /// The design moved on from the list, or nothing has listed it yet, and
    /// it is being read.
    pub(super) reading: bool,
}

/// The list last read for the open test, and the reading of the next one.
#[derive(Debug)]
pub struct PeriodicSources {
    listed: Option<(Option<SimulationPlanId>, Arc<EnvelopeSourceCatalog>)>,
    #[cfg(not(target_arch = "wasm32"))]
    reading: Option<Reading>,
    /// Read the design in the frame that asks for it. A page has no threads
    /// in a browser; a test that draws one frame has none to wait for.
    pub inline: bool,
}

impl Default for PeriodicSources {
    fn default() -> Self {
        Self {
            listed: None,
            #[cfg(not(target_arch = "wasm32"))]
            reading: None,
            inline: cfg!(any(test, feature = "test-support", target_arch = "wasm32")),
        }
    }
}

/// A copy of the page's state keeps the list and reads the next one itself.
impl Clone for PeriodicSources {
    fn clone(&self) -> Self {
        Self {
            listed: self.listed.clone(),
            #[cfg(not(target_arch = "wasm32"))]
            reading: None,
            inline: self.inline,
        }
    }
}

impl PeriodicSources {
    /// Forget the list and the reading of the next one: their project is gone.
    pub(crate) fn forget(&mut self) {
        *self = Self {
            inline: self.inline,
            ..Self::default()
        };
    }

    /// The list for a form of `model`'s open test to show: of the design as
    /// it stands or, while that is read away from the frame, the last one of
    /// the same test. `ctx` draws again once it is read.
    pub(super) fn shown(&mut self, ctx: &egui::Context, model: &Model) -> ShownSources {
        let key = design_key(model);
        if let Some(sources) = self.held(key) {
            return ShownSources {
                sources,
                reading: false,
            };
        }
        let ctx = ctx.clone();
        self.read(key, model, move || ctx.request_repaint());
        let current = self.held(key);
        let reading = current.is_none();
        let test = open_test(model);
        let sources = current
            .or_else(|| {
                let (of, last) = self.listed.as_ref()?;
                (*of == test).then(|| Arc::clone(last))
            })
            .unwrap_or_else(|| Arc::new(EnvelopeSourceCatalog::unread()));
        ShownSources { sources, reading }
    }

    /// Read `model`'s design ahead of an answer that will be waited for,
    /// where that is done away from the frame.
    pub(super) fn prepare(&mut self, ctx: &egui::Context, model: &Model) {
        if !self.inline {
            self.shown(ctx, model);
        }
    }

    /// The list of `model`'s design as it stands, waited for where it is
    /// still being read: what checks or writes an analysis reads this one.
    pub(super) fn settled(&mut self, model: &Model) -> Arc<EnvelopeSourceCatalog> {
        let key = design_key(model);
        if let Some(current) = self.held(key) {
            return current;
        }
        self.read(key, model, || {});
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(reading) = self.reading.take() {
            self.listed = Some((reading.test, Arc::new(reading.wait())));
        }
        match &self.listed {
            Some((_, listed)) => Arc::clone(listed),
            None => Arc::new(EnvelopeSourceCatalog::unread()),
        }
    }

    /// The list read from `key`, if it is read. Where the last one is not,
    /// a reading that has ended since is taken in.
    fn held(&mut self, key: ContentDigest) -> Option<Arc<EnvelopeSourceCatalog>> {
        let last = |listed: &Option<(_, Arc<EnvelopeSourceCatalog>)>| {
            listed
                .as_ref()
                .filter(|(_, listed)| listed.source_digest == key)
                .map(|(_, listed)| Arc::clone(listed))
        };
        #[cfg(not(target_arch = "wasm32"))]
        if last(&self.listed).is_none()
            && let Some((test, read)) = self
                .reading
                .as_ref()
                .and_then(|reading| Some((reading.test, reading.take()?)))
        {
            self.reading = None;
            self.listed = Some((test, Arc::new(read)));
        }
        last(&self.listed)
    }

    /// Read `model`'s design, whose key is `key`, unless it is being read.
    fn read(&mut self, key: ContentDigest, model: &Model, wake: impl FnOnce() + Send + 'static) {
        #[cfg(not(target_arch = "wasm32"))]
        if self
            .reading
            .as_ref()
            .is_some_and(|reading| reading.key == key)
        {
            return;
        }
        let test = open_test(model);
        let deck = InspectedDesignDeck::of(model).map_err(|error| error.to_string());
        #[cfg(not(target_arch = "wasm32"))]
        if !self.inline {
            self.reading = Some(Reading::start(key, test, deck, wake));
            return;
        }
        drop(wake);
        self.listed = Some((test, Arc::new(EnvelopeSourceCatalog::read(key, deck))));
    }
}

/// A design being read on the threads kept for what a view starts.
/// Dropping it ends the reading at its next step.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
struct Reading {
    key: ContentDigest,
    test: Option<SimulationPlanId>,
    answer: std::sync::mpsc::Receiver<EnvelopeSourceCatalog>,
    /// Held while the answer is wanted.
    _wanted: Arc<()>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Reading {
    fn start(
        key: ContentDigest,
        test: Option<SimulationPlanId>,
        deck: Result<InspectedDesignDeck, String>,
        wake: impl FnOnce() + Send + 'static,
    ) -> Self {
        let (answered, answer) = std::sync::mpsc::channel();
        let wanted = Arc::new(());
        let still_wanted = Arc::downgrade(&wanted);
        rspice_simulation::runner::spawn_for_view(
            "Listing the circuit's sources",
            move || {
                (still_wanted.strong_count() > 0).then(|| EnvelopeSourceCatalog::read(key, deck))
            },
            move |read| {
                let read = read
                    .unwrap_or_else(|stopped| Some(EnvelopeSourceCatalog::refused(key, stopped)));
                // Nobody takes the answer of a reading let go.
                if let Some(read) = read
                    && answered.send(read).is_ok()
                {
                    wake();
                }
            },
        );
        Self {
            key,
            test,
            answer,
            _wanted: wanted,
        }
    }

    /// The list, once it is read. A reading that stopped without one says
    /// so.
    fn take(&self) -> Option<EnvelopeSourceCatalog> {
        use std::sync::mpsc::TryRecvError;
        match self.answer.try_recv() {
            Ok(read) => Some(read),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(self.stopped()),
        }
    }

    /// Wait for the list.
    fn wait(self) -> EnvelopeSourceCatalog {
        self.answer.recv().unwrap_or_else(|_| self.stopped())
    }

    fn stopped(&self) -> EnvelopeSourceCatalog {
        EnvelopeSourceCatalog::refused(self.key, "the design could not be read".to_owned())
    }
}

fn open_test(model: &Model) -> Option<SimulationPlanId> {
    model
        .sim_setup
        .analysis_plan
        .as_ref()
        .map(crate::simulation::plan::SimulationPlan::id)
}

/// Whether the form of the analysis `id` states something the circuit's
/// sources decide: it names them, or it reads a periodic steady state, which
/// must name them all.
pub(super) fn reads_sources(
    plan: &crate::simulation::plan::SimulationPlan,
    id: AnalysisInstanceId,
) -> bool {
    let Some(instance) = plan.instance(id) else {
        return false;
    };
    matches!(
        instance.kind(),
        AnalysisKind::Pss | AnalysisKind::Envelope | AnalysisKind::TransferFunction
    ) || plan
        .required_prerequisite_roles(id)
        .contains(&AnalysisKind::Pss)
        || instance
            .draft()
            .periodic_carrier_kinds()
            .contains(&AnalysisKind::Pss)
        || instance
            .dependencies()
            .iter()
            .any(|dependency| dependency.prerequisite() == AnalysisKind::Pss)
}

/// What the circuit is read from: equal keys, equal circuits. The design and
/// its libraries, the test's variables, stimuli, options, temperature and
/// model files, and none of its analyses, so an edit of an analysis reads
/// nothing again.
pub(super) fn design_key(model: &Model) -> ContentDigest {
    let setup = &model.sim_setup;
    let payload = open_test(model).and_then(|test| model.workspace.content.plan_data(test));
    let design = (
        model.design_execution_epoch,
        model.workspace.content.project.revision().get(),
        model.plan_root_reference().key(),
        setup.design(),
        model.workspace.content.active_view.key(),
        model.schematic.editor_ref().design.content_stamp(),
        model.library_manager.content_stamp(),
        model.model_library_manager.design_inspection_catalog_key(),
        model.include_search_chain(),
    );
    let test = (
        setup.active_plan_name(),
        &setup.shared_variables,
        payload.map(|payload| (&payload.design_variables, &payload.stimulus_choices)),
        setup.options_block(),
        &setup.options.initial_conditions,
        &setup.options.nodesets,
        setup.reference_pvt,
        setup.plan_states_temperature(),
        &setup.model_file_choices,
        model.nominal_sections(),
        model.sections_named(),
    );
    rspice_vocabulary::canonical::content_digest(
        "rspice.simulate.periodic-sources/v1",
        format!("{design:?}\0{test:?}").as_bytes(),
    )
}

#[cfg(test)]
mod tests;
