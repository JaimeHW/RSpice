//! Core engine type and shared orchestration helpers.

use super::{
    SimulationConfig, SimulationConfigError, SimulationConfigOverrides, SimulationError,
    resolve_simulation_config,
};

#[derive(Clone, Copy)]
pub(in crate::engine) enum DcOpStartup<'a> {
    Automatic {
        use_hints: bool,
    },
    /// The forced `.IC` operating point ahead of a transient: the `.IC`
    /// nodes are held through the solve and a Verilog-A model sees the
    /// `"ic"` analysis.
    ForceInitialConditions,
    /// An operating point that holds each `.IC` node at its value: exactly,
    /// or through a tie of `tie_conductance` to a source at the value.
    /// Holding them is a node constraint, not another analysis: a Verilog-A
    /// model still sees `"dc"` and `"static"`, and the nodeset phase runs,
    /// with the `.IC` nodes held through it.
    HoldInitialConditions {
        tie_conductance: Option<Value>,
    },
    PreviousSolution(&'a [Value]),
    Zero,
}

/// The conductance QSPICE ties a `.IC` node to its value with through an
/// operating point: `V1 a 0 1; R1 a b R; .ic v(b)=0` prints V(b) =
/// 1/(1 + 1000 R) at R = 1 mOhm, 1 Ohm, 1k and 1 MegOhm, and `.ic v(b)=0.5`
/// with R = 1 prints 0.5004995005.
pub(in crate::engine) const QSPICE_INITIAL_CONDITION_TIE: Value = 1.0e3;

/// One independent startup equation `V(positive) - V(negative) = voltage`.
/// Node zero is the ground terminal. Collection reduces consistent dependent
/// authored equations to a deterministic spanning forest, so every non-ground
/// `positive` appears at most once and solver rows remain full-rank.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct StartupVoltageConstraint {
    pub positive: usize,
    pub negative: usize,
    pub voltage: Value,
}

/// Reduced startup equations and whether an effective `.NODESET` or a model
/// requests the temporary nodeset phase. Hard IC clamps and internal solver
/// seeds alone do not activate Verilog-AMS `analysis("nodeset")`.
#[derive(Default)]
pub(crate) struct StartupVoltageHints {
    pub constraints: Vec<StartupVoltageConstraint>,
    pub has_nodesets: bool,
}
use crate::diagnostics::{
    ConvergenceDiagnostic, ConvergenceFailureClass, ConvergenceQuality, ConvergenceSite,
    ConvergenceSiteKind,
};
use crate::netlist::{ElementKind, InstanceBodies, SubcircuitDef};
use crate::resource::{ResourceKind, ResourceLimitError};
use crate::{CircuitData, Netlist, Value};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

/// Where a transient leaves its devices' last state for its caller.
pub(super) type FinalDeviceState =
    std::sync::Arc<std::sync::Mutex<Option<crate::circuit::DeviceOpReport>>>;

pub(super) type ConverterObserver = std::sync::Arc<
    dyn Fn(&[crate::circuit::ConverterInsertion], &[crate::circuit::ConverterGroup]) + Send + Sync,
>;

/// A replay can change deck options while both caller layers stay fixed.
#[derive(Clone)]
enum ConfigSource {
    Base,
    Fixed,
    Deck {
        layers: std::sync::Arc<(SimulationConfig, SimulationConfigOverrides)>,
        swept_temperature: Option<Value>,
    },
}

/// Celsius for a fixed caller or a parser fallback that an authored option
/// can replace. An explicit sweep coordinate takes precedence over either.
#[derive(Clone, Copy, Default)]
pub(super) struct ReplayTemperature {
    pub(super) fixed: Option<Value>,
    pub(super) fallback: Option<crate::netlist::DefaultTemperature>,
}

impl ReplayTemperature {
    pub(super) fn parser_default(
        self,
        netlist: &Netlist,
    ) -> Result<Option<crate::netlist::DefaultTemperature>, SimulationError> {
        Ok(self
            .fixed
            .map(crate::netlist::DefaultTemperature::fixed_for_run)
            .transpose()
            .map_err(|error| SimulationError::Circuit(error.to_string()))?
            .or(netlist.ast_overlay().default_temperature)
            .or(self.fallback))
    }
}

/// The input that selected both the circuit and its options for this run.
/// Keep the uncommon replay boxed so the netlist stays off the solver stack.
pub(super) enum RunNetlist<'a> {
    Parsed(&'a Netlist),
    Replayed(Box<Netlist>),
}

impl std::ops::Deref for RunNetlist<'_> {
    type Target = Netlist;

    fn deref(&self) -> &Netlist {
        match self {
            Self::Parsed(netlist) => netlist,
            Self::Replayed(netlist) => netlist,
        }
    }
}

/// Main simulation engine
pub struct Engine {
    pub(super) converter_observer: Option<ConverterObserver>,
    #[cfg(feature = "veriloga")]
    pub(super) compiler_diagnostics:
        std::sync::Arc<super::compiler_diagnostics::CompilerDiagnosticState>,
    #[cfg(feature = "veriloga")]
    pub(super) compiler_diagnostic_handler:
        Option<super::compiler_diagnostics::CompilerDiagnosticHandler>,
    pub(crate) config: SimulationConfig,
    config_error: Option<SimulationConfigError>,
    config_source: ConfigSource,
    /// The files the run's analyses opened for writing, which a later
    /// analysis appends to (LRM 2.4 section 9.5.1.1): the run's record its
    /// configuration names, else one of the engine's own.
    #[cfg(feature = "veriloga")]
    pub(super) hdl_run_files: crate::config::HdlRunFiles,
    #[cfg(feature = "parallel")]
    parallel_pool: std::sync::OnceLock<Result<rayon::ThreadPool, String>>,
    /// Reusable narrow pool for the short, memory-bound classic-MOS kernel.
    /// Frequency/corner parallelism keeps the general host-wide pool above.
    #[cfg(feature = "parallel")]
    classic_mos_parallel_pool: std::sync::OnceLock<Result<rayon::ThreadPool, String>>,
    /// Convergence-quality metrics for the most recent analysis.
    ///
    /// Behind a lock rather than threaded through the solve chain because the
    /// analysis entry points take `&self` and `&Engine` is shared across rayon
    /// workers during parallel sweeps. Every recording site is a *fallback* —
    /// gmin stepping, source stepping, a force-accepted point, a rejected
    /// step — or once-per-solve. None is in the Newton inner loop, so the lock
    /// is uncontended in the hot path.
    convergence: std::sync::Arc<std::sync::Mutex<ConvergenceQuality>>,
    /// The Verilog-A instances the run's log already says left the
    /// trapezoidal rule with a nested `ddt`. Shared with every engine derived
    /// from this one, so an analysis made of many transients says it once.
    #[cfg(feature = "veriloga")]
    nested_ddt_told: std::sync::Arc<std::sync::Mutex<std::collections::BTreeSet<String>>>,
    /// The instances the run's log has warned of for a third derivative.
    #[cfg(feature = "veriloga")]
    third_derivative_told: std::sync::Arc<std::sync::Mutex<std::collections::BTreeSet<String>>>,
    /// The warnings of the deck's wiring that the run's log already has.
    /// Shared likewise: an analysis can build the circuit several times.
    wiring_told: std::sync::Arc<std::sync::Mutex<std::collections::BTreeSet<String>>>,
    /// The units each Verilog-A instance's module states for its variables,
    /// in the circuit this engine built last, so an output can give a column
    /// that reads one its quantity. Behind a lock, and shared with an engine
    /// resolved from this one, for the reasons `convergence` is.
    module_units: std::sync::Arc<
        std::sync::Mutex<crate::circuit::module_variable_units::ModuleVariableUnits>,
    >,
    /// Startup directives already validated and flattened for one elaboration.
    ///
    /// Populated only for the duration of a [`StartupDirectiveScope`], which
    /// holds a borrow of the netlist it names. See that type for why the
    /// address alone is a sound key inside the scope and for nothing outside
    /// it.
    startup_directives: std::sync::Mutex<Option<std::sync::Arc<CachedStartupDirectives>>>,
    /// The accepted transient state every small-signal analysis on this
    /// engine linearizes around instead of the operating point.
    ///
    /// Configuration of a per-run engine only. It is set on the private
    /// engine copy that runs one `ACTIMES=` or `CHECKPOINT=` card around one
    /// state, which that card's run consumes, and never on a shared or
    /// long-lived engine: no constructor or setter outside
    /// `small_signal_state` reaches it, so a later analysis on the caller's
    /// engine cannot inherit it. It saves threading a parameter through every
    /// analysis's entry point to the one bias preparation that reads it.
    /// [`Self::resolved_for_netlist`] carries it to the engine each of that
    /// card's entry points resolves; the transient that captures a state runs
    /// on a copy without it.
    pub(super) small_signal_state:
        Option<std::sync::Arc<super::small_signal_state::TransientStateBias>>,
    /// Where a transient on this engine leaves its devices' last state, for
    /// the control language to read afterwards.
    ///
    /// Configuration of a per-run engine only, as `small_signal_state` is: it
    /// is set on the private engine copy that runs one control `tran`, so no
    /// other run pays for the report.
    pub(super) final_device_state: Option<FinalDeviceState>,
    /// Whether the circuits this engine builds hold the integral of an
    /// `idt()` in the expression that reads it, as they hold an `sdt()`,
    /// instead of on a private node. [`Self::resolved_for_periodic`] sets
    /// it, and every engine derived from that one keeps it, so the operating
    /// points and transients that start a periodic solve have its unknowns.
    pub(super) integrals_in_expressions: bool,
    /// Where the first plain build of one netlist records its topology while
    /// [`Self::retain_built_topology`]'s guard lives.
    pub(super) retained_topology:
        std::sync::Mutex<Option<std::sync::Arc<super::built_topology::BuiltTopologyRecord>>>,
}

/// One elaboration's validated startup netlist and its subcircuit-scoped
/// `.IC`/`.NODESET` entries.
///
/// Building this is the whole cost of startup-hint collection: the netlist is
/// cloned, `.IC`/`.NODESET` validation re-elaborates it, and the hierarchy is
/// flattened a second time to recover the scoped entries. One transient used
/// to pay that four times over — `.NODESET` collection, `.IC` collection, the
/// UIC override pass, and the hint-active probe each rebuilt it from scratch.
struct CachedStartupDirectives {
    /// Address of the netlist this entry was built from.
    ///
    /// A [`StartupDirectiveScope`] borrows that netlist for as long as the
    /// entry lives, so a second live `&Netlist` with the same address is the
    /// same object. Outside a scope the entry is cleared, because a dropped
    /// netlist's address may be reused by an unrelated one and a stale hit
    /// would seed one `.STEP` coordinate with another's initial conditions.
    source: usize,
    /// The netlist startup validation produced, absent when validation failed
    /// and hint collection must therefore contribute nothing.
    validated: Option<Netlist>,
    scoped_initial_conditions: Vec<crate::netlist::InitialCondition>,
    scoped_node_sets: Vec<crate::netlist::NodeSet>,
}

impl CachedStartupDirectives {
    fn hints<'a>(&'a self, netlist: &'a Netlist) -> Option<StartupDirectives<'a>> {
        Some(StartupDirectives {
            netlist: match &self.validated {
                Some(validated) => validated,
                None if !netlist.has_startup_directives() => netlist,
                None => return None,
            },
            scoped_initial_conditions: &self.scoped_initial_conditions,
            scoped_node_sets: &self.scoped_node_sets,
        })
    }
}

/// Borrowed view of one elaboration's validated startup directives.
struct StartupDirectives<'a> {
    netlist: &'a Netlist,
    scoped_initial_conditions: &'a [crate::netlist::InitialCondition],
    scoped_node_sets: &'a [crate::netlist::NodeSet],
}

/// Keeps one elaboration's validated startup directives available to every
/// hint collector that runs inside it.
///
/// The scope borrows the netlist, so the netlist outlives the cache entry and
/// the entry's address key cannot name a different object. Dropping the scope
/// restores whatever entry was cached before it, so a nested elaboration
/// leaves the outer one intact.
pub(crate) struct StartupDirectiveScope<'a> {
    engine: &'a Engine,
    restore: Option<std::sync::Arc<CachedStartupDirectives>>,
    /// The borrow that makes the cached address meaningful.
    _netlist: &'a Netlist,
}

impl Drop for StartupDirectiveScope<'_> {
    fn drop(&mut self) {
        if let Ok(mut slot) = self.engine.startup_directives.lock() {
            *slot = self.restore.take();
        }
    }
}

