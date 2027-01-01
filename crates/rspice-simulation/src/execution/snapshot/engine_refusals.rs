//! What the engine refuses about the decks a run dispatches, decided by
//! building them.
//!
//! A structural refusal stated before a run has to be the refusal the engine
//! makes, and nothing the engine accepts may be refused. A second reading of
//! the drawing cannot promise either: it refused coupling capacitors the engine
//! solves and missed loops the engine cannot. So decks the tasks dispatch are
//! parsed and built the way the runner builds them, and the built circuit — or
//! the build's own error — says what the engine will refuse. Nothing is solved.
//!
//! A run of many trials or swept values has a deck for each, which differ by
//! those values alone. Building every one of them here would hold the first
//! result back until the whole run had been built once, so each analysis is
//! built at its nominal point for each choice of model sections, and at the
//! coldest and hottest temperature it runs there. What the engine refuses of
//! another value alone it refuses as that point's task builds its circuit to
//! solve it, and the task's failure names the point.

use std::collections::{HashMap, HashSet};

use rspice_core::circuit::{ConverterInsertion, DcBranchVoltageLoop};
use rspice_core::engine::{ModelBinCoverageGap, MultiToneSources};
use rspice_core::netlist::{ElementKind, Netlist};
use rspice_simulation_contract::config::OpNodeInitialization;

use super::each_deck::each_deck;
use super::*;

/// One refusal the engine makes about a dispatched deck.
#[derive(Debug, Clone, PartialEq)]
pub enum EngineRefusalKind {
    /// Nodes an independent source forces a net current into, with no DC path
    /// to ground and no controlled current to balance it
    /// (`CircuitData::fatal_no_dc_path_nodes`). The shared DC-bias boundary
    /// refuses them before solving unless the deck sets `.OPTIONS RSHUNT`.
    /// Unforced capacitive islands are solved and are not listed.
    NoDcPath { nodes: Vec<String> },
    /// A loop of fixed DC branch voltages: independent voltage sources and
    /// DC-shorted inductors.
    BranchVoltageLoop(DcBranchVoltageLoop),
    /// A MOS instance no bin card of its family covers at this deck's
    /// geometry and temperature. Boxed: the gap carries the nearest card's
    /// whole geometry, several times the size of every other refusal.
    UncoveredModelBin(Box<ModelBinCoverageGap>),
    /// A Verilog-AMS connect-rule refusal (clause 7), in the engine's words:
    /// a mixed-discipline boundary the selected rules cannot bridge, or no
    /// single block to select. Apart from [`Self::Build`] because its remedy
    /// is the run's `.OPTIONS CONNECTRULES` as well as the design.
    ConnectRules {
        message: String,
        /// The instance whose port the boundary is. `None` for a refusal
        /// about the rules themselves, which no instance owns.
        instance: Option<String>,
    },
    /// A multi-tone sine with a tone a harmonic-balance or quasi-periodic
    /// steady-state analysis does not keep, which the engine refuses before
    /// it solves, in its words.
    OffBasisTone {
        message: String,
        /// The deck instance of the source.
        source: String,
        /// Whether the refusing analysis is the quasi-periodic steady state
        /// rather than harmonic balance.
        quasi_periodic: bool,
    },
    /// The settings of a harmonic-balance analysis its deck cannot be solved
    /// on.
    HarmonicBalance {
        message: String,
        /// What to change, when the message does not say it.
        remedy: Option<&'static str>,
    },
    /// An S-parameter block the engine cannot build from its Touchstone file,
    /// in the engine's words, such as a file with another number of ports
    /// than the block has nodes for.
    NPort {
        message: String,
        /// The deck instance of the block.
        instance: String,
    },
    /// A deck the build refuses for the values its point sets: the design
    /// builds without them.
    PointValues {
        /// The row and the value it cannot run, with the engine's reason.
        message: String,
        /// The row of the run set, where one alone sets the point's values.
        dimension_id: Option<String>,
    },
    /// Any other refusal the build raised, in the engine's words.
    Build {
        message: String,
        /// The deck instance the engine named, when it named one.
        instance: Option<String>,
    },
}

