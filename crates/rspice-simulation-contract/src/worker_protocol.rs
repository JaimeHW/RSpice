//! Portable browser-worker protocol identity and execution environment.

/// Per-task environment after process models have been materialized into the
/// prepared source. The worker applies these values before dispatch.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnalysisExecutionEnvironment {
    pub temperature_celsius: f64,
    pub supply_voltage: Option<f64>,
    pub nominal_supply_voltage: Option<f64>,
    #[serde(default)]
    pub supply_source_names: Vec<String>,
}

/// Browser request protocol revisions.
/// 34: ERROR measurements carry captured and validated comparison tables.
/// 35: optimization objectives and constraints carry requested physical units.
/// 36: sampled-noise configuration preserves aperture and observation timing.
/// 37: retained HB dependencies carry separate behavioral integral spectra.
/// 38: QPSS dependencies retain typed behavioral integral coordinates.
/// 39: transient-noise seeds distinguish inherited settings from explicit zero.
/// 40: AC DATA carries authored parameter columns or netlist table ownership.
/// 41: Envelope can select multirate integration and its carrier/event controls.
/// 42: remove the unsupported Reliability analysis.
/// 43: transient dependencies retain singular voltage histories and coverage.
/// 44: immutable execution resource policy is required in request metadata.
/// 45: transient continuation carries authenticated checkpoint bytes and a schedule.
/// 46: sealed code-model data files travel with the request.
/// 47: a sealed Verilog-A runtime names the min:typ:max selection it was
///     compiled under when that is not `typ`.
/// 48: a transient names the Monte Carlo trial or `.STEP` point it solves and
///     the checkpoint time it resumes from.
/// 49: a task names its part in its run's transient state hand-off, so a card
///     bound to a `.TRAN` task reads the state that task captured in the worker.
/// 50: the execution resource policy has no analysis-point limit; retained
///     values bound every sweep, schedule and grid.
/// 51: a Monte Carlo or optimization request carries no configured study
///     base, custom statistics or Monte Carlo checkpoint.
/// 52: a periodic operating point an analysis runs on carries the time mesh
///     its orbit was certified on.
/// 53: the execution resource policy has no limit on delay histories; no
///     device keeps one any more.
pub const WORKER_REQUEST_TRANSPORT_PROTOCOL: u8 = 53;

/// Browser response protocol revisions.
/// 18: transient-source convergence evidence survives result transport.
/// 19: exact DC curve identities, coordinates and traversal survive transport.
/// 20: retained PSS orbits carry canonical MNA branch-current samples.
/// 21: transient results retain exact current impulse histories and coverage.
/// 22: live samples carry sequenced current-impulse suffixes and loss accounting.
/// 23: a transient carries the spectra of the `.fft` cards it evaluated, and a
///     recorded FFT result is its own response variant.
/// 24: a sensitivity result is one study — its filter, every frequency it
///     solved, and a raw, normalized and phase column per variable — in place
///     of two maps read at a single point.
/// Earlier workers silently omit numerical quality or current observations.
/// 25: Monte Carlo retains complete parameter-stream trial identities and failed observations.
/// 26: optimization retains each weighted objective at the best candidate.
/// 27: optimization retains validated hard-constraint evidence and feasibility.
/// 28: OP configurations retain compatible-circuit previous-state policy.
/// 29: scalar measurements preserve physical units.
/// 30: noise spectra retain their physical or logarithmic output unit.
/// 31: optimization observations retain requested physical units.
/// 32: sampled noise retains the sampling configuration and spectra.
/// 33: retained HB results carry separate behavioral integral spectra.
/// 34: QPSS results retain typed behavioral integral coordinates.
/// 35: SOA reporting views retain the complete observation history.
/// 36: remove Reliability result payloads.
/// 37: transient results and live suffixes retain singular voltage histories.
/// 38: operating-point, DC and transient results carry the HDL severity
///     records and `.ASSERT` reports of their run.
/// 39: every response names the code that ran its request (`backends`).
/// 40: a failure of the store a run writes its results to is its own error
///     (`ResultStorage`), not a circuit error.
/// 41: a PSS result carries the time mesh its orbit was certified on.
/// 42: no failure names a device that went past a limit; only the delay
///     histories had one.
pub const WORKER_RESPONSE_TRANSPORT_PROTOCOL: u8 = 42;