impl Engine {
    /// Receive the converter records and grouped levels on each mixed build.
    /// Installing a host reporter takes over the grouped default warnings.
    pub fn with_converter_observer(
        mut self,
        observer: impl Fn(&[crate::circuit::ConverterInsertion], &[crate::circuit::ConverterGroup])
        + Send
        + Sync
        + 'static,
    ) -> Self {
        self.converter_observer = Some(std::sync::Arc::new(observer));
        self
    }

    /// Validate and flatten `netlist`'s startup directives once, and keep the
    /// result available to every hint collector that runs while the returned
    /// scope is alive.
    ///
    /// An analysis opens exactly one of these around the elaboration it is
    /// solving. Without it each collector rebuilds the same validated netlist
    /// and the same flattened hierarchy, which a transient does four times
    /// before it takes its first step.
    pub(crate) fn startup_directive_scope<'a>(
        &'a self,
        netlist: &'a Netlist,
    ) -> StartupDirectiveScope<'a> {
        let entry = std::sync::Arc::new(self.build_startup_directives(netlist));
        let restore = match self.startup_directives.lock() {
            Ok(mut slot) => slot.replace(entry),
            // A poisoned lock means another thread panicked while holding it.
            // Hint collection then rebuilds per call, which is slower and
            // exactly as correct.
            Err(_) => None,
        };
        StartupDirectiveScope {
            engine: self,
            restore,
            _netlist: netlist,
        }
    }

    fn build_startup_directives(&self, netlist: &Netlist) -> CachedStartupDirectives {
        let validated = if !netlist.has_startup_directives() {
            None
        } else {
            let mut candidate = netlist.clone();
            match crate::netlist::validate_startup_directives(&mut candidate) {
                Ok(()) => Some(candidate),
                Err(error) => {
                    // Circuit construction owns the typed fatal error path.
                    // Hint collection remains infallible for established
                    // internal API callers, but never applies unvalidated
                    // sidecar entries.
                    log::debug!("startup validation failed before hint collection: {error}");
                    return CachedStartupDirectives {
                        source: std::ptr::from_ref(netlist) as usize,
                        validated: None,
                        scoped_initial_conditions: Vec::new(),
                        scoped_node_sets: Vec::new(),
                    };
                }
            }
        };
        let (scoped_initial_conditions, scoped_node_sets) =
            Self::scoped_startup_directives(validated.as_ref().unwrap_or(netlist));
        CachedStartupDirectives {
            source: std::ptr::from_ref(netlist) as usize,
            validated,
            scoped_initial_conditions,
            scoped_node_sets,
        }
    }

    /// This elaboration's validated startup directives: the open scope's entry
    /// when it names this exact netlist, and a freshly built one otherwise.
    ///
    /// The entry is shared rather than copied and the lock is released before
    /// any hint is derived, so a parallel sweep never serializes on it.
    fn startup_directives(&self, netlist: &Netlist) -> std::sync::Arc<CachedStartupDirectives> {
        if let Ok(slot) = self.startup_directives.lock()
            && let Some(entry) = slot.as_ref()
            && entry.source == std::ptr::from_ref(netlist) as usize
        {
            return std::sync::Arc::clone(entry);
        }
        std::sync::Arc::new(self.build_startup_directives(netlist))
    }

    /// Create a new engine with the given configuration
    pub fn new(config: SimulationConfig) -> Self {
        #[cfg(feature = "veriloga")]
        let hdl_run_files = config.hdl.run_files.clone().unwrap_or_default();
        let config_error = config.validate().err();
        Self {
            config,
            config_error,
            config_source: ConfigSource::Base,
            #[cfg(feature = "veriloga")]
            hdl_run_files,
            #[cfg(feature = "parallel")]
            parallel_pool: std::sync::OnceLock::new(),
            #[cfg(feature = "parallel")]
            classic_mos_parallel_pool: std::sync::OnceLock::new(),
            #[cfg(feature = "veriloga")]
            nested_ddt_told: Default::default(),
            #[cfg(feature = "veriloga")]
            third_derivative_told: Default::default(),
            convergence: std::sync::Arc::new(std::sync::Mutex::new(ConvergenceQuality::new())),
            wiring_told: std::sync::Arc::default(),
            module_units: std::sync::Arc::default(),
            #[cfg(feature = "veriloga")]
            compiler_diagnostics: std::sync::Arc::default(),
            #[cfg(feature = "veriloga")]
            compiler_diagnostic_handler: None,
            converter_observer: None,
            startup_directives: std::sync::Mutex::new(None),
            small_signal_state: None,
            final_device_state: None,
            integrals_in_expressions: false,
            retained_topology: std::sync::Mutex::new(None),
        }
    }

    /// Create an engine only when its complete configuration is valid.
    ///
    /// Prefer this constructor at trust boundaries such as CLI configuration,
    /// language bindings, job queues, and services. [`Self::new`] remains
    /// available for compatibility with callers that construct known-good
    /// configurations internally.
    pub fn try_new(config: SimulationConfig) -> Result<Self, SimulationConfigError> {
        let engine = Self::new(config);
        if let Some(error) = engine.config_error {
            return Err(error);
        }
        Ok(engine)
    }

    /// Resolve a deck with explicit run overrides, retaining their precedence
    /// when a sweep or sensitivity analysis re-evaluates parameterized options.
    pub fn try_new_for_netlist(
        base: SimulationConfig,
        netlist: &Netlist,
        overrides: SimulationConfigOverrides,
    ) -> Result<Self, SimulationConfigError> {
        let config = resolve_simulation_config(&base, Some(&netlist.options), &overrides);
        let mut engine = Self::try_new(config)?;
        engine.config_source = ConfigSource::Deck {
            layers: std::sync::Arc::new((base, overrides)),
            swept_temperature: None,
        };
        Ok(engine)
    }

    /// Create an engine from a fully resolved authoritative configuration.
    ///
    /// Analyses will not apply `.OPTIONS` again. Frontends use this after
    /// resolving `defaults < deck options < explicit run overrides`, which
    /// prevents a second resolution pass from overwriting the explicit
    /// temperature, tolerance, or other execution-owned values.
    pub fn new_with_resolved_config(config: SimulationConfig) -> Self {
        let mut engine = Self::new(config);
        engine.config_source = ConfigSource::Fixed;
        engine
    }

    /// Validating form of [`Self::new_with_resolved_config`].
    ///
    /// This mints fresh convergence metrics, so an analysis run on the
    /// returned engine reports its diagnostics into that engine and nowhere
    /// else. A frontend that intends to read those diagnostics after the
    /// engine is dropped must use [`Self::try_resolved_with_config`] instead.
    pub fn try_new_with_resolved_config(
        config: SimulationConfig,
    ) -> Result<Self, SimulationConfigError> {
        let mut engine = Self::try_new(config)?;
        engine.config_source = ConfigSource::Fixed;
        Ok(engine)
    }

    /// Convergence-quality metrics for the most recently completed analysis.
    ///
    /// Reports what the solver had to do to get an answer, as distinct from
    /// whether it got one: how often it fell back to gmin or source stepping,
    /// how many Newton-converged transient points were accepted despite an LTE
    /// rejection, and
    /// how many steps were rejected and retried. A run that returns clean
    /// numbers while reporting force-accepted points is telling you the
    /// waveform did not meet its requested local-error tolerance at those points.
    ///
    /// Each analysis entry point clears this first, so the value describes one
    /// run. Read it before starting the next.
    ///
    /// This is orthogonal to [`Self::health_check_with_abort`], which exercises a fixed
    /// three-line probe deck to answer whether the engine works at all.
    pub fn convergence_quality(&self) -> ConvergenceQuality {
        self.convergence
            .lock()
            .map(|quality| quality.clone())
            .unwrap_or_default()
    }

    /// The units each Verilog-A instance's module states for its variables,
    /// in the circuit this engine built last.
    pub fn module_variable_units(
        &self,
    ) -> crate::circuit::module_variable_units::ModuleVariableUnits {
        self.module_units
            .lock()
            .map(|units| units.clone())
            .unwrap_or_default()
    }

    /// Keep the units the modules of `circuit`, just built, state for their
    /// variables.
    #[cfg(feature = "veriloga")]
    pub(crate) fn record_module_units(&self, circuit: &crate::circuit::CircuitData) {
        if let Ok(mut units) = self.module_units.lock() {
            *units = circuit.module_variable_units();
        }
    }

    /// Clear the metrics at the start of an analysis.
    pub(crate) fn reset_convergence_quality(&self) {
        if let Ok(mut quality) = self.convergence.lock() {
            *quality = ConvergenceQuality::new();
        }
    }

    /// Whether the run's log has yet to say `warning`, one of the deck's
    /// wiring; from now on it has.
    pub(super) fn first_wiring_warning(&self, warning: &str) -> bool {
        self.wiring_told
            .lock()
            .is_ok_and(|mut told| told.insert(warning.to_owned()))
    }

    /// Run `record` against the metrics, ignoring a poisoned lock.
    ///
    /// Diagnostics must never be the reason a simulation fails: a panic on
    /// another thread has already lost the run, and turning that into a second
    /// panic here would replace the real error with this one.
    #[inline]
    pub(crate) fn record_convergence<F>(&self, record: F)
    where
        F: FnOnce(&mut ConvergenceQuality),
    {
        if let Ok(mut quality) = self.convergence.lock() {
            record(&mut quality);
        }
    }

    /// Say in the run's log, once for each instance, that a nested `ddt` of
    /// `name` left the trapezoidal rule at `time`.
    #[cfg(feature = "veriloga")]
    pub(super) fn tell_nested_ddt_on_gear(&self, name: String, time: Value) {
        let first = self
            .nested_ddt_told
            .lock()
            .is_ok_and(|mut told| told.insert(name.clone()));
        if first {
            log::info!(
                "Verilog-A instance '{name}': the rate inside a nested ddt() alternated from \
                 step to step at t = {time:.6e} s under the trapezoidal rule. The nested ddt() \
                 goes on by Gear's rule, under which a resonance inside the model loses amplitude"
            );
        }
    }

    /// Warn of each instance whose module takes a third time derivative,
    /// before a transient takes its first step.
    ///
    /// A rate over steps of changing length is off by the square of the step,
    /// and by another amount after each change. Two more `ddt`s divide that
    /// difference by the square of the step again, so a third derivative is
    /// off by a part of itself however short the steps are.
    #[cfg(feature = "veriloga")]
    pub(super) fn warn_of_third_derivatives(
        &self,
        circuit: &CircuitData,
        slots: Vec<Option<usize>>,
    ) {
        for (device, slot) in circuit.veriloga_analog_devices().zip(slots) {
            let Some(slot) = slot else {
                continue;
            };
            let name = device.name.to_string();
            let first = self
                .third_derivative_told
                .lock()
                .is_ok_and(|mut told| told.insert(name.clone()));
            if first {
                let place = device
                    .analog_operator_origin("ddt", slot)
                    .and_then(|origin| origin.location())
                    .map(|place| format!(" at {place}"))
                    .unwrap_or_default();
                log::warn!(
                    "Verilog-A instance '{name}' of model '{}' takes a third time derivative: its \
                     ddt(){place} is applied to a quantity that already is a second time \
                     derivative. A third derivative cannot be calculated reliably while the time \
                     step changes, and the results of this run can be wrong by many orders of \
                     magnitude.",
                    device.model_name()
                );
            }
        }
    }

    /// The collector phase timings go to, when the frontend asked for them.
    #[inline]
    pub(crate) fn phase_timings(&self) -> Option<&crate::config::PhaseTimings> {
        self.config.phase_timings.as_deref()
    }

    /// Start timing an operating-point solve when phase timings are on: the
    /// clock and the Newton assemblies recorded so far.
    pub(crate) fn operating_point_timer(&self) -> Option<(crate::time_compat::Instant, usize)> {
        self.phase_timings().map(|_| {
            (
                crate::time_compat::Instant::now(),
                self.convergence_quality().total_iterations,
            )
        })
    }

    /// Record the operating-point solve [`Self::operating_point_timer`] started.
    pub(crate) fn record_operating_point_time(
        &self,
        timer: Option<(crate::time_compat::Instant, usize)>,
    ) {
        if let (Some(timings), Some((started, iterations_before))) = (self.phase_timings(), timer) {
            let elapsed = started.elapsed();
            let iterations = self
                .convergence_quality()
                .total_iterations
                .saturating_sub(iterations_before);
            timings.record(|record| {
                record.operating_point += elapsed;
                record.operating_points += 1;
                record.operating_point_newton_iterations += iterations as u64;
            });
        }
    }

    /// Return the construction-time configuration error, if any.
    ///
    /// This lets compatibility callers that use [`Self::new`] preflight an
    /// engine without starting simulation work. Every circuit-building run
    /// also enforces the same check.
    pub fn configuration_error(&self) -> Option<&SimulationConfigError> {
        self.config_error.as_ref()
    }

    pub(crate) fn ensure_valid_configuration(&self) -> Result<(), SimulationError> {
        match &self.config_error {
            Some(error) => Err(error.clone().into()),
            None => Ok(()),
        }
    }

    #[inline]
    pub(crate) fn ensure_result_values(&self, requested: usize) -> Result<(), SimulationError> {
        ResourceLimitError::ensure(
            ResourceKind::ResultValues,
            requested,
            self.config.resource_limits.max_result_values,
        )?;
        Ok(())
    }

    #[inline]
    pub(crate) fn ensure_matrix_unknowns(&self, requested: usize) -> Result<(), SimulationError> {
        ResourceLimitError::ensure(
            ResourceKind::MatrixUnknowns,
            requested,
            self.config.resource_limits.max_matrix_unknowns,
        )?;
        Ok(())
    }

    #[inline]
    /// Check a requested batch-run count against the configured limit.
    pub fn ensure_batch_runs(&self, requested: usize) -> Result<(), SimulationError> {
        ResourceLimitError::ensure(
            ResourceKind::BatchRuns,
            requested,
            self.config.resource_limits.max_batch_runs,
        )?;
        Ok(())
    }

    /// Whether work handed to [`Self::install_parallel`] finds its workers
    /// already running: the engine's pool has started, or an outer pool
    /// drives this engine.
    #[cfg(all(feature = "parallel", behavioral_kernels))]
    pub(crate) fn parallel_pool_running(&self) -> bool {
        rayon::current_thread_index().is_some() || self.parallel_pool.get().is_some()
    }

    /// Effective parallel work width for an operation, honoring both the
    /// engine policy and any bounded Rayon pool already driving this engine.
    #[cfg(feature = "parallel")]
    pub(crate) fn parallel_worker_count(&self, work_items: usize) -> usize {
        let available = if rayon::current_thread_index().is_some() {
            rayon::current_num_threads()
        } else {
            std::thread::available_parallelism()
                .map(|count| count.get())
                .unwrap_or(1)
        };
        available
            .min(self.config.resource_limits.max_parallel_workers)
            .clamp(1, work_items.max(1))
    }

    /// Threads for the solves of one matrix and what is assembled into it.
    pub(crate) fn solve_team(&self) -> rspice_matrix::SharedTeam {
        rspice_matrix::SharedTeam::new(self.team_size())
    }

    /// The most threads, the calling one among them, that share the work of one
    /// matrix or of one Touchstone file's fit. A run that is itself one of
    /// several on a worker pool keeps to its own.
    pub(crate) fn team_size(&self) -> usize {
        #[cfg(feature = "parallel")]
        if rayon::current_thread_index().is_none() {
            // More share too little work each, on circuits and files of any size.
            const MOST_USEFUL: usize = 8;
            return self.parallel_worker_count(MOST_USEFUL);
        }
        1
    }

    /// Worker count for a frequency sweep whose workers each copy the circuit
    /// and hold their own factorization. A copy costs memory for the whole
    /// sweep but shortens only its share of the points, so a large circuit
    /// stops adding workers where the copies would outweigh the simulation.
    #[cfg(feature = "parallel")]
    pub(crate) fn frequency_worker_count(&self, devices: usize, points: usize) -> usize {
        self.parallel_worker_count(points)
            .min(frequency_workers_within_budget(devices))
    }

    /// Execute Rayon work without initializing its unbounded global pool.
    ///
    /// A frontend-owned Rayon worker (for example a CLI multi-run plan) is
    /// reused so nested analyses cannot multiply thread counts. Standalone
    /// engine calls lazily create one pool bounded by the shared resource
    /// policy and reuse it for the engine's lifetime.
    #[cfg(feature = "parallel")]
    pub(crate) fn install_parallel<R: Send>(
        &self,
        operation: impl FnOnce() -> R + Send,
    ) -> Result<R, SimulationError> {
        if rayon::current_thread_index().is_some() {
            return Ok(operation());
        }

        let pool = self.parallel_pool.get_or_init(|| {
            rayon::ThreadPoolBuilder::new()
                .num_threads(self.parallel_worker_count(usize::MAX))
                .thread_name(|index| format!("rspice-core-{index}"))
                .build()
                .map_err(|error| format!("failed to create bounded analysis worker pool: {error}"))
        });
        let pool = pool.as_ref().map_err(|message| {
            SimulationError::Solver(crate::solver::SolverError::InvalidCircuit(message.clone()))
        })?;
        Ok(pool.install(operation))
    }

    /// Execute the memory-bound classic-MOS update on its measured efficient
    /// width without constraining host-wide frequency or corner parallelism.
    ///
    /// When an outer frontend pool already owns this engine, reuse it to
    /// preserve the no-oversubscription contract for parallel run plans.
    #[cfg(feature = "parallel")]
    pub(crate) fn install_classic_mos_parallel<R: Send>(
        &self,
        operation: impl FnOnce() -> R + Send,
    ) -> Result<R, SimulationError> {
        Ok(match self.prepare_classic_mos_parallel()? {
            Some(pool) => pool.install(operation),
            None => operation(),
        })
    }

    /// Resolve the execution resource before any accepted history is mutated.
    /// None means the caller already runs inside its owning frontend pool.
    #[cfg(feature = "parallel")]
    pub(crate) fn prepare_classic_mos_parallel(
        &self,
    ) -> Result<Option<&rayon::ThreadPool>, SimulationError> {
        if rayon::current_thread_index().is_some() {
            return Ok(None);
        }

        const MAX_CLASSIC_MOS_WORKERS: usize = 8;
        let pool = self.classic_mos_parallel_pool.get_or_init(|| {
            rayon::ThreadPoolBuilder::new()
                .num_threads(
                    self.parallel_worker_count(usize::MAX)
                        .min(MAX_CLASSIC_MOS_WORKERS),
                )
                .thread_name(|index| format!("rspice-classic-mos-{index}"))
                .build()
                .map_err(|error| {
                    format!("failed to create classic-MOS analysis worker pool: {error}")
                })
        });
        let pool = pool.as_ref().map_err(|message| {
            SimulationError::Solver(crate::solver::SolverError::InvalidCircuit(message.clone()))
        })?;
        Ok(Some(pool))
    }

    pub(crate) fn ensure_result_shape(
        &self,
        points: usize,
        values_per_point: usize,
    ) -> Result<(), SimulationError> {
        self.ensure_result_values(points.saturating_mul(values_per_point))
    }

    pub(crate) fn simulation_result_value_count(result: &crate::solver::SimulationResult) -> usize {
        result.retained_value_count()
    }

    /// Get a reference to the simulation configuration
    pub fn config(&self) -> &SimulationConfig {
        &self.config
    }

    /// How `netlist`'s independent sources read under this engine: the
    /// dialect, and the simulator its `.options rspice_source=` names.
    pub(crate) fn source_rules(&self, netlist: &Netlist) -> crate::netlist::SourceRules {
        crate::netlist::SourceRules::new(
            self.config.spice_dialect,
            netlist.options.source_simulator,
        )
    }

    pub(super) fn has_fixed_config(&self) -> bool {
        matches!(self.config_source, ConfigSource::Fixed)
    }

    pub(super) fn config_for_deck(&self, netlist: &Netlist) -> SimulationConfig {
        match &self.config_source {
            ConfigSource::Fixed => self.config.clone(),
            ConfigSource::Base => resolve_simulation_config(
                &self.config,
                Some(&netlist.options),
                &SimulationConfigOverrides::default(),
            ),
            ConfigSource::Deck {
                layers,
                swept_temperature,
            } => {
                let (base, overrides) = layers.as_ref();
                let mut config = resolve_simulation_config(base, Some(&netlist.options), overrides);
                // An option executed by a control script is newer than the
                // run arguments. A physical coordinate still wins over both.
                if let Some(runtime) = &netlist.ast_overlay().control_options {
                    config = resolve_simulation_config(
                        &config,
                        Some(runtime),
                        &SimulationConfigOverrides::default(),
                    );
                }
                if let Some(kelvin) = swept_temperature {
                    config.temperature = *kelvin;
                }
                // A bounded analysis may already have reserved output values.
                config.resource_limits = self.config.resource_limits;
                config
            }
        }
    }

    fn deck_source(&self) -> ConfigSource {
        match &self.config_source {
            ConfigSource::Base => ConfigSource::Deck {
                layers: std::sync::Arc::new((
                    self.config.clone(),
                    SimulationConfigOverrides::default(),
                )),
                swept_temperature: None,
            },
            other => other.clone(),
        }
    }

    /// Resolve effective simulation configuration for a specific netlist.
    ///
    /// Applies `.OPTIONS` on top of the engine's base configuration.
    ///
    /// A frontend that runs analyses through a per-deck engine must obtain it
    /// here rather than by resolving and constructing one itself, because the
    /// returned engine reports its convergence metrics — including the
    /// objects a failed solve named — back through the engine it came from.
    /// An independently constructed engine drops all of that when it does.
    pub fn resolved_for_netlist(&self, netlist: &Netlist) -> Self {
        let mut resolved_engine = Self::new_with_resolved_config(self.config_for_deck(netlist));
        resolved_engine.config_source = self.deck_source();
        // The analyses run on this engine, not on `self`, so it has to record
        // into the same metrics. Without sharing the handle every measurement
        // would be dropped with the temporary and `convergence_quality` would
        // report a clean run no matter what the solver actually did.
        resolved_engine.convergence = std::sync::Arc::clone(&self.convergence);
        #[cfg(feature = "veriloga")]
        {
            resolved_engine.nested_ddt_told = self.nested_ddt_told.clone();
            resolved_engine.third_derivative_told = self.third_derivative_told.clone();
        }
        resolved_engine.wiring_told = std::sync::Arc::clone(&self.wiring_told);
        resolved_engine.module_units = std::sync::Arc::clone(&self.module_units);
        resolved_engine.converter_observer = self.converter_observer.clone();
        #[cfg(feature = "veriloga")]
        {
            resolved_engine.hdl_run_files = self.hdl_run_files.clone();
            resolved_engine.compiler_diagnostics =
                std::sync::Arc::clone(&self.compiler_diagnostics);
            resolved_engine.compiler_diagnostic_handler = self.compiler_diagnostic_handler.clone();
        }
        resolved_engine.small_signal_state = self.small_signal_state.clone();
        resolved_engine.final_device_state = self.final_device_state.clone();
        resolved_engine.integrals_in_expressions = self.integrals_in_expressions;
        resolved_engine.retained_topology =
            std::sync::Mutex::new(self.built_topology_record(netlist));
        resolved_engine
    }

    pub(super) fn netlist_for_run<'a>(
        &self,
        netlist: &'a Netlist,
        abort: &dyn crate::abort_signal::AbortSignal,
    ) -> Result<RunNetlist<'a>, SimulationError> {
        Ok(match self.ambient_deck(netlist, abort)? {
            Some(replayed) => RunNetlist::Replayed(replayed),
            None => RunNetlist::Parsed(netlist),
        })
    }

    /// A temperature conditional can select new options as well as new
    /// elements. Resolve both together, before checkpointing or validation.
    pub(super) fn resolved_for_run<'a>(
        &self,
        netlist: &'a Netlist,
        abort: &dyn crate::abort_signal::AbortSignal,
    ) -> Result<(Self, RunNetlist<'a>), SimulationError> {
        let active = self.netlist_for_run(netlist, abort)?;
        Ok((self.resolved_for_netlist(&active), active))
    }

    /// [`Self::resolved_for_netlist`] for a periodic analysis.
    ///
    /// The integral of an `idt()` is known up to a constant that its start
    /// gives. A periodic solve keeps that constant only where it knows the
    /// integral as one, in an expression. On a private node nothing fixes it,
    /// as nothing fixes the voltage of a capacitor that nothing discharges.
    pub(super) fn resolved_for_periodic<'a>(
        &self,
        netlist: &'a Netlist,
        abort: &dyn crate::abort_signal::AbortSignal,
    ) -> Result<(Self, RunNetlist<'a>), SimulationError> {
        let (mut engine, active) = self.resolved_for_run(netlist, abort)?;
        engine.integrals_in_expressions = true;
        Ok((engine, active))
    }

    /// [`Self::resolved_for_netlist`] for event shooting, which carries every
    /// node voltage from one period to the next and so keeps the integral of
    /// an `idt()` on its private node.
    pub(super) fn resolved_for_event_shooting(&self, netlist: &Netlist) -> Self {
        let mut engine = self.resolved_for_netlist(netlist);
        engine.integrals_in_expressions = false;
        engine
    }

    /// Statistical coordinates hash Celsius bits. Reuse a physical sweep
    /// binding or the original Celsius reading whenever it matches the run.
    pub(crate) fn resolved_temperature_celsius(&self, netlist: &Netlist) -> Value {
        if let Some(&temperature) = netlist.ast_overlay().parameters.get("TEMP") {
            return temperature;
        }
        let kelvin = self.config_for_deck(netlist).temperature;
        netlist
            .options
            .temp
            .filter(|&c| crate::constants::celsius_to_kelvin(c) == kelvin)
            .unwrap_or_else(|| crate::constants::kelvin_to_celsius(kelvin))
    }

    /// Keep the fallback below authored options even when a conditional
    /// adds or removes a TEMP card as the coordinate changes.
    pub(super) fn replay_temperature(
        &self,
        netlist: &Netlist,
        default_temperature: Option<Value>,
    ) -> ReplayTemperature {
        use crate::constants::{TEMP_REFERENCE, kelvin_to_celsius};
        let fallback = match &self.config_source {
            ConfigSource::Fixed => None,
            ConfigSource::Base => Some(default_temperature.unwrap_or(self.config.temperature)),
            ConfigSource::Deck {
                layers,
                swept_temperature,
            } => (swept_temperature.is_none() && layers.1.temperature_kelvin.is_none())
                .then_some(layers.0.temperature),
        };
        if let Some(kelvin) = fallback
            && netlist
                .ast_overlay()
                .control_options
                .as_ref()
                .is_none_or(|options| options.temp.is_none())
        {
            // Leave an invalid fallback for the row's normal configuration
            // check. It is immaterial when the row supplies its own TEMP.
            let fallback = if kelvin == TEMP_REFERENCE
                || netlist.ast_overlay().default_temperature.is_some()
            {
                None
            } else {
                crate::netlist::DefaultTemperature::from_celsius(kelvin_to_celsius(kelvin)).ok()
            };
            ReplayTemperature {
                fixed: None,
                fallback,
            }
        } else {
            ReplayTemperature {
                fixed: Some(kelvin_to_celsius(self.config_for_deck(netlist).temperature)),
                fallback: None,
            }
        }
    }

    /// Table coordinates select physical conditions even for a resolved caller.
    /// Other resolved policies remain authoritative. An unresolved noise caller
    /// supplies a fallback temperature only when the row has no authored one.
    pub(super) fn frequency_row_config(
        &self,
        row: &Netlist,
        temperature_celsius: Option<Value>,
        default_temperature: Option<Value>,
    ) -> SimulationConfig {
        let mut config = self.config_for_deck(row);
        if let Some(temperature) = temperature_celsius {
            config.temperature = temperature + 273.15;
        } else if matches!(self.config_source, ConfigSource::Base)
            && row.options.temp.is_none()
            && let Some(temperature) = default_temperature
        {
            config.temperature = temperature;
        }
        config
    }

    /// Narrow the result budget or fix a swept temperature while leaving
    /// other deck options free to change at the next inner coordinate.
    pub(super) fn try_sweep_engine(
        &self,
        config: SimulationConfig,
        temperature: Option<Value>,
    ) -> Result<Self, SimulationConfigError> {
        let mut engine = self.try_resolved_with_config(config)?;
        engine.config_source = self.deck_source();
        if let ConfigSource::Deck {
            swept_temperature, ..
        } = &mut engine.config_source
            && temperature.is_some()
        {
            *swept_temperature = temperature;
        }
        Ok(engine)
    }

    /// Per-deck engine from a configuration the caller has already resolved.
    ///
    /// Same metric-sharing contract as [`Self::resolved_for_netlist`]: the
    /// returned engine records its convergence quality — including the
    /// objects a failed solve named — back into `self`, so the caller can
    /// still read them once the per-deck engine is gone.
    ///
    /// A frontend needs this rather than `resolved_for_netlist` when its
    /// resolution folds in run-owned values the deck cannot state — a
    /// per-run temperature, an accuracy tier, a homotopy choice — because
    /// those are applied on top of `.OPTIONS` and so cannot be expressed as
    /// a netlist for `resolved_for_netlist` to resolve against.
    pub fn try_resolved_with_config(
        &self,
        config: SimulationConfig,
    ) -> Result<Self, SimulationConfigError> {
        let mut resolved_engine = Self::try_new_with_resolved_config(config)?;
        resolved_engine.convergence = std::sync::Arc::clone(&self.convergence);
        #[cfg(feature = "veriloga")]
        {
            resolved_engine.nested_ddt_told = self.nested_ddt_told.clone();
            resolved_engine.third_derivative_told = self.third_derivative_told.clone();
        }
        resolved_engine.wiring_told = std::sync::Arc::clone(&self.wiring_told);
        resolved_engine.module_units = std::sync::Arc::clone(&self.module_units);
        resolved_engine.converter_observer = self.converter_observer.clone();
        #[cfg(feature = "veriloga")]
        {
            resolved_engine.hdl_run_files = self.hdl_run_files.clone();
            resolved_engine.compiler_diagnostics =
                std::sync::Arc::clone(&self.compiler_diagnostics);
            resolved_engine.compiler_diagnostic_handler = self.compiler_diagnostic_handler.clone();
        }
        resolved_engine.integrals_in_expressions = self.integrals_in_expressions;
        resolved_engine.retained_topology = std::sync::Mutex::new(
            self.retained_topology
                .lock()
                .ok()
                .and_then(|record| record.clone()),
        );
        Ok(resolved_engine)
    }

    /// Refuse analyses that require native BSIM4 charge equations when a
    /// card selects a charge model not yet ported. DC evaluation remains
    /// valid for these cards because BSIM4's DC path is capmod-independent.
    pub(crate) fn ensure_supported_bsim4_dynamic_charges(
        circuit: &crate::CircuitData,
        analysis: &str,
    ) -> Result<(), SimulationError> {
        for dev in &circuit.bsim4v8.devices {
            let model = &dev.core.model;
            if !(0..=2).contains(&model.cap_mod) {
                return Err(SimulationError::unsupported_capability(
                    "device.bsim4.capmod",
                    format!(
                        "{analysis} analysis requires native BSIM4 charge model equations; BSIM4 '{}' \
                         selects CAPMOD={} (only CAPMOD=0, 1, or 2 is implemented for charge-based analyses; \
                         DC operating point is supported)",
                        dev.name, model.cap_mod
                    ),
                ));
            }
            if !model.cvcharge_mod_supported_for_charges() {
                return Err(SimulationError::unsupported_capability(
                    "device.bsim4.cvchargemod",
                    format!(
                        "{analysis} analysis requires native BSIM4 charge model equations; BSIM4 '{}' \
                         selects CVCHARGEMOD={} (only integer CVCHARGEMOD=0, 1, 2, or 3 is implemented for \
                         charge-based analyses; DC operating point is supported)",
                        dev.name, model.cvcharge_mod_value
                    ),
                ));
            }
        }
        Ok(())
    }

    fn unsupported_b3soi_capmod_error(
        analysis: &str,
        family: &str,
        name: &str,
        selected: i32,
        supported: &str,
    ) -> SimulationError {
        SimulationError::Circuit(format!(
            "{analysis} analysis requires native {family} charge model equations; {family} '{name}' \
             selects CAPMOD={selected} (only {supported} is implemented for charge-based \
             analyses; DC operating point is supported)"
        ))
    }

    /// Refuse analyses that require B3SOI charge equations when a card selects
    /// a charge model not yet ported. DC evaluation remains valid because the
    /// SOI DC paths are capmod-independent.
    pub(crate) fn ensure_supported_b3soi_dynamic_charges(
        circuit: &crate::CircuitData,
        analysis: &str,
    ) -> Result<(), SimulationError> {
        for dev in &circuit.b3soi_fd.devices {
            if dev.charges_suppressed() {
                continue;
            }
            if dev.model.cap_mod != 2 && dev.model.cap_mod != 3 {
                return Err(Self::unsupported_b3soi_capmod_error(
                    analysis,
                    "B3SOIFD",
                    &dev.name,
                    dev.model.cap_mod,
                    "CAPMOD=2 or 3",
                ));
            }
        }
        for dev in &circuit.b3soi.devices {
            if dev.charges_suppressed() {
                continue;
            }
            if dev.model.cap_mod != 2 && dev.model.cap_mod != 3 {
                return Err(Self::unsupported_b3soi_capmod_error(
                    analysis,
                    "B3SOIDD",
                    &dev.name,
                    dev.model.cap_mod,
                    "CAPMOD=2 or 3",
                ));
            }
        }
        for dev in &circuit.b3soi_pd.devices {
            if dev.charges_suppressed() {
                continue;
            }
            if dev.model.cap_mod != 2 && dev.model.cap_mod != 3 {
                return Err(Self::unsupported_b3soi_capmod_error(
                    analysis,
                    "B3SOIPD",
                    &dev.name,
                    dev.model.cap_mod,
                    "CAPMOD=2 or 3",
                ));
            }
        }
        Ok(())
    }

    pub(crate) fn ensure_supported_dynamic_charges(
        circuit: &crate::CircuitData,
        analysis: &str,
    ) -> Result<(), SimulationError> {
        Self::ensure_supported_bsim4_dynamic_charges(circuit, analysis)?;
        Self::ensure_supported_b3soi_dynamic_charges(circuit, analysis)?;
        Self::ensure_supported_xyce_memristor_small_signal(circuit, analysis)
    }

    pub(crate) fn ensure_supported_ac_dynamic_charges(
        circuit: &crate::CircuitData,
    ) -> Result<(), SimulationError> {
        Self::ensure_supported_bsim4_dynamic_charges(circuit, "AC")?;
        Self::ensure_supported_b3soi_dynamic_charges(circuit, "AC")?;
        Self::ensure_supported_xyce_memristor_small_signal(circuit, "AC")
    }

    pub(crate) fn ensure_supported_transient_dynamic_charges(
        circuit: &crate::CircuitData,
    ) -> Result<(), SimulationError> {
        Self::ensure_supported_bsim4_dynamic_charges(circuit, "Transient")?;
        Self::ensure_supported_b3soi_dynamic_charges(circuit, "Transient")
    }

    pub(in crate::engine) fn ensure_supported_xyce_memristor_small_signal(
        circuit: &crate::CircuitData,
        analysis: &str,
    ) -> Result<(), SimulationError> {
        if let Some(device) = circuit.xyce_memristors.first() {
            let contract = if analysis.eq_ignore_ascii_case("PSS") {
                "periodic dynamic-state formulation"
            } else {
                "small-signal dynamic-state linearization"
            };
            return Err(SimulationError::Circuit(format!(
                "{analysis} analysis for native Xyce {} memristor '{}' remains fail-closed until its {contract} is validated against an authoritative oracle; DC and transient are supported",
                device.device.family_name(),
                device.name
            )));
        }
        Ok(())
    }

    /// Node names a probe string may refer to, in the order they are tried.
    ///
    /// Frontends resolving a user-typed probe (`V(out)`, `v(x1.n3)`) need the
    /// same candidate list the engine uses, so that a miss can be reported
    /// against what was actually searched.
    pub fn node_lookup_candidates(netlist: &Netlist, node_name: &str) -> Vec<String> {
        Self::node_lookup_candidates_in(&InstanceBodies::new(netlist), node_name)
    }

    pub(super) fn node_lookup_candidates_in(
        bodies: &InstanceBodies<'_>,
        node_name: &str,
    ) -> Vec<String> {
        let canonical = bodies.netlist().ground_policy().canonical_node(node_name);
        if canonical == "0" {
            return vec![canonical.to_string()];
        }
        let mut candidates = Vec::new();
        Self::push_unique_node_lookup_candidate(&mut candidates, node_name.to_string());

        let normalized = Self::normalize_hierarchical_node_name(node_name).replace(':', ".");
        Self::push_unique_node_lookup_candidate(&mut candidates, normalized);

        if let Some(resolved) = Self::resolve_hierarchical_node_name_in(bodies, node_name) {
            Self::push_unique_node_lookup_candidate(&mut candidates, resolved);
        }

        candidates
    }

    /// Resolve a hierarchical probe name against a flattened netlist.
    ///
    /// Returns the flattened node name, or `None` when nothing matches any
    /// candidate from [`Self::node_lookup_candidates`].
    pub fn resolve_hierarchical_node_name(netlist: &Netlist, node_name: &str) -> Option<String> {
        Self::resolve_hierarchical_node_name_in(&InstanceBodies::new(netlist), node_name)
    }

    /// [`Self::resolve_hierarchical_node_name`] for a caller that looks up
    /// many names in one deck.
    pub(super) fn resolve_hierarchical_node_name_in(
        bodies: &InstanceBodies<'_>,
        node_name: &str,
    ) -> Option<String> {
        let normalized = Self::normalize_hierarchical_node_name(node_name);
        Self::resolve_hierarchical_node_name_with_delimiter(bodies, &normalized, ':').or_else(
            || Self::resolve_hierarchical_node_name_with_delimiter(bodies, &normalized, '.'),
        )
    }

    fn resolve_hierarchical_node_name_with_delimiter(
        bodies: &InstanceBodies<'_>,
        normalized: &str,
        delimiter: char,
    ) -> Option<String> {
        let parts = normalized.split(delimiter).collect::<Vec<_>>();
        if parts.len() < 2 {
            return None;
        }
        let delimiter = delimiter.to_string();

        for instance_count in (1..parts.len()).rev() {
            if parts[..instance_count].iter().any(|part| part.is_empty()) {
                continue;
            }

            let local_node = parts[instance_count..].join(&delimiter);
            if local_node.is_empty() {
                continue;
            }

            if let Some(resolved) =
                Self::resolve_hierarchical_node_parts(bodies, &parts[..instance_count], &local_node)
            {
                return Some(resolved);
            }
        }

        None
    }

    fn resolve_hierarchical_node_parts(
        bodies: &InstanceBodies<'_>,
        instance_names: &[&str],
        local_node: &str,
    ) -> Option<String> {
        let netlist = bodies.netlist();
        let root_subcircuits = netlist.subcircuits.as_slice();
        let mut around: Option<&SubcircuitDef> = None;
        let mut prefix = String::new();
        let mut node_map: HashMap<String, String> = HashMap::new();

        for instance_name in instance_names {
            let instance = match around {
                None => Cow::Borrowed(bodies.top_level_instance(instance_name)?),
                Some(subckt) => bodies.elements(&prefix, subckt).find(|element| {
                    element.name.eq_ignore_ascii_case(instance_name)
                        && matches!(element.kind, ElementKind::Subcircuit { .. })
                })?,
            };
            let ElementKind::Subcircuit { subckt_name, .. } = &instance.kind else {
                return None;
            };
            let subcircuits = around.map_or(root_subcircuits, |subckt| &subckt.nested_subcircuits);
            let subckt = Self::find_subcircuit_definition(subcircuits, subckt_name)
                .or_else(|| Self::find_subcircuit_definition(root_subcircuits, subckt_name))?;

            let mut child_node_map = HashMap::new();
            for (port, external_node) in subckt.ports.iter().zip(instance.nodes.iter()) {
                child_node_map.insert(
                    Self::normalize_hierarchical_node_name(port),
                    Self::remap_hierarchical_node_name(
                        external_node,
                        &prefix,
                        &node_map,
                        &netlist.global_nodes,
                    ),
                );
            }

            prefix = if prefix.is_empty() {
                instance.name.clone()
            } else {
                format!("{}.{}", prefix, instance.name)
            };
            node_map = child_node_map;
            around = Some(subckt);
        }

        Some(Self::remap_hierarchical_node_name(
            local_node,
            &prefix,
            &node_map,
            &netlist.global_nodes,
        ))
    }

    fn startup_node_id(
        bodies: &InstanceBodies<'_>,
        circuit: &crate::CircuitData,
        node_name: &str,
    ) -> Option<usize> {
        // The first candidate is the name as it is written, which most
        // startup cards spell as the circuit does. The others take a walk
        // down the hierarchy.
        let ground_policy = bodies.netlist().ground_policy();
        if ground_policy.canonical_node(node_name) != "0"
            && let Some(node) = circuit.get_node_by_name(node_name)
        {
            return Some(node);
        }
        Self::node_lookup_candidates_in(bodies, node_name)
            .into_iter()
            .find_map(|candidate| circuit.get_node_by_name(&candidate))
    }

    fn push_unique_node_lookup_candidate(candidates: &mut Vec<String>, candidate: String) {
        if !candidates
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(&candidate))
        {
            candidates.push(candidate);
        }
    }

    fn normalize_hierarchical_node_name(node_name: &str) -> String {
        node_name
            .chars()
            .filter(|ch| !ch.is_whitespace())
            .collect::<String>()
            .to_ascii_lowercase()
    }

    fn find_subcircuit_definition<'a>(
        subcircuits: &'a [SubcircuitDef],
        name: &str,
    ) -> Option<&'a SubcircuitDef> {
        for subckt in subcircuits {
            if subckt.name.eq_ignore_ascii_case(name) {
                return Some(subckt);
            }
            if let Some(nested) = Self::find_subcircuit_definition(&subckt.nested_subcircuits, name)
            {
                return Some(nested);
            }
        }
        None
    }

    fn remap_hierarchical_node_name(
        node: &str,
        prefix: &str,
        node_map: &HashMap<String, String>,
        global_nodes: &HashSet<String>,
    ) -> String {
        if node == "0" {
            return "0".to_string();
        }

        if global_nodes.contains(&node.to_ascii_uppercase()) {
            return node.to_string();
        }

        if let Some(mapped) = node_map.get(&Self::normalize_hierarchical_node_name(node)) {
            return mapped.clone();
        }

        if prefix.is_empty() {
            node.to_string()
        } else {
            format!("{prefix}.{node}")
        }
    }
}