/// One task that dispatches a refused deck.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefusedTask {
    /// The authored analysis the task runs.
    pub analysis: AnalysisInstanceId,
    /// The task as the run labels it, which names the point it solves when it
    /// solves one.
    pub label: String,
}

/// One refusal, with every task it refuses.
#[derive(Debug, Clone, PartialEq)]
pub struct EngineRefusal {
    pub kind: EngineRefusalKind,
    /// In dispatch order, each once.
    pub tasks: Vec<RefusedTask>,
}

/// The converters a built deck inserts on its mixed boundaries, with every
/// task whose deck inserts the same ones.
#[derive(Debug, Clone, PartialEq)]
pub struct DeckConverters {
    /// In the order the build inserted them
    /// (`CircuitData::converter_insertions`).
    pub converters: Vec<ConverterInsertion>,
    /// In dispatch order, each once.
    pub tasks: Vec<RefusedTask>,
}

/// What building a run's decks says: what the engine refuses, and the
/// converters the decks it built insert.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EngineCheck {
    /// Each refusal once, with every task it refuses.
    pub refusals: Vec<EngineRefusal>,
    /// Each distinct set of converters once, in dispatch order. A deck with
    /// no mixed boundary, or one the engine refused, adds none.
    pub converters: Vec<DeckConverters>,
}

/// The tasks of one analysis that differ by the values of their points, by
/// what sets them apart from the others: the analysis and what it runs as,
/// the cards only its decks carry, and the model sections the point reads.
type AlikeKey<'a> = (
    AnalysisInstanceId,
    std::mem::Discriminant<AnalysisSpec>,
    &'a [String],
    Option<&'a ModelSections>,
);

/// Of the tasks of one [`AlikeKey`], those whose decks are built before the
/// run, by their places in dispatch order.
struct AlikeTasks {
    /// The nominal point, or the first where none is.
    nominal: (bool, usize),
    coldest: (f64, usize),
    hottest: (f64, usize),
}

/// The places in `dispatched` of the tasks whose decks are built before the
/// run starts.
fn built_before_the_run(dispatched: &[(&PreparedTask, DispatchedDeck<'_>)]) -> HashSet<usize> {
    let mut alike: HashMap<AlikeKey<'_>, AlikeTasks> = HashMap::new();
    for (place, (task, deck)) in dispatched.iter().enumerate() {
        let point = task.pvt_point.as_ref();
        let nominal = point.is_none_or(|point| point.is_nominal() && point.trial().is_none());
        let celsius = deck
            .temperature
            .celsius()
            .or_else(|| point.map(|point| point.temperature_celsius()))
            .unwrap_or_default();
        let key = (
            task.authored_instance_id,
            std::mem::discriminant(&task.task.spec),
            task.bound_observation_cards.as_slice(),
            point.map(|point| point.sections_by_file()),
        );
        let tasks = alike.entry(key).or_insert(AlikeTasks {
            nominal: (nominal, place),
            coldest: (celsius, place),
            hottest: (celsius, place),
        });
        if nominal && !tasks.nominal.0 {
            tasks.nominal = (nominal, place);
        }
        if celsius < tasks.coldest.0 {
            tasks.coldest = (celsius, place);
        }
        if celsius > tasks.hottest.0 {
            tasks.hottest = (celsius, place);
        }
    }
    alike
        .into_values()
        .flat_map(|tasks| [tasks.nominal.1, tasks.coldest.1, tasks.hottest.1])
        .collect()
}

/// How far a pass over a run's decks has got.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DeckBuildProgress {
    /// Distinct decks built so far.
    pub built: usize,
    /// Distinct decks the pass builds.
    pub total: usize,
}

/// The temperature the runner applies to a task's deck.
#[derive(Clone, Copy, PartialEq)]
enum RunTemperature {
    /// The deck's own `.TEMP`.
    Deck,
    /// A Run Set point's temperature, set on the parsed deck, of an analysis
    /// whose deck already states it or that takes it from its operating
    /// point.
    Point(f64),
    /// A temperature the runner writes into the source before parsing it
    /// (`runner::spliced_run_temperature`), so parameter evaluation and
    /// `.if` selection see it, and sets on the parsed deck.
    Spliced(f64),
}

impl RunTemperature {
    fn key(self) -> (u8, u64) {
        match self {
            Self::Deck => (0, 0),
            Self::Point(celsius) => (1, celsius.to_bits()),
            Self::Spliced(celsius) => (2, celsius.to_bits()),
        }
    }

    fn celsius(self) -> Option<f64> {
        match self {
            Self::Deck => None,
            Self::Point(celsius) | Self::Spliced(celsius) => Some(celsius),
        }
    }
}

/// What building one deck said.
enum DeckVerdict {
    Built {
        fatal_no_dc_path_nodes: Vec<String>,
        loops: Vec<DcBranchVoltageLoop>,
        converters: Vec<ConverterInsertion>,
        multi_tones: MultiToneSources,
        /// What a harmonic balance solves for at each frequency. `None` when
        /// the count is refused, which the run says.
        harmonic_balance_unknowns: Option<usize>,
        /// The limits the run solves under.
        limits: Box<rspice_core::ResourceLimits>,
    },
    Refused(Vec<EngineRefusalKind>),
}

/// The pass over a run's decks was stopped.
struct Stopped;

/// What makes two dispatched decks one build: the source, and the
/// temperature it is built at ([`RunTemperature::key`]).
type DeckKey<'a> = (rspice_results::deck_text::DeckKey<'a>, (u8, u64));