#[cfg(test)]
mod convergence_quality_tests {
    use super::*;

    const DIVIDER: &str = "divider\nV1 1 0 10\nR1 1 0 1k\n.OP\n.end\n";

    #[test]
    fn a_well_behaved_deck_reports_clean_convergence() {
        let netlist = Netlist::parse(DIVIDER).expect("deck parses");
        let engine = Engine::new(SimulationConfig::default());
        engine.run_dc_op(&netlist).expect("divider solves");

        let quality = engine.convergence_quality();
        assert_eq!(
            (
                quality.force_accepted_points,
                quality.gmin_stepping_count,
                quality.source_stepping_count,
            ),
            (0, 0, 0),
            "a linear divider needs no convergence aids"
        );
    }

    /// The analyses do not run on the engine the caller holds — every entry
    /// point rebuilds a resolved engine from the deck's `.OPTIONS`. If that
    /// engine does not share the metrics handle, everything it records is
    /// dropped with the temporary and this feature reports a clean run no
    /// matter what the solver did.
    #[test]
    fn the_resolved_engine_records_into_the_callers_metrics() {
        let netlist = Netlist::parse(DIVIDER).expect("deck parses");
        let engine = Engine::new(SimulationConfig::default());
        let resolved = engine.resolved_for_netlist(&netlist);

        resolved.record_convergence(|quality| quality.record_force_accept(7));

        let quality = engine.convergence_quality();
        assert_eq!(
            quality.force_accepted_points, 1,
            "the resolved engine must record into the caller's metrics"
        );
        assert_eq!(quality.force_accepted_indices, vec![7]);
    }