/// The deck a task dispatches, and the temperature the runner applies to it.
#[derive(Clone, Copy)]
struct DispatchedDeck<'a> {
    source: &'a TaskDeck,
    temperature: RunTemperature,
}

impl<'a> DispatchedDeck<'a> {
    fn key(self) -> DeckKey<'a> {
        (self.source.key(), self.temperature.key())
    }
}

impl PreparedRunSnapshot {
    /// Every refusal the engine makes when it builds the decks this run is
    /// checked by before it starts, each with the tasks it refuses.
    ///
    /// One build per distinct deck and temperature. A refusal that holds at
    /// several of the points built is reported once, listing every task of
    /// them it refuses.
    pub fn engine_refusals(
        &self,
        abort: &dyn rspice_core::abort_signal::AbortSignal,
    ) -> Vec<EngineRefusal> {
        self.engine_check_reporting(abort, &|_| {}).refusals
    }

    /// [`Self::engine_refusals`], and the converters the decks the engine
    /// built insert, telling `progress` how many distinct decks it builds and
    /// each time it has built one. Empty when `abort` stopped it.
    pub fn engine_check_reporting(
        &self,
        abort: &dyn rspice_core::abort_signal::AbortSignal,
        progress: &dyn Fn(DeckBuildProgress),
    ) -> EngineCheck {
        let mut check = EngineCheck::default();

        // Every deck every task dispatches, in dispatch order. A recorded FFT
        // transforms its producer's waveform and builds no circuit of its own.
        // A corner run or temperature step whose points were expanded is not
        // dispatched either: its turn assembles the results of its points,
        // which are the solves (`PointFamilyRegistry::declares`).
        let declarations: HashSet<AnalysisInstanceId> = self
            .tasks
            .iter()
            .filter(|task| task.declared_point.is_some())
            .map(|task| task.authored_instance_id)
            .collect();
        let dispatched: Vec<(&PreparedTask, DispatchedDeck<'_>)> = self
            .tasks
            .iter()
            .filter(|task| {
                !matches!(task.task.spec, AnalysisSpec::Fft { .. })
                    && !declarations.contains(&task.instance_id)
            })
            .map(|task| (task, self.dispatched_deck(task)))
            .collect();
        // Each distinct deck built here once, in dispatch order, with the
        // Verilog-A its first task's runner installs, so the pass can say how
        // many it builds before it builds the first.
        let before = built_before_the_run(&dispatched);
        let mut known = HashSet::new();
        let decks: Vec<(
            DispatchedDeck<'_>,
            &crate::veriloga::PreparedVerilogARuntimeSet,
        )> = dispatched
            .iter()
            .enumerate()
            .filter(|(place, (_, deck))| before.contains(place) && known.insert(deck.key()))
            .map(|(_, (task, deck))| {
                let runtimes = task
                    .veriloga_runtimes
                    .as_ref()
                    .unwrap_or(&self.project_veriloga_runtimes);
                (*deck, runtimes)
            })
            .collect();
        let total = decks.len();
        let mut built = 0;
        progress(DeckBuildProgress { built, total });
        let longest = decks
            .iter()
            .map(|(deck, _)| deck.source.shared())
            .max_by_key(|source| source.len());
        let at_once = crate::execution::run_memory::decks_at_once(
            self.task_memory_bytes,
            longest.map_or("", |source| source),
            self.execution_limits,
        );

        let mut verdicts: HashMap<DeckKey<'_>, Option<DeckVerdict>> = HashMap::new();
        // The data files the run's code models read, registered as its runner
        // registers them, for every build.
        let data_files = self.data_files.hold(self.execution_limits);
        // The decks naming the same Verilog-A are built together, with that
        // installed as their tasks' runners install it and held while they
        // build, so the pass holds one deck's sources at a time.
        for alike in decks.chunk_by(|(_, one), (_, next)| one == next) {
            let runtimes = alike[0].1.install();
            let installed = match (&data_files, &runtimes) {
                (Ok(_), Ok(_)) => Ok(()),
                (Err(error), _) => Err(format!(
                    "Could not install the code-model data files kept with the run: {error}"
                )),
                (_, Err(error)) => Err(format!(
                    "Could not install prepared project Verilog-A runtimes: {error}"
                )),
            };
            let verdict = |deck: DispatchedDeck<'_>| {
                let verdict = match &installed {
                    Ok(()) => self.build_verdict(&deck.source.text(), deck.temperature, abort),
                    Err(message) => Some(DeckVerdict::Refused(vec![EngineRefusalKind::Build {
                        message: message.clone(),
                        instance: None,
                    }])),
                };
                if abort.is_aborted() {
                    return Err(Stopped);
                }
                Ok(verdict)
            };
            let sources = alike.iter().map(|(deck, _)| *deck).collect();
            let Ok(given) = each_deck(sources, at_once, abort, verdict, |_| {
                built += 1;
                progress(DeckBuildProgress { built, total });
            }) else {
                return EngineCheck::default();
            };
            verdicts.extend(alike.iter().map(|(deck, _)| deck.key()).zip(given));
        }

        // Whether the run's own deck, which holds none of the points' values,
        // builds at each temperature asked of it.
        let mut designs: HashMap<(u8, u64), bool> = HashMap::new();
        for (task, deck) in dispatched {
            let Some(Some(verdict)) = verdicts.get(&deck.key()) else {
                continue;
            };
            let refused = refused_task(task);
            for kind in task_refusals(task, verdict) {
                let kind = match (kind, self.values_of(task)) {
                    (EngineRefusalKind::Build { message, instance }, Some(point)) => {
                        let design = DispatchedDeck {
                            source: &self.executable_netlist,
                            temperature: deck.temperature,
                        };
                        let builds =
                            *designs.entry(deck.temperature.key()).or_insert_with(
                                || match verdicts.get(&design.key()) {
                                    Some(verdict) => {
                                        matches!(verdict, Some(DeckVerdict::Built { .. }))
                                    }
                                    None => {
                                        data_files.is_ok()
                                            && self.design_builds(task, design, abort)
                                    }
                                },
                            );
                        if builds {
                            let (message, dimension_id) = self.value_rows.refusal(point, &message);
                            EngineRefusalKind::PointValues {
                                message,
                                dimension_id,
                            }
                        } else {
                            EngineRefusalKind::Build { message, instance }
                        }
                    }
                    (kind, _) => kind,
                };
                record(&mut check.refusals, kind, &refused);
            }
            if let DeckVerdict::Built { converters, .. } = verdict
                && !converters.is_empty()
            {
                record_converters(&mut check.converters, converters, &refused);
            }
        }
        check
    }