    #[test]
    fn each_analysis_starts_from_a_clean_slate() {
        let netlist = Netlist::parse(DIVIDER).expect("deck parses");
        let engine = Engine::new(SimulationConfig::default());

        engine.record_convergence(|quality| quality.record_gmin_stepping());
        assert_eq!(engine.convergence_quality().gmin_stepping_count, 1);

        engine.run_dc_op(&netlist).expect("divider solves");
        assert_eq!(
            engine.convergence_quality().gmin_stepping_count,
            0,
            "metrics describe one run, so an analysis must clear the previous one"
        );
    }

    #[test]
    fn recorded_aids_are_counted_for_the_caller() {
        let engine = Engine::new(SimulationConfig::default());
        engine.record_convergence(|quality| {
            quality.record_gmin_stepping();
            quality.record_force_accept(3);
            quality.record_timestep_reduction();
        });

        let quality = engine.convergence_quality();
        assert_eq!(quality.gmin_stepping_count, 1);
        assert_eq!(quality.force_accepted_points, 1);
        assert_eq!(quality.force_accepted_indices, vec![3]);
        assert_eq!(quality.timestep_reductions, 1);
    }

    /// A step rejected on truncation error is an LTE rejection as well as a
    /// timestep reduction, on the ngspice charge-truncation arm and on the
    /// Xyce voltage-estimate arm alike.
    ///
    /// The sine comes from a behavioral source. A SIN source is resolved
    /// finely enough whatever TSTEP says, so truncation never rejects a step
    /// on it; the behavioral source carries the same waveform uncapped.
    #[test]
    fn truncation_rejects_are_counted_as_lte_rejections() {
        use crate::numerics::integration::TransientLteReference;

        let netlist = Netlist::parse(
            "rc sine\nB1 in 0 V=sin(2*pi*100meg*time)\nR1 in out 1k\nC1 out 0 1p\n.end\n",
        )
        .expect("deck parses");
        for reference in [None, Some(TransientLteReference::PointGlobal)] {
            let config = SimulationConfig {
                transient_lte_reference: reference,
                ..SimulationConfig::default()
            };
            let engine = Engine::new(config);
            engine
                .run_tran(&netlist, 50.0e-9, 10.0e-9)
                .expect("the RC solves");

            let quality = engine.convergence_quality();
            assert!(quality.lte_rejections > 0, "{reference:?}: {quality:?}");
            assert!(
                quality.lte_rejections <= quality.timestep_reductions,
                "{reference:?}: every LTE rejection is a timestep reduction: {quality:?}"
            );
        }
    }
}

/// Memory one frequency-sweep worker holds per circuit device: its copy of the
/// device and the device's share of the factorization.
#[cfg(feature = "parallel")]
const FREQUENCY_WORKER_BYTES_PER_DEVICE: usize = 4096;

/// Memory all frequency-sweep workers together may claim before a sweep stops
/// adding them.
#[cfg(feature = "parallel")]
const FREQUENCY_WORKER_BUDGET_BYTES: usize = 512 << 20;

/// How many frequency-sweep workers fit the worker memory budget.
#[cfg(feature = "parallel")]
fn frequency_workers_within_budget(devices: usize) -> usize {
    let worker_bytes = devices
        .max(1)
        .saturating_mul(FREQUENCY_WORKER_BYTES_PER_DEVICE);
    (FREQUENCY_WORKER_BUDGET_BYTES / worker_bytes).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "parallel")]
    #[test]
    fn frequency_workers_are_limited_only_for_large_circuits() {
        assert_eq!(super::frequency_workers_within_budget(30_000), 4);
        assert_eq!(super::frequency_workers_within_budget(200_000), 1);
        assert!(super::frequency_workers_within_budget(5_000) >= 26);
        assert!(super::frequency_workers_within_budget(0) >= 64);
    }

    #[test]
    fn hierarchical_node_lookup_resolves_nested_subcircuit_port() {
        let netlist = Netlist::parse(
            "\
nested hierarchical lookup
X2 4 5 IC_SubSubckt
.SUBCKT IC_Subckt in out
R1 in mid 10
C1 mid out 1u
.ENDS
.SUBCKT IC_SubSubckt in out
R1 in a 1
X1 a b IC_Subckt
R2 b out 1
.ENDS
.END
",
        )
        .expect("test deck parses");

        let resolved = Engine::resolve_hierarchical_node_name(&netlist, "X2:X1:out")
            .expect("hierarchical node resolves");

        assert_eq!(resolved.to_ascii_lowercase(), "x2.b");
    }

    #[test]
    fn hierarchical_node_lookup_resolves_dot_delimited_subcircuit_port() {
        let netlist = Netlist::parse(
            "\
dot-delimited hierarchical lookup
X2 4 5 IC_Subckt
.SUBCKT IC_Subckt in out
R1 in mid 10
C1 mid out 1u
.ENDS
.END
",
        )
        .expect("test deck parses");

        let resolved = Engine::resolve_hierarchical_node_name(&netlist, "X2.out")
            .expect("dot-delimited hierarchical node resolves");

        assert_eq!(resolved, "5");
    }

    #[test]
    fn hierarchical_node_lookup_preserves_colon_suffix_local_nodes() {
        let netlist = Netlist::parse(
            "\
colon local node lookup
X1 2 0 sub1
.SUBCKT sub1 a b
V1 1: 0 1
V2 : 0 1
X2 3 0 sub2
.ENDS
.SUBCKT sub2 c d
V1 1: 0 1
V2 : 0 1
.ENDS
.END
",
        )
        .expect("test deck parses");

        assert_eq!(
            Engine::resolve_hierarchical_node_name(&netlist, "X1:1:")
                .expect("colon-suffix local node resolves"),
            "X1.1:"
        );
        assert_eq!(
            Engine::resolve_hierarchical_node_name(&netlist, "X1::")
                .expect("literal colon local node resolves"),
            "X1.:"
        );
        assert_eq!(
            Engine::resolve_hierarchical_node_name(&netlist, "X1:X2:1:")
                .expect("nested colon-suffix local node resolves"),
            "X1.X2.1:"
        );
        assert_eq!(
            Engine::resolve_hierarchical_node_name(&netlist, "X1:X2::")
                .expect("nested literal colon local node resolves"),
            "X1.X2.:"
        );
    }

    #[test]
    fn hierarchical_startup_directives_apply_to_flattened_node_ids() {
        let netlist = Netlist::parse(
            "\
hierarchical startup directives
V1 1 0 0
X2 1 2 IC_SubSubckt
RLOAD 2 0 1k
.NODESET V(X2:X1:out)=0.1
.IC V(X2:X1:out)=0.25
.SUBCKT IC_Subckt in out
R1 in mid 10
C1 mid out 1u
.ENDS
.SUBCKT IC_SubSubckt in out
R1 in a 1
X1 a b IC_Subckt
R2 b out 1
.ENDS
.END
",
        )
        .expect("test deck parses");
        let engine = Engine::default();
        let circuit = engine.build_circuit(&netlist).expect("circuit builds");
        let flattened_node = circuit
            .get_node_by_name("X2.B")
            .expect("flattened internal node exists");

        let ic_hints = engine.collect_initial_condition_hints(&netlist, &circuit);
        assert_eq!(
            ic_hints,
            vec![StartupVoltageConstraint {
                positive: flattened_node,
                negative: 0,
                voltage: 0.25,
            }]
        );

        let voltage_hints = engine.collect_node_voltage_hints(&netlist, &circuit);
        assert_eq!(
            voltage_hints.constraints,
            vec![StartupVoltageConstraint {
                positive: flattened_node,
                negative: 0,
                voltage: 0.25,
            }]
        );
    }

    /// A latch whose held Newton cycles: the nodeset on its internal node
    /// still names its state, for the DC and the transient operating point
    /// (ngspice-46: V(q) = -0.999999 for both, through dynamic GMIN
    /// stepping, 341 iterations). It came out 0, the symmetric point.
    #[test]
    fn a_nodeset_picks_the_latch_state_its_held_newton_cannot_settle() {
        const LATCH: &str = "\
latch nodeset
.subckt latch q qb
Ga 0 q value={tanh(10*V(qb))}
Ra q 0 1
Gb 0 qb value={tanh(10*V(q))}
Rb qb 0 1
Ri q qi 1
Ci qi 0 1p
.ends
X1 q qb latch
Rl q 0 1meg
.nodeset V(x1.qi)=-1
";
        let expected = -10.0_f64.tanh() * (1.0e6 / (1.0e6 + 1.0));
        let netlist = Netlist::parse(&format!("{LATCH}.op\n.end\n")).expect("deck parses");
        let op = Engine::default()
            .run_dc_op(&netlist)
            .expect("operating point");
        let q = op.try_voltage_named("q").expect("V(q)");
        assert!(
            (q - expected).abs() < 1e-6,
            "DC V(q) = {q}, ngspice -0.999999"
        );

        let netlist = Netlist::parse(&format!("{LATCH}.tran 1n 2n\n.end\n")).expect("deck parses");
        let tran = Engine::default()
            .run_tran(&netlist, 2e-9, 1e-9)
            .expect("transient");
        let q = tran.try_voltage_waveform_named("q").expect("V(q)")[0];
        assert!(
            (q - expected).abs() < 1e-6,
            "transient V(q) at 0 = {q}, ngspice -0.999999"
        );
    }

    /// The startup-directive scope is a cache, so the hints it serves must be
    /// the ones a cold collector computes — including for a second netlist
    /// that happens to be elaborated inside the scope of the first.
    #[test]
    fn a_startup_directive_scope_serves_the_hints_a_cold_collector_computes() {
        fn deck(voltage: &str) -> Netlist {
            Netlist::parse(&format!(
                "\
scoped startup directive cache
V1 1 0 0
X2 1 2 IC_Subckt
RLOAD 2 0 1k
.IC V(X2:mid)={voltage}
.SUBCKT IC_Subckt in out
R1 in mid 10
C1 mid out 1u
.ENDS
.END
"
            ))
            .expect("test deck parses")
        }

        let engine = Engine::default();
        let netlist = deck("0.25");
        let circuit = engine.build_circuit(&netlist).expect("circuit builds");
        let cold = engine.collect_initial_condition_hints(&netlist, &circuit);
        assert_eq!(cold.len(), 1, "the deck authors one hierarchical .IC");

        let other = deck("0.75");
        let other_circuit = engine.build_circuit(&other).expect("circuit builds");
        let other_cold = engine.collect_initial_condition_hints(&other, &other_circuit);
        assert_ne!(cold, other_cold, "the two decks force different voltages");

        let outer = engine.startup_directive_scope(&netlist);
        assert_eq!(
            engine.collect_initial_condition_hints(&netlist, &circuit),
            cold
        );
        // A netlist the open scope does not name is collected from scratch
        // rather than served the cached entry.
        assert_eq!(
            engine.collect_initial_condition_hints(&other, &other_circuit),
            other_cold
        );
        {
            let _inner = engine.startup_directive_scope(&other);
            assert_eq!(
                engine.collect_initial_condition_hints(&other, &other_circuit),
                other_cold
            );
            assert_eq!(
                engine.collect_initial_condition_hints(&netlist, &circuit),
                cold
            );
        }
        // The inner scope restored the outer entry rather than clearing it.
        assert_eq!(
            engine.collect_initial_condition_hints(&netlist, &circuit),
            cold
        );
        drop(outer);
        assert_eq!(
            engine.collect_initial_condition_hints(&netlist, &circuit),
            cold
        );
    }

    #[test]
    fn dot_delimited_subcircuit_port_initial_condition_targets_connected_node() {
        let netlist = Netlist::parse(
            "\
dot-delimited hierarchical startup directive
V1 1 0 0
X2 1 3 RC
CLOAD 3 0 1u
.IC V(X2.B)=0.5
.SUBCKT RC a b
R1 a mid 10
C1 mid b 1u
.ENDS
.END
",
        )
        .expect("test deck parses");
        let engine = Engine::default();
        let circuit = engine.build_circuit(&netlist).expect("circuit builds");
        let connected_node = circuit
            .get_node_by_name("3")
            .expect("connected top-level node exists");

        let ic_hints = engine.collect_initial_condition_hints(&netlist, &circuit);
        assert_eq!(
            ic_hints,
            vec![StartupVoltageConstraint {
                positive: connected_node,
                negative: 0,
                voltage: 0.5,
            }]
        );
    }

    #[test]
    fn infallible_hint_collectors_never_apply_failed_startup_validation() {
        let mut netlist = Netlist::parse(
            "invalid startup hints\n\
             V1 1 0 1\n\
             .IC V(1)=0.25\n\
             .NODESET V(1)=0.75\n\
             .OP\n\
             .END\n",
        )
        .expect("default/ngspice mode permits both startup modes");
        let engine = Engine::default();
        let circuit = engine
            .build_circuit(&netlist)
            .expect("permissive-mode circuit builds");
        netlist
            .params
            .set_expression_dialect(crate::config::ExpressionDialect::Xyce);

        assert!(
            engine
                .collect_initial_condition_hints(&netlist, &circuit)
                .is_empty()
        );
        assert!(
            engine
                .collect_node_voltage_hints(&netlist, &circuit)
                .constraints
                .is_empty()
        );
    }
}