    /// The point whose values a row of the run set wrote into `task`'s deck,
    /// where one did. A trial's values are drawn, not written in a row.
    fn values_of<'a>(
        &self,
        task: &'a PreparedTask,
    ) -> Option<&'a rspice_results::provenance::AnalysisResultPvtPoint> {
        task.pvt_point
            .as_ref()
            .filter(|point| !self.value_rows.0.is_empty() && point.trial().is_none())
    }

    /// Whether the run's own `deck` builds, with the Verilog-A `task`'s
    /// runner installs.
    fn design_builds(
        &self,
        task: &PreparedTask,
        deck: DispatchedDeck<'_>,
        abort: &dyn rspice_core::abort_signal::AbortSignal,
    ) -> bool {
        let runtimes = task
            .veriloga_runtimes
            .as_ref()
            .unwrap_or(&self.project_veriloga_runtimes)
            .install();
        runtimes.is_ok()
            && matches!(
                self.build_verdict(&deck.source.text(), deck.temperature, abort),
                Some(DeckVerdict::Built { .. })
            )
    }

    /// The deck one task's engine call builds, as the runner composes it: the
    /// deck the task's preparation composed for it, where it composed one,
    /// else the run's. A declared corner point's deck already carries its
    /// process's cards, and the runner adds none.
    fn dispatched_deck<'a>(&'a self, task: &'a PreparedTask) -> DispatchedDeck<'a> {
        let source = task.deck(&self.executable_netlist);
        let environment = task.execution_environment.as_ref();
        let temperature = match crate::runner::spliced_run_temperature(&task.task, environment) {
            Some(celsius) => RunTemperature::Spliced(celsius),
            None => environment.map_or(RunTemperature::Deck, |point| {
                RunTemperature::Point(point.temperature_celsius)
            }),
        };
        DispatchedDeck {
            source,
            temperature,
        }
    }

    /// Parse and build one deck exactly as the runner does, without solving.
    /// `None` when the pass was stopped.
    fn build_verdict(
        &self,
        source: &str,
        temperature: RunTemperature,
        abort: &dyn rspice_core::abort_signal::AbortSignal,
    ) -> Option<DeckVerdict> {
        let mut limits = self.execution_limits;
        limits.max_netlist_bytes = limits.max_expanded_source_bytes;
        let spliced;
        let source = match temperature {
            RunTemperature::Spliced(celsius) => {
                // A temperature the splice refuses fails the runner's
                // materialization as a configuration error, and is that refusal
                // here.
                spliced = match crate::netlist_preparation::source_with_run_temperature_with_abort(
                    source, celsius, abort,
                ) {
                    Ok(spliced) => spliced,
                    Err(error) if error.is_aborted() => return None,
                    Err(error) => {
                        return Some(DeckVerdict::Refused(vec![EngineRefusalKind::Build {
                            message: error.to_string(),
                            instance: None,
                        }]));
                    }
                };
                spliced.as_str()
            }
            RunTemperature::Deck | RunTemperature::Point(_) => source,
        };
        let mut netlist = match crate::netlist_preparation::parse_analysis_netlist_with_abort(
            source,
            None,
            limits,
            &self.measurement_references,
            abort,
        ) {
            Ok(netlist) => netlist,
            Err(crate::error::SimulationError::Aborted) => return None,
            Err(error) => {
                return Some(DeckVerdict::Refused(vec![EngineRefusalKind::Build {
                    message: error.to_string(),
                    instance: None,
                }]));
            }
        };
        if let Some(celsius) = temperature.celsius() {
            netlist.options.temp = Some(celsius);
        }
        let engine = rspice_core::Engine::new(rspice_core::SimulationConfig {
            resource_limits: limits,
            ..Default::default()
        })
        .resolved_for_netlist(&netlist);
        match engine.build_circuit_with_abort(&netlist, abort) {
            Ok(circuit) => Some(DeckVerdict::Built {
                fatal_no_dc_path_nodes: circuit.fatal_no_dc_path_nodes().to_vec(),
                loops: circuit.dc_branch_voltage_loops(),
                converters: circuit.converter_insertions().to_vec(),
                multi_tones: MultiToneSources::of(&circuit),
                harmonic_balance_unknowns: rspice_core::Engine::harmonic_balance_unknowns(&circuit)
                    .ok(),
                limits: Box::new(engine.config().resource_limits),
            }),
            Err(
                rspice_core::SimulationError::Aborted
                | rspice_core::SimulationError::TimeLimitExceeded,
            ) => None,
            Err(error) => {
                // The scan walks the whole design again, so a Stop ends it as
                // it ends the build. A card it cannot read failed the build
                // too, whose own refusal states it.
                let gaps = match engine.model_bin_coverage_gaps(&netlist, abort) {
                    Ok(gaps) => gaps,
                    Err(
                        rspice_core::SimulationError::Aborted
                        | rspice_core::SimulationError::TimeLimitExceeded,
                    ) => return None,
                    Err(_) => Vec::new(),
                };
                let error = without_card(error);
                let message = error.to_string();
                // The build stops at the first instance no bin covers. When
                // that is what it stopped on, the gaps say it with the
                // geometry; anything else it stopped on is its own refusal.
                let stopped_on_a_gap = gaps.first().is_some_and(|gap| {
                    message.contains(&format!("MOSFET '{}' geometry is uncovered", gap.element))
                });
                let mut refused: Vec<EngineRefusalKind> = gaps
                    .into_iter()
                    .map(|gap| EngineRefusalKind::UncoveredModelBin(Box::new(gap)))
                    .collect();
                if !stopped_on_a_gap {
                    let instance = error.instance_name().map(str::to_owned);
                    refused.push(match &error {
                        rspice_core::SimulationError::Circuit(text)
                            if let Some((block, reason)) = refused_nport(&netlist, text) =>
                        {
                            EngineRefusalKind::NPort {
                                message: reason.to_owned(),
                                instance: block.to_owned(),
                            }
                        }
                        rspice_core::SimulationError::Elaboration(elaboration)
                            if elaboration.kind
                                == rspice_core::ElaborationErrorKind::ConnectRule =>
                        {
                            EngineRefusalKind::ConnectRules { message, instance }
                        }
                        rspice_core::SimulationError::BehavioralReference(_)
                        | rspice_core::SimulationError::Circuit(_) => EngineRefusalKind::Build {
                            message: crate::error::SimulationError::from(error).sentence(),
                            instance,
                        },
                        _ => EngineRefusalKind::Build { message, instance },
                    });
                }
                Some(DeckVerdict::Refused(refused))
            }
        }
    }
}