impl Default for Engine {
    fn default() -> Self {
        Self::new(SimulationConfig::default())
    }
}

impl Engine {
    fn scoped_startup_directives(
        netlist: &Netlist,
    ) -> (
        Vec<crate::netlist::InitialCondition>,
        Vec<crate::netlist::NodeSet>,
    ) {
        // Only a subcircuit's own `.IC` and `.NODESET` cards are scoped, so a
        // deck that instances none with one has nothing to expand for.
        if !netlist.has_scoped_startup_entries() {
            return (Vec::new(), Vec::new());
        }

        match crate::netlist::flatten_netlist_with_models(netlist) {
            Ok(flattened) => (
                flattened.scoped_initial_conditions,
                flattened.scoped_node_sets,
            ),
            Err(error) => {
                log::debug!(
                    "could not collect scoped startup directives from flattened netlist: {error}"
                );
                (Vec::new(), Vec::new())
            }
        }
    }

    fn raw_startup_constraints<T>(
        netlist: &Netlist,
        circuit: &crate::CircuitData,
        entries: impl IntoIterator<Item = T>,
        terminals: impl Fn(T) -> (String, Option<String>, Value),
    ) -> Vec<StartupVoltageConstraint> {
        let bodies = InstanceBodies::new(netlist);
        entries
            .into_iter()
            .filter_map(|entry| {
                let (positive, negative, voltage) = terminals(entry);
                if !voltage.is_finite() {
                    return None;
                }
                let positive = Self::startup_node_id(&bodies, circuit, &positive)?;
                let negative = match negative {
                    Some(negative) => Self::startup_node_id(&bodies, circuit, &negative)?,
                    None => 0,
                };
                (positive <= circuit.num_nodes() && negative <= circuit.num_nodes()).then_some(
                    StartupVoltageConstraint {
                        positive,
                        negative,
                        voltage,
                    },
                )
            })
            .collect()
    }

    /// Reduce a consistent difference-constraint graph to a deterministic
    /// full-rank star forest. Ground is the root when present, else a node the
    /// build holds at a fixed voltage; otherwise the lowest node id owns the
    /// component common mode and retains its physical KCL equation during
    /// constrained startup.
    fn reduce_startup_constraints(
        constraints: &[StartupVoltageConstraint],
        circuit: &crate::CircuitData,
    ) -> Vec<StartupVoltageConstraint> {
        let mut reduced = Vec::new();
        Self::visit_startup_components(constraints, |component| {
            let (root, root_potential) = Self::tied_node_of(component, circuit)
                .map_or(component[0], |(node, potential, _)| (node, potential));
            for &(node, potential) in component {
                if node != root {
                    reduced.push(StartupVoltageConstraint {
                        positive: node,
                        negative: root,
                        voltage: potential - root_potential,
                    });
                }
            }
        });
        reduced
    }

    /// The node of a startup component, not joined to ground, that the build
    /// holds at a fixed voltage: its potential in the component and the
    /// voltage it is held at.
    fn tied_node_of(
        component: &[(usize, Value)],
        circuit: &crate::CircuitData,
    ) -> Option<(usize, Value, Value)> {
        let ties = circuit.part_ties();
        if ties.is_empty() || component[0].0 == 0 {
            return None;
        }
        component.iter().find_map(|&(node, potential)| {
            let tie = ties.iter().find(|tie| tie.node == node)?;
            Some((node, potential, tie.level))
        })
    }

    /// Compute relative potentials once per connected component. A startup
    /// bias solve keeps one KCL row. UIC instead supplies the common mode.
    pub(in crate::engine) fn visit_startup_components(
        constraints: &[StartupVoltageConstraint],
        mut visit: impl FnMut(&[(usize, Value)]),
    ) {
        let mut graph = HashMap::<usize, Vec<(usize, Value)>>::new();
        for constraint in constraints {
            graph
                .entry(constraint.negative)
                .or_default()
                .push((constraint.positive, constraint.voltage));
            graph
                .entry(constraint.positive)
                .or_default()
                .push((constraint.negative, -constraint.voltage));
        }
        let mut remaining = graph.keys().copied().collect::<Vec<_>>();
        remaining.sort_unstable();
        let mut visited = HashSet::new();
        for first in remaining {
            if !visited.insert(first) {
                continue;
            }
            let mut component = vec![(first, 0.0)];
            let mut pending = std::collections::VecDeque::from([(first, 0.0)]);
            while let Some((node, potential)) = pending.pop_front() {
                for &(target, delta) in graph.get(&node).into_iter().flatten() {
                    if visited.insert(target) {
                        let target_potential = potential + delta;
                        component.push((target, target_potential));
                        pending.push_back((target, target_potential));
                    }
                }
            }
            component.sort_unstable_by_key(|(node, _)| *node);
            visit(&component);
        }
    }

    pub(super) fn initial_condition_constraints(
        netlist: &Netlist,
        circuit: &crate::CircuitData,
        scoped: &[crate::netlist::InitialCondition],
    ) -> Vec<StartupVoltageConstraint> {
        if netlist.initial_conditions.is_empty() && scoped.is_empty() {
            return Vec::new();
        }
        Self::raw_startup_constraints(
            netlist,
            circuit,
            netlist.initial_conditions.iter().chain(scoped.iter()),
            |entry| (entry.node.clone(), entry.reference.clone(), entry.voltage),
        )
    }

    /// Collect node-voltage hints and model-defined nodeset requirements.
    ///
    /// .IC entries override .NODESET entries for the same node.
    pub(crate) fn collect_node_voltage_hints(
        &self,
        netlist: &Netlist,
        circuit: &crate::CircuitData,
    ) -> StartupVoltageHints {
        let model_nodesets = circuit.veriloga_requires_nodeset_phase();
        let entry = self.startup_directives(netlist);
        let Some(directives) = entry.hints(netlist) else {
            return StartupVoltageHints {
                has_nodesets: model_nodesets,
                ..Default::default()
            };
        };
        let StartupDirectives {
            netlist,
            scoped_initial_conditions,
            scoped_node_sets,
        } = directives;
        let initial_conditions =
            Self::initial_condition_constraints(netlist, circuit, scoped_initial_conditions);
        let ic_nodes = initial_conditions
            .iter()
            .flat_map(|constraint| [constraint.positive, constraint.negative])
            .filter(|&node| node != 0)
            .collect::<HashSet<_>>();
        let mut combined = Self::raw_startup_constraints(
            netlist,
            circuit,
            netlist.node_sets.iter().chain(scoped_node_sets.iter()),
            |entry| (entry.node.clone(), entry.reference.clone(), entry.voltage),
        );
        // `.IC` owns every component node it names; a `.NODESET` involving
        // one of those nodes must not reintroduce a contradictory weaker hint.
        combined.retain(|constraint| {
            !ic_nodes.contains(&constraint.positive)
                && (constraint.negative == 0 || !ic_nodes.contains(&constraint.negative))
        });
        let has_nodesets = combined
            .iter()
            .any(|constraint| constraint.positive != constraint.negative);
        combined.extend(initial_conditions);
        StartupVoltageHints {
            constraints: Self::reduce_startup_constraints(&combined, circuit),
            has_nodesets: has_nodesets || model_nodesets,
        }
    }

    /// Collect node-voltage initial conditions from .IC directives only.
    pub(crate) fn collect_initial_condition_hints(
        &self,
        netlist: &Netlist,
        circuit: &crate::CircuitData,
    ) -> Vec<StartupVoltageConstraint> {
        let entry = self.startup_directives(netlist);
        let Some(directives) = entry.hints(netlist) else {
            return Vec::new();
        };
        Self::reduce_startup_constraints(
            &Self::initial_condition_constraints(
                directives.netlist,
                circuit,
                directives.scoped_initial_conditions,
            ),
            circuit,
        )
    }

    /// The node groups `netlist`'s floating `.IC` and `.NODESET` cards hold
    /// together, each led by the node its voltages are measured from; see
    /// [`crate::CircuitData::floating_startup_groups`]. Only a card that names
    /// a reference node can float, so a deck without one returns at once.
    pub(crate) fn floating_startup_groups(
        &self,
        netlist: &Netlist,
        circuit: &crate::CircuitData,
    ) -> Vec<Vec<usize>> {
        if !Self::names_a_startup_reference(netlist) {
            return Vec::new();
        }
        let mut groups = Vec::<Vec<usize>>::new();
        let mut group_of = HashMap::<usize, usize>::new();
        for constraint in self
            .collect_node_voltage_hints(netlist, circuit)
            .constraints
        {
            if constraint.negative == 0 {
                continue;
            }
            let group = *group_of.entry(constraint.negative).or_insert_with(|| {
                groups.push(vec![constraint.negative]);
                groups.len() - 1
            });
            groups[group].push(constraint.positive);
        }
        groups
    }

    fn names_a_startup_reference(netlist: &Netlist) -> bool {
        let names = |conditions: &[crate::netlist::InitialCondition],
                     sets: &[crate::netlist::NodeSet]| {
            conditions.iter().any(|entry| entry.reference.is_some())
                || sets.iter().any(|entry| entry.reference.is_some())
        };
        if names(&netlist.initial_conditions, &netlist.node_sets) {
            return true;
        }
        let mut definitions: Vec<_> = netlist.subcircuits.iter().collect();
        while let Some(definition) = definitions.pop() {
            if definition
                .body
                .cards()
                .any(|cards| names(&cards.initial_conditions, &cards.node_sets))
            {
                return true;
            }
            definitions.extend(&definition.nested_subcircuits);
        }
        false
    }

    /// Solve element voltages and authored node constraints together before
    /// constructing any UIC charge or integration history.
    pub(crate) fn apply_uic_voltages(
        &self,
        netlist: &Netlist,
        circuit: &crate::CircuitData,
        solution: &mut [Value],
        abort: &dyn crate::abort_signal::AbortSignal,
    ) -> Result<usize, SimulationError> {
        let mut constraints = self.collect_initial_condition_hints(netlist, circuit);
        let node_hints = constraints.len();
        let mut labels = vec![".IC"; node_hints];
        for (index, cap) in circuit.capacitors.stamps.iter().enumerate() {
            if let Some(voltage) = circuit.capacitors.ic[index] {
                constraints.push(StartupVoltageConstraint {
                    positive: cap.pp.row,
                    negative: cap.nn.row,
                    voltage,
                });
                labels.push(&circuit.capacitors.names[index]);
            }
        }
        let mut floating_nodes = None;
        let mut stacks = Vec::new();
        Self::visit_startup_components(&constraints, |component| {
            // Ground owns the common mode when present. For an unanchored
            // stack choose the first node by name, independent of which
            // element caused its matrix row to be allocated first. Retain
            // the original lowest-row convention for directive-only UIC. A
            // part the build ties to a fixed voltage is measured from there.
            let (mut root, mut offset) = component[0];
            let tied = Self::tied_node_of(component, circuit);
            if let Some((node, potential, _)) = tied {
                (root, offset) = (node, potential);
            } else if root != 0 && constraints.len() != node_hints {
                let (names, terminals) = floating_nodes.get_or_insert_with(|| {
                    let terminals = constraints[node_hints..]
                        .iter()
                        .flat_map(|edge| [edge.positive, edge.negative])
                        .collect::<HashSet<_>>();
                    (circuit.node_names_sorted(), terminals)
                });
                if component.iter().any(|(node, _)| terminals.contains(node)) {
                    for &(node, value) in &component[1..] {
                        if names.get(node - 1) < names.get(root - 1) {
                            (root, offset) = (node, value);
                        }
                    }
                    stacks.push((
                        root,
                        component.iter().map(|&(node, _)| node).collect::<Vec<_>>(),
                    ));
                }
            }
            let common = match tied {
                Some((_, _, level)) => level,
                None if root == 0 => 0.0,
                None => solution[root - 1],
            };
            for &(node, potential) in component {
                if node != 0 {
                    solution[node - 1] = common + (potential - offset);
                }
            }
        });
        // Omitted plates can store a floating stack's common mode or
        // extend an anchored stack. Settle both before seeding Q.
        if constraints.len() != node_hints && circuit.capacitors.ic.iter().any(Option::is_none) {
            if let Some((names, _)) = floating_nodes {
                stacks.sort_unstable_by_key(|(root, _)| names.get(*root - 1));
            }
            circuit.settle_uic_stacks(
                &stacks,
                constraints
                    .iter()
                    .flat_map(|edge| [edge.positive, edge.negative]),
                solution,
                self.config.resource_limits.max_result_values,
                abort,
            )?;
        }
        // A spanning tree assigns every potential, but every omitted cycle
        // edge must agree with that assignment before it can become history.
        let voltage = |node: usize| if node == 0 { 0.0 } else { solution[node - 1] };
        for (index, equation) in constraints.iter().enumerate() {
            let p = voltage(equation.positive);
            let n = voltage(equation.negative);
            let scale = p.abs().max(n.abs()).max(equation.voltage.abs());
            if !(p - n).is_finite()
                || !equation.voltage.is_finite()
                || (p - n - equation.voltage).abs() > 64.0 * Value::EPSILON * scale
            {
                let cycle = Self::startup_constraint_cycle(&constraints, index)
                    .into_iter()
                    .map(|i| labels[i])
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(SimulationError::Circuit(format!(
                    "inconsistent UIC voltage constraints ({cycle}): {} requires {} V, other constraints imply {} V",
                    labels[index],
                    equation.voltage,
                    p - n
                )));
            }
        }
        Ok(node_hints)
    }

    /// Locate the conflicting path only for a failed startup. The remaining
    /// equations need not belong to the cycle and may be unrelated devices.
    pub(in crate::engine) fn startup_constraint_cycle(
        edges: &[StartupVoltageConstraint],
        conflict: usize,
    ) -> Vec<usize> {
        let bad = edges[conflict];
        let mut graph = HashMap::<usize, Vec<(usize, usize)>>::new();
        for (index, edge) in edges.iter().enumerate() {
            if index != conflict {
                graph
                    .entry(edge.positive)
                    .or_default()
                    .push((edge.negative, index));
                graph
                    .entry(edge.negative)
                    .or_default()
                    .push((edge.positive, index));
            }
        }
        let mut path = vec![conflict];
        let mut parent = HashMap::from([(bad.positive, (bad.positive, conflict))]);
        let mut pending = std::collections::VecDeque::from([bad.positive]);
        while let Some(mut node) = pending.pop_front() {
            if node == bad.negative {
                while node != bad.positive {
                    let (previous, edge) = parent[&node];
                    path.push(edge);
                    node = previous;
                }
                break;
            }
            for &(neighbor, index) in graph.get(&node).into_iter().flatten() {
                if let std::collections::hash_map::Entry::Vacant(entry) = parent.entry(neighbor) {
                    entry.insert((node, index));
                    pending.push_back(neighbor);
                }
            }
        }
        path
    }

    /// Solve the DC operating point with optional node-voltage hints.
    #[cfg(test)]
    pub(crate) fn solve_dc_operating_point(
        &self,
        netlist: &Netlist,
        circuit: &mut crate::CircuitData,
        matrix: &mut crate::solver::StaticMatrix,
    ) -> Result<Vec<Value>, SimulationError> {
        self.solve_dc_operating_point_with_abort(
            netlist,
            circuit,
            matrix,
            &crate::abort_signal::NoAbort,
        )
    }

    /// Solve the DC operating point with optional node-voltage hints and abort support.
    ///
    /// This is the bias seed every small-signal analysis starts from — AC,
    /// noise, pole-zero, STB, distortion, sensitivity, PSS — and none of them
    /// retries it, so a failure leaving here has the same status it has at the
    /// DC analysis boundary itself (see
    /// [`SimulationError::into_exhausted_circuit_error`]).
    pub(crate) fn solve_dc_operating_point_with_abort(
        &self,
        netlist: &Netlist,
        circuit: &mut crate::CircuitData,
        matrix: &mut crate::solver::StaticMatrix,
        abort: &dyn crate::abort_signal::AbortSignal,
    ) -> Result<Vec<Value>, SimulationError> {
        self.solve_dc_operating_point_with_startup_and_abort(
            netlist,
            circuit,
            matrix,
            DcOpStartup::Automatic { use_hints: true },
            abort,
        )
        .map_err(SimulationError::into_exhausted_circuit_error)
    }