/// `error` of a design's build without the lines of its deck: the reader is
/// taken to the drawn part it names, not to the deck written of the drawing.
fn without_card(error: rspice_core::SimulationError) -> rspice_core::SimulationError {
    use rspice_core::SimulationError as Error;
    let words = |text: String| {
        let words = rspice_core::netlist::NetlistSourceLocation::leading(&text)
            .map_or(text.as_str(), |(_, words)| words);
        rspice_core::netlist::CardPlace::with_reader_line(words, |_| None)
    };
    match error {
        Error::Circuit(text) => Error::Circuit(words(text)),
        Error::Netlist(text) => Error::Netlist(words(text)),
        Error::BehavioralReference(mut error) => {
            error.card = None;
            Error::BehavioralReference(error)
        }
        error => error,
    }
}

/// The S-parameter block of `netlist` a build refusal opens with, and what
/// it says of it.
fn refused_nport<'a>(netlist: &Netlist, text: &'a str) -> Option<(&'a str, &'a str)> {
    let (name, reason) = text.split_once(": ")?;
    netlist
        .elements
        .iter()
        .any(|element| {
            matches!(element.kind, ElementKind::NPort { .. })
                && element.name.eq_ignore_ascii_case(name)
        })
        .then_some((name, reason))
}

/// What one task refuses of a built deck.
///
/// A build refusal refuses every task that builds the deck. A forced floating
/// node is refused only by the analyses that solve their own deck's DC bias
/// through the shared boundary that checks it before solving. A loop of fixed
/// branch voltages is refused by every analysis that solves a DC point of its
/// own deck, a `.DC` sweep among them: every such solve is singular, whatever
/// the sweep value.
fn task_refusals(task: &PreparedTask, verdict: &DeckVerdict) -> Vec<EngineRefusalKind> {
    match verdict {
        DeckVerdict::Refused(kinds) => kinds.clone(),
        DeckVerdict::Built {
            fatal_no_dc_path_nodes,
            loops,
            converters: _,
            multi_tones,
            harmonic_balance_unknowns,
            limits,
        } => {
            let checks_dc_bias = checks_dc_bias_before_solving(task);
            let mut refused = Vec::new();
            if checks_dc_bias && !fatal_no_dc_path_nodes.is_empty() {
                refused.push(EngineRefusalKind::NoDcPath {
                    nodes: fatal_no_dc_path_nodes.clone(),
                });
            }
            let solves_dc_point = checks_dc_bias
                || (matches!(task.task.spec, AnalysisSpec::DcSweep { .. })
                    && task.transient_state.is_none()
                    && task.dependency_bindings.is_empty());
            if solves_dc_point {
                refused.extend(
                    loops
                        .iter()
                        .cloned()
                        .map(EngineRefusalKind::BranchVoltageLoop),
                );
            }
            refused.extend(match &task.task.spec {
                AnalysisSpec::HarmonicBalance { .. } => {
                    harmonic_balance_refusal(task, multi_tones, *harmonic_balance_unknowns, limits)
                }
                spec @ AnalysisSpec::Qpss { .. } => off_lattice_tone(spec, multi_tones, limits),
                _ => None,
            });
            refused
        }
    }
}

/// What a harmonic-balance task refuses before it solves, on the
/// configuration the runner gives it: a setting the engine does not take, a
/// multi-tone sine with a tone off the basis, or a basis of more harmonics
/// than the run may hold.
fn harmonic_balance_refusal(
    task: &PreparedTask,
    multi_tones: &MultiToneSources,
    unknowns: Option<usize>,
    limits: &rspice_core::ResourceLimits,
) -> Option<EngineRefusalKind> {
    let abort = rspice_core::abort_signal::NoAbort;
    let config = match crate::runner::hb_run_config(task.task.spec.clone(), &abort)
        .and_then(|run| Ok(crate::periodic::build_core_hb_config(&run, &abort)?))
    {
        Ok(config) => config,
        Err(error) => {
            return Some(EngineRefusalKind::HarmonicBalance {
                message: error.sentence(),
                remedy: None,
            });
        }
    };
    if let Some((source, message)) = multi_tones.harmonic_balance_refusal(&config) {
        return Some(EngineRefusalKind::OffBasisTone {
            message,
            source: source.to_owned(),
            quasi_periodic: false,
        });
    }
    // Each unknown is solved for at DC and, as a real and an imaginary part,
    // at every harmonic; the result holds both parts at DC as well.
    let parts = config.num_harmonics.saturating_mul(2);
    let unknowns = unknowns?;
    if unknowns.saturating_mul(parts.saturating_add(1)) <= limits.max_matrix_unknowns
        && unknowns.saturating_mul(parts.saturating_add(2)) <= limits.max_result_values
    {
        return None;
    }
    let tones: Vec<String> = config
        .tones
        .iter()
        .map(|tone| hertz(tone.frequency))
        .collect();
    let harmonics = config.num_harmonics;
    let basis = hertz(config.fundamental_freq);
    Some(match tones.as_slice() {
        [rest @ .., last] if !rest.is_empty() => EngineRefusalKind::HarmonicBalance {
            message: format!(
                "Tones at {} and {last} are {} multiples of {basis} and of no higher frequency, \
                 so the harmonic balance solves {harmonics} harmonics of {basis}. That is more \
                 than fits here",
                rest.join(", "),
                if rest.len() == 1 { "both" } else { "all" }
            ),
            remedy: Some("Choose tones that share a higher frequency, or keep fewer harmonics"),
        },
        _ => EngineRefusalKind::HarmonicBalance {
            message: format!(
                "The harmonic balance solves {harmonics} harmonics of {basis}, which is more than \
                 fits here"
            ),
            remedy: Some("Keep fewer harmonics"),
        },
    })
}