    /// Every dialect but ngspice holds each `.IC` node through the operating
    /// point, the way its simulator does. ngspice reads `.IC` only for a
    /// transient: a 2 V divider of two 1k resistors with `.ic v(m)=0.3`
    /// prints V(m) = 1.
    ///
    /// QSPICE, which the default dialect follows, ties each `.IC` node through
    /// 1 mOhm to a source at its value ([`QSPICE_INITIAL_CONDITION_TIE`]): the
    /// divider prints 0.3000014, and `V1 a 0 1; R1 a b R; .ic v(b)=0` prints
    /// V(b) = 1/(1 + 1000 R) for R from 1 mOhm (0.5) to 1 MegOhm. On a
    /// high-gain loop the tie shows: an integrator around a gain of 1e5 holds
    /// its output at 0.2 V, not 0. (LTspice ties through 2 mOhm: 0.3000028.)
    /// A `.IC` between two nodes, which neither was measured on, keeps the
    /// exact hold.
    ///
    /// Xyce holds each `.IC` node at its value through every DC-mode solve:
    /// given `.IC`, its nonlinear solver augments the system with
    /// AugmentLinSys_IC (N_NLS_NOX_Interface.C:483-489 and 1602-1621), which
    /// zeroes the node's residual and replaces its Jacobian row with a unit
    /// diagonal (N_NLS_NOX_AugmentLinSys_IC.C:98-164), so the node keeps the
    /// value written into the starting vector. A `.IC` that names no node of
    /// the circuit holds nothing, as in Xyce, which augments only once it
    /// found one (`found > 0`).
    ///
    /// The held operating point is still a DC operating point to a
    /// Verilog-A model, as in Spectre: `analysis("dc")` and
    /// `analysis("static")` hold, `analysis("ic")` does not, and the `"ic"`
    /// initial and final steps do not fire. Only the forced `.IC` operating
    /// point that precedes a transient carries the `"ic"` identity.
    pub(in crate::engine) fn dialect_dc_op_startup<'a>(
        &self,
        netlist: &Netlist,
        circuit: &crate::CircuitData,
        startup: DcOpStartup<'a>,
    ) -> DcOpStartup<'a> {
        let tie_conductance = match self.config.spice_dialect {
            super::SpiceDialect::Ngspice => return startup,
            super::SpiceDialect::Xyce => None,
            super::SpiceDialect::BestAvailable => Some(QSPICE_INITIAL_CONDITION_TIE),
        };
        if matches!(startup, DcOpStartup::Automatic { use_hints: true })
            && !self
                .collect_initial_condition_hints(netlist, circuit)
                .is_empty()
        {
            DcOpStartup::HoldInitialConditions { tie_conductance }
        } else {
            startup
        }
    }

    pub(in crate::engine) fn solve_dc_operating_point_with_startup_and_abort(
        &self,
        netlist: &Netlist,
        circuit: &mut crate::CircuitData,
        matrix: &mut crate::solver::StaticMatrix,
        startup: DcOpStartup<'_>,
        abort: &dyn crate::abort_signal::AbortSignal,
    ) -> Result<Vec<Value>, SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        // Every DC point renders its XSPICE warnings at t = 0, so the de-dup
        // key cannot separate two of them. Starting each solve from silence is
        // what keeps it a per-point suppression.
        circuit.clear_xspice_evaluation_warning();
        let holds_initial_conditions = matches!(
            startup,
            DcOpStartup::ForceInitialConditions | DcOpStartup::HoldInitialConditions { .. }
        );
        if !holds_initial_conditions {
            self.ensure_dc_paths_to_ground(circuit)?;
        }
        let mut solution = match self.solve_dc_startup(netlist, circuit, matrix, startup, abort) {
            Ok(solution) => solution,
            Err(error) => {
                self.solve_with_logic_levels(circuit, matrix, error, abort, |circuit, matrix| {
                    self.solve_dc_startup(netlist, circuit, matrix, startup, abort)
                })?
            }
        };
        // A solve that holds the `.IC` nodes deliberately replaces their
        // authored KCL rows with ideal voltage constraints. It is a
        // constrained state, not a physical unconstrained DC equilibrium, so
        // reconstructing ordinary DC KCL here would apply the wrong equation
        // contract.
        if !holds_initial_conditions {
            self.settle_and_check_dc_solution(circuit, matrix, &mut solution, abort)?;
        }
        self.settle_simprobes(
            circuit,
            matrix,
            &mut solution,
            Self::try_observe_dc_operating_point,
            |circuit, matrix, from| {
                // The nodes a startup holds stay held; any other solve goes on
                // from the solution it has.
                let next = if holds_initial_conditions {
                    startup
                } else {
                    DcOpStartup::PreviousSolution(from)
                };
                let mut solution =
                    match self.solve_dc_startup(netlist, circuit, matrix, next, abort) {
                        Err(_) if !holds_initial_conditions && !abort.is_aborted() => {
                            self.solve_dc_startup(netlist, circuit, matrix, startup, abort)?
                        }
                        solved => solved?,
                    };
                if !holds_initial_conditions {
                    self.settle_and_check_dc_solution(circuit, matrix, &mut solution, abort)?;
                }
                Ok(solution)
            },
        )?;
        Ok(solution)
    }

    /// The solve [`Self::solve_dc_operating_point_with_startup_and_abort`]
    /// takes from `startup`.
    pub(in crate::engine) fn solve_dc_startup(
        &self,
        netlist: &Netlist,
        circuit: &mut crate::CircuitData,
        matrix: &mut crate::solver::StaticMatrix,
        startup: DcOpStartup<'_>,
        abort: &dyn crate::abort_signal::AbortSignal,
    ) -> Result<Vec<Value>, SimulationError> {
        match startup {
            DcOpStartup::ForceInitialConditions => {
                let hints = self.collect_initial_condition_hints(netlist, circuit);
                if hints.is_empty() {
                    return Err(SimulationError::Circuit(
                        "forced .IC operating point requires at least one valid .IC node voltage"
                            .to_owned(),
                    ));
                }
                let seed = vec![0.0; circuit.matrix_size()];
                self.solve_nonlinear_dc_startup_with_constraints_and_abort(
                    circuit, matrix, &seed, &hints, abort,
                )
            }
            DcOpStartup::HoldInitialConditions { tie_conductance } => {
                let initial_conditions = self.collect_initial_condition_hints(netlist, circuit);
                let hints = self.collect_node_voltage_hints(netlist, circuit);
                self.solve_nonlinear_holding_initial_conditions_and_abort(
                    circuit,
                    matrix,
                    &initial_conditions,
                    &hints,
                    tie_conductance,
                    abort,
                )
            }
            DcOpStartup::PreviousSolution(solution) => {
                if solution.len() != circuit.matrix_size()
                    || solution.iter().any(|value| !value.is_finite())
                {
                    return Err(SimulationError::Circuit(
                        "previous operating-point state is incompatible with the current circuit"
                            .to_owned(),
                    ));
                }
                if circuit.has_nonlinear_devices() || !circuit.generic_switches.is_empty() {
                    circuit.skip_operating_point_startup();
                    self.solve_nonlinear_with_guess_and_abort(
                        circuit,
                        matrix,
                        Some(solution),
                        abort,
                    )
                } else {
                    self.solve_linear_with_abort(circuit, matrix, abort)
                }
            }
            DcOpStartup::Zero => {
                if circuit.has_nonlinear_devices() || !circuit.generic_switches.is_empty() {
                    let seed = vec![0.0; circuit.matrix_size()];
                    self.solve_nonlinear_with_guess_and_abort(circuit, matrix, Some(&seed), abort)
                } else {
                    self.solve_linear_with_abort(circuit, matrix, abort)
                }
            }
            DcOpStartup::Automatic { use_hints } => {
                if circuit.has_nonlinear_devices() || !circuit.generic_switches.is_empty() {
                    let hints = if use_hints {
                        self.collect_node_voltage_hints(netlist, circuit)
                    } else {
                        StartupVoltageHints::default()
                    };
                    self.solve_nonlinear_with_node_hints_and_abort(circuit, matrix, &hints, abort)
                } else {
                    if abort.is_aborted() {
                        return Err(SimulationError::Aborted);
                    }
                    self.solve_linear_with_abort(circuit, matrix, abort)
                }
            }
        }
    }

    /// The matrix rows the initial conditions `constraints` hold.
    pub(in crate::engine) fn initial_condition_rows(
        constraints: &[StartupVoltageConstraint],
    ) -> Vec<usize> {
        constraints
            .iter()
            .flat_map(|constraint| [constraint.positive, constraint.negative])
            .filter_map(|node| node.checked_sub(1))
            .collect()
    }

    /// Refuse a current-driven floating component whose operating point the
    /// numerical conditioning shunt would invent rather than the circuit
    /// determine.
    ///
    /// This check belongs at the shared DC-solve boundary: operating-point,
    /// AC, noise, distortion, pole-zero, PSS, STB, sensitivity, and ordinary
    /// transient startup all pass through here. A `.TRAN ... UIC` run skips
    /// this boundary because it deliberately skips the operating point.
    ///
    /// Purely passive floating islands preserve historical SPICE behavior:
    /// construction reports their no-path warning and the solve may choose
    /// their irrelevant common mode. `.OPTIONS RSHUNT` is a physical escape
    /// hatch because it adds an author-sized path from every node to ground.
    pub(in crate::engine) fn ensure_dc_paths_to_ground(
        &self,
        circuit: &CircuitData,
    ) -> Result<(), SimulationError> {
        let floating =
            circuit.independent_dc_drive_nodes(self.current_abstol(), self.residual_reltol());
        self.ensure_named_dc_paths_to_ground(&floating)
    }

    /// Finalize a free bias before any observer consumes it. A hard IC
    /// replaces KCL and deliberately bypasses this unconstrained contract.
    pub(in crate::engine) fn settle_and_check_dc_solution(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut crate::solver::StaticMatrix,
        solution: &mut [Value],
        abort: &dyn crate::abort_signal::AbortSignal,
    ) -> Result<(), SimulationError> {
        if !circuit.dc_floating_component_nodes.is_empty() && !circuit.capacitors.is_empty() {
            // The ordinary sweep already polls at the solve and before
            // publication. Poll again only when entering a charge solve.
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            self.settle_bias_charge(circuit, matrix, solution, &[], None, abort)?;
        }
        self.ensure_solved_dc_paths_to_ground(circuit, matrix, solution)?;
        circuit.verify_dc_link_currents(solution, self.current_abstol())
    }

    pub(in crate::engine) fn ensure_solved_dc_paths_to_ground(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut crate::solver::StaticMatrix,
        solution: &[Value],
    ) -> Result<(), SimulationError> {
        let violating = self.physical_dc_kcl_violation_nodes(circuit, matrix, solution)?;
        self.ensure_no_conditioning_dependent_kcl(circuit, &violating, "DC operating point")
    }

    pub(in crate::engine) fn ensure_solved_transient_operating_point_paths_to_ground(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut crate::solver::StaticMatrix,
        solution: &[Value],
        time: Value,
        contract: super::convergence::AcceptedTransientOperatingPointContract,
    ) -> Result<(), SimulationError> {
        let violating = self.physical_transient_operating_point_kcl_violation_nodes(
            circuit, matrix, solution, time, contract,
        )?;
        self.ensure_no_conditioning_dependent_kcl(circuit, &violating, "transient operating point")
    }

    fn ensure_no_conditioning_dependent_kcl(
        &self,
        circuit: &CircuitData,
        violating: &[String],
        operating_point_kind: &str,
    ) -> Result<(), SimulationError> {
        if violating.is_empty() {
            return Ok(());
        }
        let shown: Vec<&str> = violating.iter().take(8).map(String::as_str).collect();
        let suffix = if violating.len() > shown.len() {
            format!(" (and {} more)", violating.len() - shown.len())
        } else {
            String::new()
        };
        let remediation = if circuit.has_global_shunt() {
            "Reduce .OPTIONS RSHUNT to provide a stronger physical shunt, or add a stronger explicit DC path."
        } else {
            "Add a physical DC path, or set .OPTIONS RSHUNT=<ohms> to shunt every node to ground."
        };
        let message = format!(
            "{operating_point_kind} at node(s) {}{} depends materially on the simulator's numerical \
             nodal conditioning: the accepted bias has no DC path to ground strong enough to \
             satisfy the installed circuit's physical KCL at the configured tolerances after that \
             conditioning is removed. {remediation}",
            shown.join(", "),
            suffix
        );
        self.record_named_node_failure(
            ConvergenceFailureClass::ConditioningDependentBias,
            violating,
            &message,
        );
        Err(SimulationError::Circuit(message))
    }

    fn ensure_named_dc_paths_to_ground(&self, floating: &[String]) -> Result<(), SimulationError> {
        if floating.is_empty() {
            return Ok(());
        }
        let shown: Vec<&str> = floating.iter().take(8).map(String::as_str).collect();
        let suffix = if floating.len() > shown.len() {
            format!(" (and {} more)", floating.len() - shown.len())
        } else {
            String::new()
        };
        let message = format!(
            "no DC path to ground from node(s) {}{}: capacitors and current sources do not \
             conduct at DC, so nothing in the circuit sets their operating-point voltage. \
             Connect them through a conducting element, or set .OPTIONS RSHUNT=<ohms> to \
             shunt every node to ground with a resistor of that value.",
            shown.join(", "),
            suffix
        );
        self.record_named_node_failure(
            ConvergenceFailureClass::NoDcPathToGround,
            floating,
            &message,
        );
        Err(SimulationError::Circuit(message))
    }

    /// Record the nodes a topology refusal named, beside the prose it names
    /// them in.
    ///
    /// Both callers already own the full node list; the prose caps what it
    /// shows at eight so a paragraph stays readable, and the attribution caps
    /// at [`ConvergenceDiagnostic::MAX_NAMED_SITES`] so a shorted deck cannot
    /// grow it without bound. The two caps are deliberately different: one
    /// governs what a person reads, the other what a canvas can mark.
    fn record_named_node_failure(
        &self,
        class: ConvergenceFailureClass,
        nodes: &[String],
        message: &str,
    ) {
        let named = nodes.len().min(ConvergenceDiagnostic::MAX_NAMED_SITES);
        let diagnostic = ConvergenceDiagnostic {
            class,
            sites: nodes[..named]
                .iter()
                .map(|name| ConvergenceSite {
                    name: name.clone(),
                    kind: ConvergenceSiteKind::Node,
                    residual: None,
                })
                .collect(),
            elided_sites: nodes.len() - named,
            failure_message: message.to_string(),
        };
        self.record_convergence(|quality| quality.record_failure_diagnostic(diagnostic));
    }
}