/// A frequency with every digit it has, so two close ones read apart:
/// `1.0001 GHz`.
fn hertz(frequency: f64) -> String {
    let text = rspice_vocabulary::quantity::exact_engineering_value(frequency);
    let digits = text.trim_end_matches(|character: char| character.is_ascii_alphabetic());
    let prefix = match &text[digits.len()..] {
        "Meg" => "M",
        prefix => prefix,
    };
    format!("{digits} {prefix}Hz")
}

/// A quasi-periodic steady state's refusal of a multi-tone sine with a tone
/// off its lattice, which the engine makes before it solves. A configuration
/// the run refuses for its own reason is left to the run.
fn off_lattice_tone(
    spec: &AnalysisSpec,
    multi_tones: &MultiToneSources,
    limits: &rspice_core::ResourceLimits,
) -> Option<EngineRefusalKind> {
    if multi_tones.is_empty() {
        return None;
    }
    let config = spec.qpss_config().ok()?;
    let (source, message) = multi_tones.quasi_periodic_refusal(&config, limits)?;
    Some(EngineRefusalKind::OffBasisTone {
        message,
        source: source.to_owned(),
        quasi_periodic: true,
    })
}

/// Whether the task's engine call solves its own deck's DC bias through the
/// shared boundary that refuses a forced floating node before solving
/// (`Engine::ensure_dc_paths_to_ground`).
///
/// Only the analyses the runner hands straight to the engine are claimed: the
/// operating point and the AC, noise, pole-zero and sensitivity analyses
/// seeded by it. A forced `.IC` operating point skips the check; a task bound
/// to a producer's state or to a transient state solves no bias of its own.
/// Transient startup and `.DC` sweeps refuse the same nodes too, but from the
/// `t = 0` waveform and from each sweep value, which a build does not know, so
/// they are left to the engine.
fn checks_dc_bias_before_solving(task: &PreparedTask) -> bool {
    if task.transient_state.is_some() || !task.dependency_bindings.is_empty() {
        return false;
    }
    match &task.task.spec {
        AnalysisSpec::LegacyDcOp
        | AnalysisSpec::Ac { .. }
        | AnalysisSpec::Noise { .. }
        | AnalysisSpec::PoleZero { .. }
        | AnalysisSpec::Sensitivity { .. } => true,
        AnalysisSpec::DcOp {
            node_initialization,
            ..
        } => *node_initialization != OpNodeInitialization::ForceIcValues,
        _ => false,
    }
}

fn refused_task(task: &PreparedTask) -> RefusedTask {
    RefusedTask {
        analysis: task.authored_instance_id,
        label: task.label.clone(),
    }
}

fn record_converters(
    sets: &mut Vec<DeckConverters>,
    converters: &[ConverterInsertion],
    task: &RefusedTask,
) {
    match sets.iter_mut().find(|set| set.converters == converters) {
        Some(set) => {
            if !set.tasks.contains(task) {
                set.tasks.push(task.clone());
            }
        }
        None => sets.push(DeckConverters {
            converters: converters.to_vec(),
            tasks: vec![task.clone()],
        }),
    }
}

fn record(refusals: &mut Vec<EngineRefusal>, kind: EngineRefusalKind, task: &RefusedTask) {
    match refusals.iter_mut().find(|refusal| refusal.kind == kind) {
        Some(refusal) => {
            if !refusal.tasks.contains(task) {
                refusal.tasks.push(task.clone());
            }
        }
        None => refusals.push(EngineRefusal {
            kind,
            tasks: vec![task.clone()],
        }),
    }
}
