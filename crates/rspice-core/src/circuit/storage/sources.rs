//! Struct-of-Arrays storage for independent sources.
//!
//! [`VoltageSources`] and [`CurrentSources`] hold the waveform specification
//! and, for voltage sources, the branch unknown each one adds to the MNA
//! system. Values are evaluated per analysis point rather than stored, so
//! these containers keep the specification and the bindings, not a sampled
//! waveform.

use super::*;
use crate::circuit::{BiasCurrents, CircuitError, StampRemainders, projection_changed};
use crate::config::TimestepPolicy;
use crate::device::current_rows::CurrentRows;

mod periodicity;
mod sides;
mod timing;
mod waveform;

pub(crate) use periodicity::SteadyDrive;
pub(crate) use timing::SourceStepLimits;

/// Exact axis components matter when opposite drives leave a much
/// smaller signal. Preserve nearby phases without a snapping tolerance.
fn ac_phasor(magnitude: Value, phase: Value) -> Complex64 {
    use std::f64::consts::{FRAC_PI_2, PI, TAU};
    if magnitude == 0.0 {
        Complex64::default()
    } else if phase == 0.0 || phase.abs() == TAU {
        Complex64::new(magnitude, 0.0)
    } else if phase.abs() == PI {
        Complex64::new(-magnitude, 0.0)
    } else if phase == FRAC_PI_2 || phase == -3.0 * FRAC_PI_2 {
        Complex64::new(0.0, magnitude)
    } else if phase == -FRAC_PI_2 || phase == 3.0 * FRAC_PI_2 {
        Complex64::new(0.0, -magnitude)
    } else {
        Complex64::from_polar(magnitude, phase)
    }
}

/// How a source value is selected at an exact event time. Published retains
/// the dialect's point convention; limits describe the incoming/outgoing
/// physical intervals without perturbing the clock.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum SourceTimeSide {
    #[default]
    Published,
    LeftLimit,
    RightLimit,
}

/// A source may land at another owner's clock. Keep its own incoming
/// clock in a sparse table of (storage index, landing, source clock).
type IncomingClocks = Arc<[(usize, Value, Value)]>;

/// What an independent source is driving with: its DC operating value, the
/// small-signal magnitude and phase an `.AC` sweep excites it at, and the
/// authored waveform specification the transient engine plays. A source built
/// from a subset of these is a source whose DC point and AC excitation
/// disagree about which card they came from.
pub(crate) struct SourceExcitation {
    pub dc_value: Value,
    pub ac_magnitude: Value,
    pub ac_phase: Value,
    pub source_spec: Option<crate::netlist::SourceSpec>,
}

/// What a source's build recorded about its PWL table, so that no
/// evaluation has to work it out again: the loaded data of a `PWL FILE=`
/// source, and whether an inline table's times never decrease.
#[derive(Debug, Clone, Default)]
struct PwlRecord {
    /// External files are resolved once while the circuit is built. Keeping
    /// the loaded waveform here makes a simulation deterministic if the file
    /// later changes and keeps filesystem and cache work out of the transient
    /// hot path.
    file: Option<Arc<crate::device::pwl_file::PwlWaveform>>,
    sorted: bool,
}

impl PwlRecord {
    fn new(
        spec: Option<&crate::netlist::SourceSpec>,
        file: Option<Arc<crate::device::pwl_file::PwlWaveform>>,
    ) -> Self {
        let sorted = spec
            .and_then(inline_pwl_points)
            .is_some_and(sorted_pwl_times);
        Self { file, sorted }
    }

    fn snapshot(&self) -> PwlSnapshot<'_> {
        PwlSnapshot {
            file: self.file.as_deref(),
            sorted: self.sorted,
        }
    }
}

/// A source's build-time PWL record, as one evaluation reads it.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct PwlSnapshot<'a> {
    /// The loaded data of a `PWL FILE=` source.
    pub(crate) file: Option<&'a crate::device::pwl_file::PwlWaveform>,
    /// The inline table's times never decrease, so a binary search finds the
    /// segment the first-match scan finds. Unset, evaluation scans, which is
    /// exact for every table.
    pub(crate) sorted: bool,
}

/// A source made ready to be evaluated at many instants of one transient, as
/// a run's build makes it ready: its `PWL FILE=` table loaded once rather
/// than looked up at every instant, and its inline table's order checked
/// once. What [`VoltageSources::prepare_source_spec_with_dialect`] returns.
#[derive(Debug, Clone)]
pub struct PreparedSourceSpec<'a> {
    spec: std::borrow::Cow<'a, crate::netlist::SourceSpec>,
    context: TransientSourceContext,
    pwl: PwlRecord,
}

impl PreparedSourceSpec<'_> {
    /// The train whose clocks and time constants the prepared source uses.
    #[must_use]
    pub fn exp_train(&self) -> Option<&crate::netlist::ExpTrain> {
        match waveform_spec(&self.spec) {
            crate::netlist::SourceSpec::ExpTrain(train) => Some(train),
            _ => None,
        }
    }

    /// The source's value at `time`: what
    /// [`VoltageSources::evaluate_source_spec_at_time_with_dialect`] gives
    /// under the same transient.
    #[must_use]
    pub fn value_at(&self, time: Value) -> Value {
        VoltageSources::evaluate_source_at_time_with_context_and_pwl(
            &self.spec,
            time,
            Some(self.context),
            self.pwl.snapshot(),
        )
    }
}

/// The table a `PWL FILE=` source plays, under any wrapper that keeps its
/// transient behavior, loaded as a run's build loads it: `None` for any other
/// source, and for a file that cannot be read, whose evaluation then reports
/// it as it does unprepared.
fn loaded_pwl_file(
    spec: &crate::netlist::SourceSpec,
    resource_limits: crate::resource::ResourceLimits,
) -> Option<Arc<crate::device::pwl_file::PwlWaveform>> {
    use crate::netlist::SourceSpec;
    match spec {
        SourceSpec::PwlFile {
            path,
            time_scale,
            value_scale,
            time_offset,
            value_offset,
            wav_channel,
            data_rule,
            ..
        } => VoltageSources::load_pwl_waveform_cached_with_limits(
            path,
            *time_scale,
            *value_scale,
            *time_offset,
            *value_offset,
            (*wav_channel, *data_rule),
            resource_limits,
        )
        .ok(),
        SourceSpec::Distortion { inner, .. } | SourceSpec::RfPort { inner, .. } => {
            loaded_pwl_file(inner, resource_limits)
        }
        SourceSpec::DcTransient { transient, .. }
        | SourceSpec::AcTransient { transient, .. }
        | SourceSpec::DcAcTransient { transient, .. } => {
            loaded_pwl_file(transient, resource_limits)
        }
        _ => None,
    }
}

/// The inline PWL table a source plays, under any wrapper that keeps its
/// transient behavior.
pub(crate) fn inline_pwl_points(spec: &crate::netlist::SourceSpec) -> Option<&[(Value, Value)]> {
    let crate::netlist::SourceSpec::Pwl { points, .. } = inline_pwl(spec)? else {
        return None;
    };
    Some(points)
}

fn inline_pwl(spec: &crate::netlist::SourceSpec) -> Option<&crate::netlist::SourceSpec> {
    let spec = waveform_spec(spec);
    matches!(spec, crate::netlist::SourceSpec::Pwl { .. }).then_some(spec)
}

fn waveform_spec(spec: &crate::netlist::SourceSpec) -> &crate::netlist::SourceSpec {
    use crate::netlist::SourceSpec;
    match spec {
        SourceSpec::Distortion { inner, .. } | SourceSpec::RfPort { inner, .. } => {
            waveform_spec(inner)
        }
        SourceSpec::DcTransient { transient, .. }
        | SourceSpec::AcTransient { transient, .. }
        | SourceSpec::DcAcTransient { transient, .. } => waveform_spec(transient),
        _ => spec,
    }
}

fn prepare_exp_train(mut spec: &mut crate::netlist::SourceSpec, context: TransientSourceContext) {
    use crate::netlist::SourceSpec;
    while let SourceSpec::Distortion { inner, .. }
    | SourceSpec::RfPort { inner, .. }
    | SourceSpec::DcTransient {
        transient: inner, ..
    }
    | SourceSpec::AcTransient {
        transient: inner, ..
    }
    | SourceSpec::DcAcTransient {
        transient: inner, ..
    } = spec
    {
        spec = inner;
    }
    if let SourceSpec::ExpTrain(train) = spec
        && train.needs_initial_step()
    {
        let step = context
            .ltspice_exp_step
            .unwrap_or_else(|| SourceTimeBasis::ltspice_step(context.tstep, context.tstop, None));
        train.prepare_initial_step(step);
    }
}

fn preview_spec(
    spec: &crate::netlist::SourceSpec,
    context: TransientSourceContext,
) -> std::borrow::Cow<'_, crate::netlist::SourceSpec> {
    let mut prepared = std::borrow::Cow::Borrowed(spec);
    if let crate::netlist::SourceSpec::ExpTrain(train) = waveform_spec(spec)
        && train.needs_initial_step()
    {
        prepare_exp_train(prepared.to_mut(), context);
    }
    prepared
}

/// Whether a PWL table's times never decrease. A NaN time is not ordered.
pub(crate) fn sorted_pwl_times(points: &[(Value, Value)]) -> bool {
    points.windows(2).all(|pair| pair[0].0 <= pair[1].0)
}

/// The segment `(points[i], points[i + 1])` the first-match scan picks for
/// `time`: the first with `points[i].0 <= time < points[i + 1].0`. A table
/// whose times never decrease has at most one such segment, and a binary
/// search finds it; any other table keeps the scan.
#[inline]
fn pwl_segment(points: &[(Value, Value)], time: Value, sorted: bool) -> Option<usize> {
    if sorted {
        debug_assert!(sorted_pwl_times(points));
        let upper = points.partition_point(|point| point.0 <= time);
        (upper > 0 && upper < points.len()).then(|| upper - 1)
    } else {
        points
            .windows(2)
            .position(|pair| time >= pair[0].0 && time < pair[1].0)
    }
}
use std::cell::Cell;
use std::collections::VecDeque;

#[cfg(test)]
thread_local! {
    /// How many times this thread's loads parsed a `PWL FILE=` table.
    static PWL_PARSES: Cell<usize> = const { Cell::new(0) };
}

#[derive(Debug, Default, Clone)]
pub struct VoltageSources {
    pub names: Vec<String>,
    pub node_pos: Vec<NodeId>,
    pub node_neg: Vec<NodeId>,
    pub branch_indices: Vec<NodeId>,
    pub dc_values: Vec<Value>,
    /// AC magnitude for AC/HB analysis
    pub ac_magnitudes: Vec<Value>,
    /// AC phase in radians for AC/HB analysis
    pub ac_phases: Vec<Value>,
    /// Full source specification for transient waveform evaluation
    pub source_specs: Vec<Option<crate::netlist::SourceSpec>>,
    /// Circuit-owned PWL records aligned with `source_specs`.
    pwl_records: Vec<PwlRecord>,
    /// Pre-baked CSC indices: [br->np, np->br, br->nn, nn->br] per source
    csc_indices: Vec<[Option<CscIndex>; 4]>,
    /// Optional transient context used to resolve source defaults.
    transient_context: Option<TransientSourceContext>,
    incoming_clocks: Option<IncomingClocks>,
    /// What a run adds to each source's waveform at every instant; empty in a
    /// run that adds nothing.
    steady_offsets: Vec<Value>,
    /// Validated independent-source topology and allocation-free projection
    /// scratch, finalized after circuit node identities are stable.
    constraint_projection: VoltageConstraintProjectionState,
    /// (diode, source) pairs sharing both floating terminals after linking.
    pub(in crate::circuit) diode_pairs: Vec<(usize, usize)>,
    /// MOS devices with source-referenced independent drives on every
    /// untied terminal (gate, drain, bulk). None denotes a source tie.
    pub(in crate::circuit) mos_drives: Vec<(usize, [Option<usize>; 3])>,
    /// JFET drives refer to the intrinsic gate and drain, in that order.
    pub(in crate::circuit) jfet_drives: Vec<(usize, [Option<usize>; 2])>,
    pub(in crate::circuit) fet_drives_active: bool,
    pub(in crate::circuit) behavioral_pairs: Vec<(crate::device::behavioral::DcControl, usize)>,
    pub(in crate::circuit) behavioral_drives_active: bool,
}

#[derive(Debug, Default, Clone)]
enum VoltageConstraintProjectionState {
    #[default]
    Uninitialized,
    Ready(VoltageConstraintProjection),
    Invalid(String),
}

#[derive(Debug, Clone)]
struct VoltageConstraintProjection {
    constraints: Vec<VoltageConstraintTopology>,
    components: Vec<VoltageConstraintProjectionComponent>,
    /// The node every source holds, in the order of the sources, where each
    /// has its other side grounded.
    held_nodes: Option<Vec<HeldNode>>,
}

/// A node that one source holds at `sign` times its value.
#[derive(Debug, Clone, Copy)]
struct HeldNode {
    node: NodeId,
    sign: Value,
}

impl HeldNode {
    /// The node's voltage where its source has `value`. A negative zero
    /// becomes a positive one, as in the sum from ground.
    #[inline]
    fn projected(self, value: Value) -> Value {
        0.0 + self.sign * value
    }
}

#[derive(Debug, Clone, Copy)]
struct VoltageConstraintTopology {
    node_pos: NodeId,
    node_neg: NodeId,
}

#[derive(Debug, Clone)]
struct VoltageConstraintProjectionComponent {
    grounded: bool,
    /// Breadth-first forest order. Every non-root entry refers to an earlier
    /// parent, so projection can publish the complete affine component without
    /// allocating per Newton iteration.
    nodes: Vec<VoltageConstraintProjectionNode>,
}

#[derive(Debug, Clone)]
struct VoltageConstraintProjectionNode {
    node: NodeId,
    parent: Option<VoltageConstraintProjectionParent>,
    /// Per-call scratch. Components are immutable after finalization and each
    /// worker owns a circuit clone, so interior mutation avoids hot-path
    /// allocation without introducing shared state.
    relative: Cell<Value>,
    remainder: Cell<Value>,
    projected: Cell<Value>,
}

impl VoltageConstraintProjectionNode {
    /// Carry the low part down the whole path. A small series voltage
    /// hidden under a rail can reappear when a later source cancels it.
    fn extend(&self, parent: &Self, target: Value) -> Value {
        let mut high = parent.relative.get();
        let mut low = parent.remainder.get();
        crate::numerics::compensated_add(&mut high, &mut low, target);
        self.relative.set(high);
        self.remainder.set(low);
        high + low
    }
}

#[derive(Debug, Clone, Copy)]
struct VoltageConstraintProjectionParent {
    node_index: usize,
    source_index: usize,
    target_sign: Value,
}

#[derive(Debug, Clone, Copy)]
struct TransientSourceContext {
    tstep: Value,
    tstop: Value,
    ltspice_exp_step: Option<Value>,
    /// The dialect's evaluation rules and whose defaults fill omitted fields.
    rules: crate::netlist::SourceRules,
    /// Xyce `SolverState::bpTol_` from the current accepted transient state.
    /// `None` is reserved for stateless waveform previews, which have no
    /// integration controller and derive the closest available fallback from
    /// their evaluation time.
    xyce_breakpoint_tolerance: Option<Value>,
    resource_limits: crate::resource::ResourceLimits,
}

/// Analysis defaults that determine the authored waveform independently of
/// the current integration segment's endpoint and timestep ceiling.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct SourceTimeBasis {
    pub tstep: Value,
    pub tstop: Value,
    /// LTspice's initial step, fixed at the start of the original run.
    /// Only present when an explicit LTspice EXP needs it.
    pub ltspice_exp_step: Option<Value>,
}

impl SourceTimeBasis {
    pub(crate) const fn new(tstep: Value, tstop: Value) -> Self {
        Self {
            tstep,
            tstop,
            ltspice_exp_step: None,
        }
    }

    /// LTspice 26.1.1 uses the authored step through one percent of
    /// TMAX, otherwise one thousandth of TMAX. Its automatic TMAX is
    /// TSTOP/1024, also when TSTART is nonzero.
    pub(crate) fn ltspice_step(step: Value, stop: Value, maximum: Option<Value>) -> Value {
        let maximum = maximum
            .filter(|x| x.is_finite() && *x > 0.0)
            .unwrap_or(stop / 1024.0);
        if step > 0.0 && step <= maximum / 100.0 {
            step
        } else {
            (maximum / 1000.0).max(Value::from_bits(1))
        }
    }

    pub(crate) fn validate(self) -> Result<(), String> {
        if !self.tstep.is_finite()
            || self.tstep <= 0.0
            || !self.tstop.is_finite()
            || self.tstop <= 0.0
        {
            return Err(
                "source time basis requires finite positive step and stop defaults".to_owned(),
            );
        }
        if self
            .ltspice_exp_step
            .is_some_and(|step| !step.is_finite() || step <= 0.0)
        {
            return Err("source time basis requires a finite positive LTspice EXP step".to_owned());
        }
        Ok(())
    }
}

impl crate::circuit::CircuitData {
    /// Each electronic load's private setpoint source by its name, beside the
    /// load's own name.
    pub(crate) fn electronic_load_holders(&self) -> Vec<(&str, &str)> {
        let sources = &self.voltage_sources;
        self.electronic_loads
            .iter()
            .filter_map(|load| {
                (0..sources.names.len())
                    .find(|&index| {
                        sources.node_pos[index] == load.setpoint && sources.node_neg[index] == 0
                    })
                    .map(|index| (sources.names[index].as_str(), load.name.as_str()))
            })
            .collect()
    }

    /// Every independent source's waveform with the name its reader wrote:
    /// the private source that carries an electronic load's setpoint goes by
    /// the load's name, so a refusal of its waveform names the load.
    fn independent_source_waveforms(
        &self,
    ) -> impl Iterator<
        Item = (
            &str,
            &crate::netlist::SourceSpec,
            PwlSnapshot<'_>,
            Option<TransientSourceContext>,
        ),
    > {
        let sources = &self.voltage_sources;
        let holders = self.electronic_load_holders();
        sources
            .transient_specs_named_with_pwl()
            .map(move |(name, spec, pwl)| {
                let name = holders
                    .iter()
                    .find(|(holder, _)| *holder == name)
                    .map_or(name, |(_, load)| *load);
                (name, spec, pwl, sources.transient_context)
            })
            .chain(
                self.current_sources
                    .transient_specs_named_with_pwl()
                    .map(|(name, spec, pwl)| {
                        (name, spec, pwl, self.current_sources.transient_context)
                    }),
            )
    }

    /// Check the same resolved waveforms that stamping uses. Continuity is
    /// qualified separately for topology constraints that require it.
    pub(crate) fn independent_source_pss_properties(
        &self,
        period: Value,
        autonomous: bool,
    ) -> impl Iterator<Item = (&str, bool, Value, Option<Value>)> {
        self.independent_source_waveforms()
            .map(move |(name, spec, pwl, context)| {
                (
                    name,
                    if autonomous {
                        VoltageSources::constant_waveform_over_orbit(spec, period, context, pwl)
                    } else {
                        VoltageSources::periodic_waveform(spec, period, context, pwl, false)
                    },
                    if autonomous {
                        0.0
                    } else {
                        VoltageSources::max_authored_tone_cycles(spec, period, context)
                    },
                    if autonomous {
                        None
                    } else {
                        VoltageSources::minimum_pss_interval(spec, context, pwl)
                    },
                )
            })
    }

    /// The independent sources that do not repeat with `period` from `start`
    /// on, by name, with their drives: the sources an orbit that begins at
    /// `start` cannot take.
    pub(crate) fn independent_sources_unrepeated_from(
        &self,
        period: Value,
        start: Value,
    ) -> impl Iterator<Item = (&str, SteadyDrive)> {
        self.independent_source_waveforms()
            .filter_map(move |(name, spec, pwl, context)| {
                VoltageSources::unrepeated_drive(spec, period, start, context, pwl)
                    .map(|drive| (name, drive))
            })
    }

    /// The independent source whose pulse leaves its initial value and comes
    /// back in the shortest time, and that time.
    pub(crate) fn shortest_source_pulse(&self) -> Option<(&str, Value)> {
        self.voltage_sources
            .transient_specs_named_with_pwl()
            .map(|(name, spec, pwl)| (name, spec, pwl, self.voltage_sources.transient_context))
            .chain(
                self.current_sources
                    .transient_specs_named_with_pwl()
                    .map(|(name, spec, pwl)| {
                        (name, spec, pwl, self.current_sources.transient_context)
                    }),
            )
            .filter_map(|(name, spec, _, context)| {
                VoltageSources::pulse_span(spec, context).map(|span| (name, span))
            })
            .reduce(|shortest, next| if next.1 < shortest.1 { next } else { shortest })
    }

    /// How each independent source drives a steady-state run, by name, read
    /// from the waveforms the run plays.
    pub(crate) fn independent_source_steady_drives(
        &self,
    ) -> impl Iterator<Item = (&str, SteadyDrive)> {
        self.independent_source_waveforms()
            .map(|(name, spec, pwl, context)| {
                (name, VoltageSources::steady_drive(spec, context, pwl))
            })
    }

    pub(crate) fn set_independent_source_context(
        &mut self,
        basis: SourceTimeBasis,
        rules: impl Into<crate::netlist::SourceRules>,
        limits: crate::resource::ResourceLimits,
    ) {
        let rules = rules.into();
        self.voltage_sources
            .set_transient_context_with_dialect_and_limits(basis, rules, limits);
        self.current_sources
            .set_transient_context_with_dialect_and_limits(basis, rules, limits);
    }

    /// The rules the prepared sources read under, or `fallback`'s when no
    /// analysis has prepared them.
    pub(crate) fn independent_source_rules(
        &self,
        fallback: crate::config::SpiceDialect,
    ) -> crate::netlist::SourceRules {
        self.voltage_sources
            .transient_context
            .or(self.current_sources.transient_context)
            .map_or_else(|| fallback.into(), |context| context.rules)
    }

    pub(crate) fn independent_source_time_basis(&self) -> Result<Option<SourceTimeBasis>, String> {
        let basis = |context: Option<TransientSourceContext>| {
            context.map(|context| SourceTimeBasis {
                tstep: context.tstep,
                tstop: context.tstop,
                ltspice_exp_step: context.ltspice_exp_step,
            })
        };
        let voltage = basis(self.voltage_sources.transient_context);
        let current = basis(self.current_sources.transient_context);
        if voltage == current || self.current_sources.is_empty() {
            Ok(voltage)
        } else if self.voltage_sources.is_empty() {
            Ok(current)
        } else {
            Err("voltage and current sources have inconsistent analysis time defaults".to_owned())
        }
    }

    /// Physical clocks must use the same prepared defaults and dialect as
    /// sided source evaluation, even when scheduling a shorter run segment.
    pub(crate) fn independent_source_event_basis(
        &self,
    ) -> Result<(SourceTimeBasis, crate::netlist::SourceRules), String> {
        let mut selected = None;
        for (count, context) in [
            (
                self.voltage_sources.len(),
                self.voltage_sources.transient_context,
            ),
            (
                self.current_sources.len(),
                self.current_sources.transient_context,
            ),
        ] {
            if count == 0 {
                continue;
            }
            let context =
                context.ok_or("physical source events require prepared analysis defaults")?;
            let basis = SourceTimeBasis {
                tstep: context.tstep,
                tstop: context.tstop,
                ltspice_exp_step: context.ltspice_exp_step,
            };
            basis.validate()?;
            let candidate = (basis, context.rules);
            if selected.is_some_and(|previous| previous != candidate) {
                return Err(
                    "physical source events require matching voltage/current defaults and dialects"
                        .into(),
                );
            }
            selected = Some(candidate);
        }
        selected.ok_or_else(|| "physical source events have no source owner".into())
    }

    pub(crate) fn needs_ltspice_exp_step(&self) -> bool {
        use crate::netlist::{ExpTimingRule, SourceSpec};
        self.voltage_sources
            .source_specs
            .iter()
            .chain(&self.current_sources.source_specs)
            .flatten()
            .any(|spec| match waveform_spec(spec) {
                SourceSpec::Exp {
                    timing_rule: ExpTimingRule::Ltspice,
                    tau1,
                    td2,
                    tau2,
                    ..
                } => [*tau1, *td2, *tau2].iter().any(|v| v.is_nan() || *v == 0.0),
                SourceSpec::ExpTrain(train) => train.needs_initial_step(),
                _ => false,
            })
    }

    pub(crate) fn independent_sources_need_time_basis(
        &self,
        rules: impl Into<crate::netlist::SourceRules>,
    ) -> bool {
        // Adding an automatic LTspice fall delay to a large TD1 can round
        // away at both probe steps. Missing checkpoint data is still unsafe.
        if self.needs_ltspice_exp_step() {
            return true;
        }
        let rules = rules.into();
        self.voltage_sources
            .source_specs
            .iter()
            .chain(&self.current_sources.source_specs)
            .flatten()
            .any(|spec| VoltageSources::source_needs_time_basis(spec, rules))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct PwlCacheKey {
    path: String,
    /// Whether the table is one kept in memory under the path, whose
    /// generation `modified_nanos` then holds, rather than the file there.
    kept: bool,
    file_len: Option<u64>,
    modified_nanos: Option<u128>,
    time_scale_bits: u64,
    value_scale_bits: u64,
    time_offset_bits: u64,
    value_offset_bits: u64,
    wav_channel: Option<u16>,
    data_rule: crate::netlist::PwlDataRule,
}

impl PwlCacheKey {
    fn new(
        path: &str,
        time_scale: Value,
        value_scale: Value,
        time_offset: Value,
        value_offset: Value,
        (wav_channel, data_rule): (Option<u16>, crate::netlist::PwlDataRule),
    ) -> Self {
        let (kept, file_len, modified_nanos) = match crate::device::pwl_file::registered_table(path)
        {
            Some(table) => (
                true,
                Some(table.bytes().len() as u64),
                Some(u128::from(table.generation())),
            ),
            None => {
                let metadata = std::fs::metadata(path).ok();
                let file_len = metadata.as_ref().map(std::fs::Metadata::len);
                let modified_nanos = metadata
                    .and_then(|metadata| metadata.modified().ok())
                    .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|duration| duration.as_nanos());
                (false, file_len, modified_nanos)
            }
        };
        Self {
            path: path.to_string(),
            kept,
            file_len,
            modified_nanos,
            time_scale_bits: time_scale.to_bits(),
            value_scale_bits: value_scale.to_bits(),
            time_offset_bits: time_offset.to_bits(),
            value_offset_bits: value_offset.to_bits(),
            wav_channel,
            data_rule,
        }
    }
}

type PwlWaveformCache =
    crate::resource::BoundedCache<PwlCacheKey, Arc<crate::device::pwl_file::PwlWaveform>>;

fn pwl_waveform_cache() -> &'static RwLock<PwlWaveformCache> {
    static CACHE: OnceLock<RwLock<PwlWaveformCache>> = OnceLock::new();
    CACHE.get_or_init(|| RwLock::new(PwlWaveformCache::default()))
}

fn pwl_error_log_cache() -> &'static RwLock<crate::resource::BoundedCache<PwlCacheKey, ()>> {
    static CACHE: OnceLock<RwLock<crate::resource::BoundedCache<PwlCacheKey, ()>>> =
        OnceLock::new();
    CACHE.get_or_init(|| RwLock::new(crate::resource::BoundedCache::default()))
}

fn pwl_key_dynamic_bytes(key: &PwlCacheKey) -> usize {
    key.path.len()
}

fn pwl_waveform_cache_entry_bytes(
    key: &PwlCacheKey,
    waveform: &crate::device::pwl_file::PwlWaveform,
) -> usize {
    crate::resource::estimated_cache_entry_bytes::<
        PwlCacheKey,
        Arc<crate::device::pwl_file::PwlWaveform>,
    >(pwl_key_dynamic_bytes(key), waveform.retained_bytes())
}

/// Methods both independent-source families share: each keeps `names`,
/// `source_specs`, `pwl_records` and `transient_context` in the same SoA
/// shape.
macro_rules! shared_source_methods {
    () => {
        /// Set transient context used to resolve waveform defaults.
        #[cfg(test)]
        pub fn set_transient_context(&mut self, tstep: Value, tstop: Value) {
            self.set_transient_context_with_dialect(
                tstep,
                tstop,
                crate::config::SpiceDialect::BestAvailable,
            );
        }

        /// Set transient context used to resolve waveform defaults under a
        /// SPICE dialect, or under full [`crate::netlist::SourceRules`].
        pub fn set_transient_context_with_dialect(
            &mut self,
            tstep: Value,
            tstop: Value,
            rules: impl Into<crate::netlist::SourceRules>,
        ) {
            self.set_transient_context_with_dialect_and_limits(
                SourceTimeBasis::new(tstep, tstop),
                rules.into(),
                crate::resource::ResourceLimits::default(),
            );
        }

        fn set_transient_context_with_dialect_and_limits(
            &mut self,
            basis: SourceTimeBasis,
            rules: crate::netlist::SourceRules,
            resource_limits: crate::resource::ResourceLimits,
        ) {
            let SourceTimeBasis {
                tstep,
                tstop,
                ltspice_exp_step,
            } = basis;
            let step = if tstep.is_finite() && tstep > 0.0 {
                tstep
            } else {
                1e-12
            };
            let stop = if tstop.is_finite() && tstop > 0.0 {
                tstop
            } else {
                1e99
            };
            let context = TransientSourceContext {
                tstep: step,
                tstop: stop,
                ltspice_exp_step: ltspice_exp_step.or_else(|| {
                    (tstep == 0.0).then(|| SourceTimeBasis::ltspice_step(tstep, stop, None))
                }),
                rules,
                xyce_breakpoint_tolerance: (rules.dialect == crate::config::SpiceDialect::Xyce)
                    .then_some(0.0),
                resource_limits,
            };
            for spec in self.source_specs.iter_mut().flatten() {
                prepare_exp_train(spec, context);
            }
            self.transient_context = Some(context);
            self.incoming_clocks = None;
        }

        pub(crate) fn set_incoming_clocks(&mut self, mut clocks: Vec<(usize, Value, Value)>) {
            if clocks.is_empty() {
                self.incoming_clocks = None;
                return;
            }
            clocks.sort_unstable_by_key(|&(i, clock, _)| (clock.to_bits(), i));
            clocks.dedup_by(|a, b| {
                if a.0 == b.0 && a.1 == b.1 {
                    b.2 = a.2.min(b.2);
                    true
                } else {
                    false
                }
            });
            self.incoming_clocks = Some(clocks.into());
        }

        /// Project a raw physical event onto a retained source target.
        /// Distinct targets are at least one clock floor apart, so only
        /// the next target can serve this corner.
        #[inline]
        pub(crate) fn source_landing_clock(&self, raw: Value) -> Value {
            use crate::numerics::integration::{clock_resolution, coincides_before};
            if let Some(clocks) = &self.incoming_clocks
                && let Some(&(_, target, _)) =
                    clocks.get(clocks.partition_point(|&(_, clock, _)| clock <= raw))
                && coincides_before(raw, target, clock_resolution(raw))
            {
                return target;
            }
            raw
        }

        #[inline]
        fn source_clock(&self, index: usize, time: Value, side: SourceTimeSide) -> Value {
            if side == SourceTimeSide::LeftLimit
                && let Some(clocks) = &self.incoming_clocks
                && time >= clocks[0].1
                && time <= clocks[clocks.len() - 1].1
                && let Ok(i) = clocks
                    .binary_search_by_key(&(time.to_bits(), index), |&(i, clock, _)| {
                        (clock.to_bits(), i)
                    })
            {
                return clocks[i].2;
            }
            time
        }

        /// Publish Xyce's accepted-state breakpoint tolerance to source devices.
        pub(crate) fn set_xyce_breakpoint_tolerance(&mut self, tolerance: Value) {
            if let Some(context) = self.transient_context.as_mut()
                && context.rules.dialect == crate::config::SpiceDialect::Xyce
            {
                context.xyce_breakpoint_tolerance =
                    (tolerance.is_finite() && tolerance >= 0.0).then_some(tolerance);
            }
        }

        /// Drive the source named `name` with `excitation` from here on, as
        /// a control script's `alter` does to a run it resumes: its DC value,
        /// its AC excitation, the waveform a transient plays and that
        /// waveform's external PWL data. Answers whether the source exists.
        pub(crate) fn replace_excitation(
            &mut self,
            name: &str,
            excitation: SourceExcitation,
            pwl_waveform: Option<Arc<crate::device::pwl_file::PwlWaveform>>,
        ) -> bool {
            let Some(index) = self
                .names
                .iter()
                .position(|source_name| source_name.eq_ignore_ascii_case(name))
            else {
                return false;
            };
            let SourceExcitation {
                dc_value,
                ac_magnitude,
                ac_phase,
                source_spec,
            } = excitation;
            self.dc_values[index] = dc_value;
            self.ac_magnitudes[index] = ac_magnitude;
            self.ac_phases[index] = ac_phase;
            self.pwl_records[index] = PwlRecord::new(source_spec.as_ref(), pwl_waveform);
            self.source_specs[index] = source_spec;
            if let (Some(spec), Some(context)) =
                (&mut self.source_specs[index], self.transient_context)
            {
                prepare_exp_train(spec, context);
            }
            true
        }

        pub fn len(&self) -> usize {
            self.names.len()
        }

        pub fn is_empty(&self) -> bool {
            self.names.is_empty()
        }

        /// Iterate transient specifications with their canonical source names and
        /// circuit-owned PWL snapshots. Keeping the name coupled to the same SoA
        /// ordinal lets analysis clients select authored sources without reparsing
        /// or accidentally reading a changed external waveform file.
        pub(crate) fn transient_specs_named_with_pwl(
            &self,
        ) -> impl Iterator<Item = (&str, &crate::netlist::SourceSpec, PwlSnapshot<'_>)> {
            self.indexed_transient_specs()
                .map(|(_, name, spec, pwl)| (name, spec, pwl))
        }

        pub(crate) fn indexed_transient_specs(
            &self,
        ) -> impl Iterator<Item = (usize, &str, &crate::netlist::SourceSpec, PwlSnapshot<'_>)> {
            self.names
                .iter()
                .zip(&self.source_specs)
                .zip(&self.pwl_records)
                .enumerate()
                .filter_map(|(i, ((name, spec), record))| {
                    spec.as_ref()
                        .map(|spec| (i, name.as_str(), spec, record.snapshot()))
                })
        }
    };
}

#[cfg(feature = "veriloga")]
pub(crate) struct PwlInterval {
    pub points: [(Value, Value); 2],
    authored: [Value; 2],
    delay: Value,
    cycle_offset: Value,
}

#[cfg(feature = "veriloga")]
impl PwlInterval {
    /// Low part of a directly imposed crossing clock. Adding a delay or
    /// cycle offset to the endpoints can move an ADC arrival across
    /// a half-tick when its propagation delay is added later.
    pub fn crossing_roundoff(&self, at: Value, threshold: Value) -> Option<Value> {
        let [(t0, v0), (t1, v1)] = self.points;
        if (self.delay <= 0.0 && self.cycle_offset == 0.0)
            || !(threshold > v0.min(v1) && threshold < v0.max(v1))
        {
            return None;
        }
        let direct = crate::xspice::threshold_crossing::threshold_crossing_time(
            t1,
            t0,
            t1 - t0,
            v0,
            v1,
            threshold,
        );
        if at != direct {
            return None;
        }
        let [a, b] = self.authored;
        let left = (v1 - threshold).abs();
        let right = (threshold - v0).abs();
        let residual = rspice_veriloga_runtime::arithmetic::sum_products_ratio(
            [
                (a, left),
                (b, right),
                (self.delay, left),
                (self.delay, right),
                (self.cycle_offset, left),
                (self.cycle_offset, right),
                (-at, left),
                (-at, right),
            ]
            .into_iter(),
            [(left, 1.0), (right, 1.0)].into_iter(),
        )
        .ok()?;
        (residual.abs() <= crate::numerics::integration::clock_resolution(at)).then_some(residual)
    }
}

impl VoltageSources {
    /// Endpoints of the affine segment containing a proposed crossing.
    /// At a knot or a repeated boundary the trial samples stay authoritative.
    #[cfg(feature = "veriloga")]
    pub(crate) fn pwl_interval(&self, source: usize, at: Value) -> Option<PwlInterval> {
        let crate::netlist::SourceSpec::Pwl {
            points,
            delay,
            repeat_from,
            ..
        } = inline_pwl(self.source_specs.get(source)?.as_ref()?)?
        else {
            return None;
        };
        if at <= *delay || !self.pwl_records.get(source)?.sorted {
            return None;
        }
        let first = points.first()?.0;
        let last = points.last()?.0;
        let shifted = at - delay;
        let local =
            crate::numerics::pwl_repeated_time_with_delay(at, first, last, *repeat_from, *delay);
        let i = pwl_segment(points, local, true)?;
        let (t0, v0) = points[i];
        let (t1, v1) = points[i + 1];
        let authored = [t0, t1];
        // Use the same represented clocks as source breakpoints. Otherwise
        // a repeated ramp gets re-interpolated from rounded trial voltages
        // and simultaneous ADC arrivals can split at an HDL half-tick.
        let (t0, t1, cycle_offset) = if shifted > last {
            let (start, period) = crate::numerics::pwl_repeat_geometry(first, last, *repeat_from)?;
            let cycle = ((shifted - local) / period).round();
            let clock = |t| {
                crate::numerics::pwl_event_clock(
                    t + delay,
                    start + delay,
                    last + delay,
                    period,
                    cycle,
                )
            };
            if at <= clock(start) || at >= clock(last) {
                return None;
            }
            (clock(t0), clock(t1), period * cycle)
        } else {
            (t0 + delay, t1 + delay, 0.0)
        };
        let offset = self.steady_offsets.get(source).copied().unwrap_or_default();
        (t0 < at && at < t1).then_some(PwlInterval {
            points: [(t0, v0 + offset), (t1, v1 + offset)],
            authored,
            delay: *delay,
            cycle_offset,
        })
    }

    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(
        &mut self,
        name: String,
        node_pos: NodeId,
        node_neg: NodeId,
        branch_idx: NodeId,
        dc_value: Value,
    ) {
        self.names.push(name);
        self.node_pos.push(node_pos);
        self.node_neg.push(node_neg);
        self.branch_indices.push(branch_idx);
        self.dc_values.push(dc_value);
        self.ac_magnitudes.push(0.0);
        self.ac_phases.push(0.0);
        self.source_specs.push(None);
        self.pwl_records.push(PwlRecord::default());
        self.csc_indices.push([None; 4]);
        self.invalidate_constraint_projection();
    }

    /// Add voltage source with full AC and transient specification.
    ///
    /// Only the storage tests drive a source through one authored excitation
    /// spec at a time; the builder assembles a source from its parts.
    #[cfg(test)]
    pub(crate) fn add_with_ac_and_spec(
        &mut self,
        name: String,
        node_pos: NodeId,
        node_neg: NodeId,
        branch_idx: NodeId,
        excitation: SourceExcitation,
    ) {
        self.add_with_ac_spec_and_pwl_waveform(
            name, node_pos, node_neg, branch_idx, excitation, None,
        );
    }

    pub(crate) fn add_with_ac_spec_and_pwl_waveform(
        &mut self,
        name: String,
        node_pos: NodeId,
        node_neg: NodeId,
        branch_idx: NodeId,
        excitation: SourceExcitation,
        pwl_waveform: Option<Arc<crate::device::pwl_file::PwlWaveform>>,
    ) {
        let SourceExcitation {
            dc_value,
            ac_magnitude,
            ac_phase,
            source_spec,
        } = excitation;
        self.names.push(name);
        self.node_pos.push(node_pos);
        self.node_neg.push(node_neg);
        self.branch_indices.push(branch_idx);
        self.dc_values.push(dc_value);
        self.ac_magnitudes.push(ac_magnitude);
        self.ac_phases.push(ac_phase);
        self.pwl_records
            .push(PwlRecord::new(source_spec.as_ref(), pwl_waveform));
        self.source_specs.push(source_spec);
        self.csc_indices.push([None; 4]);
        self.invalidate_constraint_projection();
    }

    shared_source_methods!();

    /// Return the exact complex excitation stamped into this source's AC
    /// branch equation.
    ///
    /// The matrix RHS and ideal-constraint projection must use the same
    /// phasor, including nonzero excitations below solver tolerances.
    pub(crate) fn ac_excitation(&self, index: usize) -> Complex64 {
        ac_phasor(self.ac_magnitudes[index], self.ac_phases[index])
    }

    pub(crate) fn freeze_transient_source_at_time(
        &mut self,
        name: &str,
        time: Value,
    ) -> Option<Value> {
        let index = self
            .names
            .iter()
            .position(|source_name| source_name.eq_ignore_ascii_case(name))?;
        let value = match self.source_specs[index].as_ref() {
            Some(spec) => Self::evaluate_source_at_time_with_context_and_pwl(
                spec,
                time,
                self.transient_context,
                self.pwl_records[index].snapshot(),
            ),
            None => self.dc_values[index],
        };
        self.dc_values[index] = value;
        // Freezing is a whole-source contract for periodic initialization,
        // not merely removal of its time-domain waveform.  HB treats a
        // source with no specification but a non-zero AC phasor as a carrier
        // drive, so retaining these sidecar fields would silently reactivate
        // a selected DcAcTransient modulation source during the frozen solve.
        self.ac_magnitudes[index] = 0.0;
        self.ac_phases[index] = 0.0;
        self.source_specs[index] = None;
        self.pwl_records[index] = PwlRecord::default();
        Some(value)
    }

    /// Link indices to StaticMatrix for O(1) stamping
    pub fn link_indices(&mut self, matrix: &StaticMatrix, get_branch_idx: impl Fn(usize) -> usize) {
        for i in 0..self.names.len() {
            let np = self.node_pos[i];
            let nn = self.node_neg[i];
            let br = get_branch_idx(self.branch_indices[i]);

            // br->np and np->br
            if np > 0 {
                self.csc_indices[i][0] = matrix.get_index(br - 1, np - 1);
                self.csc_indices[i][1] = matrix.get_index(np - 1, br - 1);
            }
            // br->nn and nn->br
            if nn > 0 {
                self.csc_indices[i][2] = matrix.get_index(br - 1, nn - 1);
                self.csc_indices[i][3] = matrix.get_index(nn - 1, br - 1);
            }
        }
        if matches!(
            self.constraint_projection,
            VoltageConstraintProjectionState::Uninitialized
        ) {
            let num_nodes = self
                .node_pos
                .iter()
                .chain(&self.node_neg)
                .copied()
                .max()
                .unwrap_or(0);
            let _ = self.finalize_constraint_projection(num_nodes);
        }
    }

    pub(crate) fn invalidate_constraint_projection(&mut self) {
        self.diode_pairs.clear();
        self.mos_drives.clear();
        self.jfet_drives.clear();
        self.fet_drives_active = false;
        self.behavioral_pairs.clear();
        self.behavioral_drives_active = false;
        self.constraint_projection = VoltageConstraintProjectionState::Uninitialized;
    }

    /// Finalize the independent voltage-source graph after node remapping.
    ///
    /// A connected source component is projected as one affine system. Ideal
    /// source loops are rejected because their branch currents are not unique;
    /// silently reverting to pairwise snapping would make the result depend on
    /// source insertion order.
    pub(crate) fn finalize_constraint_projection(
        &mut self,
        num_nodes: usize,
    ) -> Result<(), CircuitError> {
        match self.build_constraint_projection(num_nodes) {
            Ok(projection) => {
                self.constraint_projection = VoltageConstraintProjectionState::Ready(projection);
                Ok(())
            }
            Err(error) => {
                let message = match error {
                    CircuitError::InvalidComponent(message) => message,
                    other => other.to_string(),
                };
                self.constraint_projection =
                    VoltageConstraintProjectionState::Invalid(message.clone());
                Err(CircuitError::InvalidComponent(message))
            }
        }
    }

    fn build_constraint_projection(
        &self,
        num_nodes: usize,
    ) -> Result<VoltageConstraintProjection, CircuitError> {
        let source_count = self.names.len();
        if self.node_pos.len() != source_count
            || self.node_neg.len() != source_count
            || self.branch_indices.len() != source_count
            || self.dc_values.len() != source_count
            || self.ac_magnitudes.len() != source_count
            || self.ac_phases.len() != source_count
            || self.source_specs.len() != source_count
            || self.pwl_records.len() != source_count
            || self.csc_indices.len() != source_count
        {
            return Err(CircuitError::InvalidComponent(
                "independent voltage-source storage is internally inconsistent".to_string(),
            ));
        }

        let mut parents = (0..=num_nodes).collect::<Vec<_>>();
        let mut ranks = vec![0_u8; num_nodes + 1];
        let mut constraints = Vec::with_capacity(source_count);
        let mut adjacency = vec![Vec::<(NodeId, usize, Value)>::new(); num_nodes + 1];

        fn root(parents: &mut [usize], mut node: usize) -> usize {
            let mut representative = node;
            while parents[representative] != representative {
                representative = parents[representative];
            }
            while parents[node] != node {
                let next = parents[node];
                parents[node] = representative;
                node = next;
            }
            representative
        }

        for source_index in 0..source_count {
            let node_pos = self.node_pos[source_index];
            let node_neg = self.node_neg[source_index];
            if node_pos > num_nodes || node_neg > num_nodes {
                return Err(CircuitError::InvalidComponent(format!(
                    "independent voltage source '{}' references node outside the solved system",
                    self.names[source_index]
                )));
            }

            let root_pos = root(&mut parents, node_pos);
            let root_neg = root(&mut parents, node_neg);
            if root_pos == root_neg {
                return Err(CircuitError::InvalidComponent(format!(
                    "independent voltage source '{}' closes a singular ideal-source loop; its branch current is not uniquely determined",
                    self.names[source_index]
                )));
            }
            if ranks[root_pos] < ranks[root_neg] {
                parents[root_pos] = root_neg;
            } else {
                parents[root_neg] = root_pos;
                if ranks[root_pos] == ranks[root_neg] {
                    ranks[root_pos] = ranks[root_pos].saturating_add(1);
                }
            }

            constraints.push(VoltageConstraintTopology { node_pos, node_neg });
            // V(pos) = V(neg) + target, and conversely.
            adjacency[node_neg].push((node_pos, source_index, 1.0));
            adjacency[node_pos].push((node_neg, source_index, -1.0));
        }

        let mut components = Vec::new();
        let mut visited = vec![false; num_nodes + 1];
        let mut component_index = vec![usize::MAX; num_nodes + 1];
        for root_node in 0..=num_nodes {
            if visited[root_node] || adjacency[root_node].is_empty() {
                continue;
            }

            visited[root_node] = true;
            let mut nodes = vec![VoltageConstraintProjectionNode {
                node: root_node,
                parent: None,
                relative: Cell::new(0.0),
                remainder: Cell::new(0.0),
                projected: Cell::new(0.0),
            }];
            component_index[root_node] = 0;
            let mut queue = VecDeque::from([root_node]);
            while let Some(node) = queue.pop_front() {
                let parent_index = component_index[node];
                for &(neighbor, source_index, target_sign) in &adjacency[node] {
                    if visited[neighbor] {
                        continue;
                    }
                    visited[neighbor] = true;
                    component_index[neighbor] = nodes.len();
                    nodes.push(VoltageConstraintProjectionNode {
                        node: neighbor,
                        parent: Some(VoltageConstraintProjectionParent {
                            node_index: parent_index,
                            source_index,
                            target_sign,
                        }),
                        relative: Cell::new(0.0),
                        remainder: Cell::new(0.0),
                        projected: Cell::new(0.0),
                    });
                    queue.push_back(neighbor);
                }
            }
            components.push(VoltageConstraintProjectionComponent {
                grounded: root_node == 0,
                nodes,
            });
        }

        let held_nodes = (constraints.iter())
            .map(
                |constraint| match (constraint.node_pos, constraint.node_neg) {
                    (node, 0) => Some(HeldNode { node, sign: 1.0 }),
                    (0, node) => Some(HeldNode { node, sign: -1.0 }),
                    _ => None,
                },
            )
            .collect();
        Ok(VoltageConstraintProjection {
            constraints,
            components,
            held_nodes,
        })
    }

    /// Low coordinates of the accepted point for residual differences.
    /// Follow an imposed voltage only where the two node coordinates lost
    /// the drop, then carry its low part along the same source stack.
    pub(crate) fn dc_residual_offsets(&self, at: &[Value]) -> Vec<(usize, Value)> {
        let mut offsets = Vec::new();
        let VoltageConstraintProjectionState::Ready(tree) = &self.constraint_projection else {
            return offsets;
        };
        if tree.held_nodes.is_some() {
            return offsets;
        }
        for component in &tree.components {
            let Some((root, nodes)) = component.nodes.split_first() else {
                continue;
            };
            root.relative
                .set(root.node.checked_sub(1).map_or(0., |i| at[i]));
            root.remainder.set(0.);
            for entry in nodes {
                let edge = entry.parent.expect("a non-root voltage constraint");
                let parent = &component.nodes[edge.node_index];
                let target = edge.target_sign * self.dc_values[edge.source_index];
                let raw = at[entry.node - 1];
                let mut offset = 0.;
                if parent.remainder.get() != 0.
                    || crate::circuit::DcVoltageDrops::improves(raw, parent.relative.get(), target)
                {
                    entry.extend(parent, target);
                    let low = (entry.relative.get() - raw) + entry.remainder.get();
                    if low != 0. && low.abs() <= 64. * Value::EPSILON * raw.abs() {
                        offset = low;
                        offsets.push((entry.node - 1, low));
                    }
                }
                entry.relative.set(raw);
                entry.remainder.set(offset);
            }
        }
        offsets
    }

    /// Grounded voltages and their constraint rows when a stack cancels
    /// or a shared current row has low bits to recover. Ordinary sources
    /// need no shift and allocate nothing.
    pub(crate) fn bias_offsets(
        &self,
        num_nodes: usize,
        rhs: &[Value],
        current_roundoff: bool,
    ) -> Option<Vec<(usize, usize, Value)>> {
        let VoltageConstraintProjectionState::Ready(tree) = &self.constraint_projection else {
            return None;
        };
        let component = tree.components.first()?;
        if !component.grounded
            || (!current_roundoff && (tree.held_nodes.is_some() || component.nodes.len() < 4))
        {
            return None;
        }
        let row = |parent: VoltageConstraintProjectionParent| {
            num_nodes + self.branch_indices[parent.source_index] - 1
        };
        let mut cancellation = current_roundoff;
        for entry in &component.nodes[1..] {
            let parent = entry.parent?;
            let target = parent.target_sign * rhs[row(parent)];
            let total = entry.extend(&component.nodes[parent.node_index], target);
            cancellation |= entry.remainder.get().abs() > 8.0 * Value::EPSILON * total.abs();
        }
        cancellation.then(|| {
            component.nodes[1..]
                .iter()
                .map(|entry| {
                    let parent = entry.parent.expect("grounded stack edge");
                    (
                        entry.node - 1,
                        row(parent),
                        entry.relative.get() + entry.remainder.get(),
                    )
                })
                .collect()
        })
    }

    fn floating_constraint_common_mode(
        solution: &[Value],
        component: &VoltageConstraintProjectionComponent,
    ) -> Result<Value, CircuitError> {
        let mut scale: Value = 0.0;
        for entry in &component.nodes {
            let raw = solution[entry.node - 1];
            let sample = (raw - entry.relative.get()) - entry.remainder.get();
            if !sample.is_finite() {
                return Err(CircuitError::InvalidComponent(
                    "independent voltage-source projection overflowed while preserving a floating component common mode"
                        .to_string(),
                ));
            }
            scale = scale.max(sample.abs());
        }
        if scale == 0.0 {
            return Ok(0.0);
        }

        let mut sum = 0.0;
        let mut compensation = 0.0;
        for entry in &component.nodes {
            let normalized =
                ((solution[entry.node - 1] - entry.relative.get()) - entry.remainder.get()) / scale;
            let adjusted = normalized - compensation;
            let next = sum + adjusted;
            compensation = (next - sum) - adjusted;
            sum = next;
        }
        let common_mode = sum / component.nodes.len() as Value * scale;
        if !common_mode.is_finite() {
            return Err(CircuitError::InvalidComponent(
                "independent voltage-source projection produced a non-finite floating common mode"
                    .to_string(),
            ));
        }
        Ok(common_mode)
    }

    fn project_constraint_components(
        &self,
        solution: &mut [Value],
        mut target_value: impl FnMut(usize) -> Option<Value>,
    ) -> Result<bool, CircuitError> {
        if self.names.is_empty() {
            return Ok(false);
        }
        let projection = match &self.constraint_projection {
            VoltageConstraintProjectionState::Ready(projection) => projection,
            VoltageConstraintProjectionState::Invalid(message) => {
                return Err(CircuitError::InvalidComponent(message.clone()));
            }
            VoltageConstraintProjectionState::Uninitialized => {
                return Err(CircuitError::InvalidComponent(
                    "independent voltage-source constraint topology was not finalized".to_string(),
                ));
            }
        };

        if projection.constraints.len() != self.names.len()
            || self.node_pos.len() != self.names.len()
            || self.node_neg.len() != self.names.len()
            || self.dc_values.len() != self.names.len()
            || self.source_specs.len() != self.names.len()
            || self.pwl_records.len() != self.names.len()
            || projection
                .constraints
                .iter()
                .zip(&self.node_pos)
                .zip(&self.node_neg)
                .any(|((constraint, &node_pos), &node_neg)| {
                    constraint.node_pos != node_pos || constraint.node_neg != node_neg
                })
        {
            return Err(CircuitError::InvalidComponent(
                "independent voltage-source topology or value storage changed after finalization"
                    .to_string(),
            ));
        }

        // Stage every projected value before publishing any of them. A bad
        // source, truncated/non-finite solution, or arithmetic overflow thus
        // leaves the caller's complete candidate untouched.
        for component in &projection.components {
            let root = &component.nodes[0];
            root.relative.set(0.0);
            root.remainder.set(0.0);
            if root.node > 0 {
                let Some(&raw) = solution.get(root.node - 1) else {
                    return Err(CircuitError::InvalidComponent(format!(
                        "independent voltage-source projection requires missing node {}",
                        root.node
                    )));
                };
                if !raw.is_finite() {
                    return Err(CircuitError::InvalidComponent(format!(
                        "independent voltage-source projection received a non-finite value at node {}",
                        root.node
                    )));
                }
            }

            for node_index in 1..component.nodes.len() {
                let entry = &component.nodes[node_index];
                let parent = entry
                    .parent
                    .expect("finalized non-root projection node has a parent");
                let Some(target) = target_value(parent.source_index) else {
                    return Err(CircuitError::InvalidComponent(format!(
                        "independent voltage source '{}' has incomplete value storage",
                        self.names
                            .get(parent.source_index)
                            .map(String::as_str)
                            .unwrap_or("<unknown>")
                    )));
                };
                if !target.is_finite() {
                    return Err(CircuitError::InvalidComponent(format!(
                        "independent voltage source '{}' evaluated to a non-finite value",
                        self.names[parent.source_index]
                    )));
                }
                let signed_target = parent.target_sign * target;
                let relative = entry.extend(&component.nodes[parent.node_index], signed_target);
                if !signed_target.is_finite() || !relative.is_finite() {
                    return Err(CircuitError::InvalidComponent(format!(
                        "independent voltage source '{}' overflowed its component projection",
                        self.names[parent.source_index]
                    )));
                }
                let Some(&raw) = solution.get(entry.node - 1) else {
                    return Err(CircuitError::InvalidComponent(format!(
                        "independent voltage-source projection requires missing node {}",
                        entry.node
                    )));
                };
                if !raw.is_finite() {
                    return Err(CircuitError::InvalidComponent(format!(
                        "independent voltage-source projection received a non-finite value at node {}",
                        entry.node
                    )));
                }
            }

            let root_voltage = if component.grounded {
                0.0
            } else {
                Self::floating_constraint_common_mode(solution, component)?
            };
            root.projected.set(root_voltage);
            for node_index in 1..component.nodes.len() {
                let entry = &component.nodes[node_index];
                let projected = (root_voltage + entry.relative.get()) + entry.remainder.get();
                if !projected.is_finite() {
                    return Err(CircuitError::InvalidComponent(format!(
                        "independent voltage-source projection overflowed at node {}",
                        entry.node
                    )));
                }
                entry.projected.set(projected);
            }
        }

        let mut changed = false;
        for component in &projection.components {
            for entry in &component.nodes {
                if entry.node == 0 {
                    continue;
                }
                let value = &mut solution[entry.node - 1];
                let projected = entry.projected.get();
                changed |= projection_changed(*value, projected);
                *value = projected;
            }
        }
        Ok(changed)
    }

    /// Stamp all voltage sources using pre-baked CSC indices
    #[inline]
    pub fn stamp_all_direct(
        &self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        get_branch_idx: impl Fn(usize) -> usize,
    ) {
        for i in 0..self.names.len() {
            let br = get_branch_idx(self.branch_indices[i]);
            let v = self.dc_values[i];

            // Stamp matrix entries using pre-baked indices
            if let Some(idx) = self.csc_indices[i][0] {
                matrix.stamp_direct(idx, 1.0);
            }
            if let Some(idx) = self.csc_indices[i][1] {
                matrix.stamp_direct(idx, 1.0);
            }
            if let Some(idx) = self.csc_indices[i][2] {
                matrix.stamp_direct(idx, -1.0);
            }
            if let Some(idx) = self.csc_indices[i][3] {
                matrix.stamp_direct(idx, -1.0);
            }

            rhs[br - 1] = v;
        }
    }

    /// Stamp voltage sources with scaled values (for source stepping)
    #[inline]
    pub fn stamp_all_direct_scaled(
        &self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        scale: Value,
        get_branch_idx: impl Fn(usize) -> usize,
    ) {
        for i in 0..self.names.len() {
            let br = get_branch_idx(self.branch_indices[i]);
            let v = self.dc_values[i] * scale;

            if let Some(idx) = self.csc_indices[i][0] {
                matrix.stamp_direct(idx, 1.0);
            }
            if let Some(idx) = self.csc_indices[i][1] {
                matrix.stamp_direct(idx, 1.0);
            }
            if let Some(idx) = self.csc_indices[i][2] {
                matrix.stamp_direct(idx, -1.0);
            }
            if let Some(idx) = self.csc_indices[i][3] {
                matrix.stamp_direct(idx, -1.0);
            }

            rhs[br - 1] = v;
        }
    }

    /// Stamp voltage-source branch equations after the node-voltage rows.
    /// Stored branch indices are one-based ordinals, as in direct stamping.
    #[inline]
    pub fn stamp_all(&self, matrix: &mut TripletMatrix, rhs: &mut [Value], num_nodes: usize) {
        for i in 0..self.names.len() {
            let np = self.node_pos[i];
            let nn = self.node_neg[i];
            let ordinal = self.branch_indices[i];
            if ordinal == 0 {
                continue;
            }
            let br = num_nodes + ordinal;
            let v = self.dc_values[i];

            // MNA stamp: add branch equation V(n+) - V(n-) = Vs
            if br > 0 && np > 0 {
                matrix.push(br - 1, np - 1, 1.0);
                matrix.push(np - 1, br - 1, 1.0);
            }
            if br > 0 && nn > 0 {
                matrix.push(br - 1, nn - 1, -1.0);
                matrix.push(nn - 1, br - 1, -1.0);
            }
            if br > 0 {
                rhs[br - 1] = v;
            }
        }
    }

    /// Update voltage source RHS values for transient analysis at time t
    ///
    /// Evaluates time-varying sources (PULSE, SIN, PWL, EXP) at the given time
    /// and updates the RHS vector. Matrix structure is unchanged.
    #[inline]
    pub fn update_transient_rhs(
        &self,
        rhs: &mut [Value],
        time: Value,
        get_branch_idx: impl Fn(usize) -> usize,
    ) {
        self.update_transient_rhs_on_side(rhs, time, get_branch_idx, SourceTimeSide::Published);
    }

    /// Assemble ideal-source constraints for one side of a source event.
    pub(crate) fn update_transient_rhs_on_side(
        &self,
        rhs: &mut [Value],
        time: Value,
        get_branch_idx: impl Fn(usize) -> usize,
        side: SourceTimeSide,
    ) {
        for i in 0..self.names.len() {
            let br = get_branch_idx(self.branch_indices[i]);
            rhs[br - 1] = self.transient_value_at_on_side(i, time, side);
        }
    }

    /// Assemble the rate of the ideal-source constraints on one side of
    /// `time`, in the rows [`Self::update_transient_rhs_on_side`] writes the
    /// values to; `None` where a source has no finite slope.
    pub(crate) fn update_transient_rhs_rate_on_side(
        &self,
        rhs: &mut [Value],
        time: Value,
        get_branch_idx: impl Fn(usize) -> usize,
        side: SourceTimeSide,
    ) -> Option<()> {
        for i in 0..self.names.len() {
            let br = get_branch_idx(self.branch_indices[i]);
            rhs[br - 1] = self.time_derivative_at_on_side(i, time, 1, side)?;
        }
        Some(())
    }

    pub(crate) fn transient_value_at(&self, index: usize, time: Value) -> Value {
        self.transient_value_at_on_side(index, time, SourceTimeSide::Published)
    }

    /// The build-time table and ordering used by `transient_value_at_on_side`.
    pub(crate) fn pwl_snapshot(&self, index: usize) -> PwlSnapshot<'_> {
        self.pwl_records[index].snapshot()
    }

    pub(crate) fn transient_value_at_on_side(
        &self,
        index: usize,
        time: Value,
        side: SourceTimeSide,
    ) -> Value {
        let value = match &self.source_specs[index] {
            Some(spec) => Self::source_time_component_on_side::<false>(
                spec,
                self.source_clock(index, time, side),
                self.transient_context,
                self.pwl_snapshot(index),
                side,
            ),
            None => self.dc_values[index],
        };
        match self.steady_offsets.get(index) {
            Some(offset) => value + offset,
            None => value,
        }
    }

    /// Add `offset` to what source `index` gives at every instant of a
    /// transient run.
    pub(crate) fn offset_steadily(&mut self, index: usize, offset: Value) {
        self.steady_offsets.resize(self.names.len(), 0.0);
        self.steady_offsets[index] += offset;
    }

    pub(crate) fn time_derivative_at(
        &self,
        index: usize,
        time: Value,
        order: usize,
    ) -> Option<Value> {
        self.time_derivative_at_on_side(index, time, order, SourceTimeSide::Published)
    }

    /// Regular one-sided derivative at the original physical timestamp.
    /// Impulses are separate from these finite left/right slopes. Higher
    /// distributional derivatives require an owning descriptor and are not
    /// inferred from a value on either side of a discontinuity.
    pub(crate) fn time_derivative_at_on_side(
        &self,
        index: usize,
        time: Value,
        order: usize,
        side: SourceTimeSide,
    ) -> Option<Value> {
        if side != SourceTimeSide::Published {
            if !time.is_finite() {
                return None;
            }
            let time = self.source_clock(index, time, side);
            return match order {
                0 => Some(self.transient_value_at_on_side(index, time, side)),
                1 => self.source_specs[index].as_ref().map_or(Some(0.0), |spec| {
                    let value = VoltageSources::source_time_component_on_side::<true>(
                        spec,
                        time,
                        self.transient_context,
                        self.pwl_records[index].snapshot(),
                        side,
                    );
                    value.is_finite().then_some(value)
                }),
                _ => self.source_specs[index].as_ref().map_or(Some(0.0), |spec| {
                    Self::higher_time_derivative_on_side(
                        spec,
                        time,
                        order,
                        self.transient_context,
                        self.pwl_records[index].snapshot(),
                        side,
                    )
                }),
            };
        }
        match order {
            0 => Some(self.transient_value_at(index, time)),
            1 => Some(self.right_derivative_at_time(index, time)),
            _ => self.source_specs[index].as_ref().map_or(Some(0.0), |spec| {
                if Self::constant_waveform_over_orbit(
                    spec,
                    time,
                    self.transient_context,
                    self.pwl_records[index].snapshot(),
                ) {
                    Some(0.0)
                } else {
                    Self::higher_time_derivative(spec, time, order, self.transient_context)
                }
            }),
        }
    }

    pub(crate) fn has_regular_periodic_derivative(
        &self,
        index: usize,
        period: Value,
        order: usize,
    ) -> bool {
        self.source_specs[index].as_ref().is_none_or(|spec| {
            Self::regular_periodic_derivative(
                spec,
                period,
                order,
                self.transient_context,
                self.pwl_records[index].snapshot(),
            )
        })
    }

    /// Outgoing slope under the same defaults and PWL snapshot as the voltage.
    pub(crate) fn right_derivative_at_time(&self, index: usize, time: Value) -> Value {
        self.source_specs[index].as_ref().map_or(0.0, |spec| {
            Self::source_time_component::<true>(
                spec,
                time,
                self.transient_context,
                self.pwl_records[index].snapshot(),
            )
        })
    }

    /// The steepest slope any of the sources has over a transient, where all of
    /// them have a known one.
    pub(crate) fn steepest_slope(&self) -> Option<Value> {
        let context = self.transient_context;
        (self.source_specs.iter().flatten())
            .map(|spec| Self::steepest_slope_of(spec, context))
            .try_fold(0.0, |steepest, slope| Some(slope?.max(steepest)))
    }

    /// Maximum absolute change expected from time-varying sources over [t0, t1].
    #[inline]
    pub fn max_expected_delta(&self, t0: Value, t1: Value) -> Value {
        let context = self.transient_context;
        self.source_specs
            .iter()
            .zip(&self.pwl_records)
            .filter_map(|(spec, record)| spec.as_ref().map(|spec| (spec, record.snapshot())))
            .map(|(spec, pwl)| {
                (Self::evaluate_source_at_time_with_context_and_pwl(spec, t1, context, pwl)
                    - Self::evaluate_source_at_time_with_context_and_pwl(spec, t0, context, pwl))
                .abs()
            })
            .fold(0.0, Value::max)
    }

    /// Tightest Xyce device-provided timestep ceiling at `time`.
    ///
    /// Xyce 7.10's VSRC device advertises dynamic ceilings for PULSE and SIN
    /// waveforms. Current sources deliberately do not participate because
    /// Xyce's ISRC device does not advertise device maximum timesteps.
    pub(crate) fn xyce_max_timestep_at(
        &self,
        policy: TimestepPolicy,
        time: Value,
    ) -> Option<Value> {
        if policy != TimestepPolicy::Xyce {
            return None;
        }
        // Omitted frequencies and periods still follow the source's own rules.
        let context = self.transient_context?;

        self.source_specs
            .iter()
            .filter_map(|spec| spec.as_ref())
            .filter_map(|spec| Self::xyce_source_max_timestep_at(spec, time, Some(context)))
            .filter(|step| step.is_finite() && *step > 0.0)
            .reduce(Value::min)
    }

    fn xyce_source_max_timestep_at(
        spec: &crate::netlist::SourceSpec,
        time: Value,
        context: Option<TransientSourceContext>,
    ) -> Option<Value> {
        use crate::netlist::SourceSpec;

        match spec {
            SourceSpec::Distortion { inner, .. } | SourceSpec::RfPort { inner, .. } => {
                Self::xyce_source_max_timestep_at(inner, time, context)
            }
            SourceSpec::DcTransient { transient, .. }
            | SourceSpec::AcTransient { transient, .. }
            | SourceSpec::DcAcTransient { transient, .. } => {
                Self::xyce_source_max_timestep_at(transient, time, context)
            }
            SourceSpec::Pulse { .. } => {
                let (delay, _, _, _, period) = Self::resolve_pulse_timing(spec, context);
                Some(0.1 * if time < delay { delay } else { period })
            }
            SourceSpec::Sin { frequency, .. } => {
                let frequency = Self::resolve_sin_frequency(*frequency, context);
                Some(0.1 / frequency)
            }
            SourceSpec::MultiTone(source) => source
                .tones()
                .iter()
                .map(|tone| tone.frequency)
                .reduce(Value::max)
                .map(|frequency| 0.1 / frequency),
            _ => None,
        }
    }

    #[inline]
    pub fn max_dc_to_transient_delta(&self, time: Value) -> Value {
        let context = self.transient_context;
        self.source_specs
            .iter()
            .enumerate()
            .filter_map(|(idx, spec)| spec.as_ref().map(|spec| (idx, spec)))
            .map(|(idx, spec)| {
                (Self::evaluate_source_at_time_with_context_and_pwl(
                    spec,
                    time,
                    context,
                    self.pwl_records[idx].snapshot(),
                ) - self.dc_values[idx])
                    .abs()
            })
            .fold(0.0, Value::max)
    }

    pub(crate) fn load_pwl_waveform_cached_with_limits(
        path: &str,
        time_scale: Value,
        value_scale: Value,
        time_offset: Value,
        value_offset: Value,
        (wav_channel, data_rule): (Option<u16>, crate::netlist::PwlDataRule),
        resource_limits: crate::resource::ResourceLimits,
    ) -> Result<Arc<crate::device::pwl_file::PwlWaveform>, crate::device::pwl_file::PwlFileError>
    {
        let key = PwlCacheKey::new(
            path,
            time_scale,
            value_scale,
            time_offset,
            value_offset,
            (wav_channel, data_rule),
        );

        if let Some(file_len) = key.file_len {
            let requested = usize::try_from(file_len).unwrap_or(usize::MAX);
            crate::resource::ResourceLimitError::ensure(
                crate::resource::ResourceKind::ExternalDataBytes,
                requested,
                resource_limits.max_external_data_bytes,
            )?;
        }

        let max_cache_bytes = resource_limits.max_shared_cache_bytes;
        let cached = pwl_waveform_cache().read().ok().and_then(|cache| {
            (cache.retained_bytes() <= max_cache_bytes)
                .then(|| cache.get_cloned(&key))
                .flatten()
        });
        let cached = cached.or_else(|| {
            let mut cache = pwl_waveform_cache().write().ok()?;
            cache.enforce_limit(max_cache_bytes);
            cache.get_cloned(&key)
        });
        if let Some(wf) = cached {
            crate::resource::ResourceLimitError::ensure(
                crate::resource::ResourceKind::ExternalDataValues,
                wf.input_rows().saturating_mul(2),
                resource_limits.max_external_data_values,
            )?;
            return Ok(wf);
        }

        // Parse once for each reading of the rows. A differently scaled
        // card sharing that rule can scale a copy of the original parse.
        let unscaled = [time_scale, value_scale, time_offset, value_offset].map(Value::to_bits)
            == [1.0, 1.0, 0.0, 0.0].map(Value::to_bits);
        let parsed = if unscaled {
            #[cfg(test)]
            PWL_PARSES.with(|parses| parses.set(parses.get() + 1));
            crate::device::pwl_file::load_pwl_file_with_rule(
                path,
                wav_channel,
                data_rule,
                resource_limits,
            )?
        } else {
            let parse = Self::load_pwl_waveform_cached_with_limits(
                path,
                1.0,
                1.0,
                0.0,
                0.0,
                (wav_channel, data_rule),
                resource_limits,
            )?;
            crate::device::pwl_file::PwlWaveform::clone(&parse)
        };
        let waveform =
            Arc::new(parsed.with_scaling(time_scale, value_scale, time_offset, value_offset));

        if let Ok(mut cache) = pwl_waveform_cache().write() {
            let retained_bytes = pwl_waveform_cache_entry_bytes(&key, &waveform);
            let entry =
                cache.insert_or_get(key, Arc::clone(&waveform), retained_bytes, max_cache_bytes);
            crate::resource::ResourceLimitError::ensure(
                crate::resource::ResourceKind::ExternalDataValues,
                entry.input_rows().saturating_mul(2),
                resource_limits.max_external_data_values,
            )?;
            return Ok(entry);
        }

        Ok(waveform)
    }

    fn log_pwl_error_once(key: PwlCacheKey, msg: &str, max_cache_bytes: usize) {
        if let Ok(mut logged) = pwl_error_log_cache().write() {
            logged.enforce_limit(max_cache_bytes);
            if logged.get(&key).is_none() {
                let retained_bytes = crate::resource::estimated_cache_entry_bytes::<PwlCacheKey, ()>(
                    pwl_key_dynamic_bytes(&key),
                    0,
                );
                logged.insert_or_get(key, (), retained_bytes, max_cache_bytes);
                log::warn!("{}", msg);
            }
            return;
        }
        log::warn!("{}", msg);
    }

    /// Value of an independent source at a point in time, under a dialect or
    /// under full [`crate::netlist::SourceRules`].
    ///
    /// Waveform previews and source inspectors need the engine's own
    /// interpretation of `PULSE`/`SIN`/`PWL`, including dialect differences
    /// and whose defaults fill the fields a card leaves out.
    pub fn evaluate_source_spec_at_time_with_dialect(
        spec: &crate::netlist::SourceSpec,
        time: Value,
        tstep: Value,
        tstop: Value,
        rules: impl Into<crate::netlist::SourceRules>,
    ) -> Value {
        let context = Self::stateless_preview_context(tstep, tstop, rules.into());
        Self::evaluate_source_at_time_with_context(
            &preview_spec(spec, context),
            time,
            Some(context),
        )
    }

    /// [`Self::evaluate_source_spec_at_time_with_dialect`] for many instants
    /// of one transient: the source is made ready once, as a run's build
    /// makes it ready, so a preview reading a `PWL FILE=` table at a thousand
    /// instants looks the file up once, not a thousand times.
    #[must_use]
    pub fn prepare_source_spec_with_dialect(
        spec: &crate::netlist::SourceSpec,
        tstep: Value,
        tstop: Value,
        rules: impl Into<crate::netlist::SourceRules>,
    ) -> PreparedSourceSpec<'_> {
        Self::prepare_source_spec_with_max_step(spec, tstep, tstop, None, rules)
    }

    /// Prepare a source with an optional authored transient TMAX.
    pub fn prepare_source_spec_with_max_step(
        spec: &crate::netlist::SourceSpec,
        tstep: Value,
        tstop: Value,
        maximum: Option<Value>,
        rules: impl Into<crate::netlist::SourceRules>,
    ) -> PreparedSourceSpec<'_> {
        let mut context = Self::stateless_preview_context(tstep, tstop, rules.into());
        context.ltspice_exp_step =
            Some(SourceTimeBasis::ltspice_step(tstep, context.tstop, maximum));
        PreparedSourceSpec {
            spec: preview_spec(spec, context),
            context,
            pwl: PwlRecord::new(Some(spec), loaded_pwl_file(spec, context.resource_limits)),
        }
    }

    /// The transient a caller with no integration controller resolves omitted
    /// waveform fields against.
    ///
    /// Every entry point that evaluates or resolves a spec for a preview goes
    /// through here, so the fail-safe step and stop a preview falls back to
    /// are stated once rather than once per entry point.
    fn stateless_preview_context(
        tstep: Value,
        tstop: Value,
        rules: crate::netlist::SourceRules,
    ) -> TransientSourceContext {
        TransientSourceContext {
            ltspice_exp_step: (tstep == 0.0)
                .then(|| SourceTimeBasis::ltspice_step(tstep, tstop, None)),
            tstep: if tstep.is_finite() && tstep > 0.0 {
                tstep
            } else {
                1e-12
            },
            tstop: if tstop.is_finite() && tstop > 0.0 {
                tstop
            } else {
                1e99
            },
            rules,
            xyce_breakpoint_tolerance: None,
            resource_limits: crate::resource::ResourceLimits::default(),
        }
    }

    /// The frequency a `SIN` card actually runs at under this transient.
    ///
    /// An omitted FREQ, or a zero one under the ngspice dialect, can resolve
    /// to `1 / TSTOP`, so a surface that
    /// states a sine's frequency beside its curve has to ask the engine what
    /// the substitution came out as rather than reading the card. Same
    /// resolution the evaluator uses; only the way the transient is named
    /// differs, because a preview has no integration state to take it from.
    pub fn resolve_sin_frequency_with_dialect(
        frequency: Value,
        tstep: Value,
        tstop: Value,
        rules: impl Into<crate::netlist::SourceRules>,
    ) -> Value {
        Self::resolve_sin_frequency(
            frequency,
            Some(Self::stateless_preview_context(tstep, tstop, rules.into())),
        )
    }

    /// `SFFM`'s carrier, modulating frequency and modulation index as this
    /// transient resolves them, in that order.
    ///
    /// The ngspice dialect clamps MDI against the resolved `FC/FM` ratio
    /// rather than against the authored one, which is why the three come back
    /// together: reporting a modulation index that was computed from a
    /// different pair of frequencies than the ones beside it would be
    /// arithmetic nobody can check.
    pub fn resolve_sffm_parameters_with_dialect(
        carrier_freq: Value,
        modulation_index: Value,
        signal_freq: Value,
        tstep: Value,
        tstop: Value,
        rules: impl Into<crate::netlist::SourceRules>,
    ) -> (Value, Value, Value) {
        Self::sffm_parameters(
            carrier_freq,
            modulation_index,
            signal_freq,
            Some(Self::stateless_preview_context(tstep, tstop, rules.into())),
        )
    }

    /// `AM`'s modulating and carrier frequencies as this transient resolves
    /// them, in that order.
    ///
    /// The order is the card's: `AM(VO VMO VMA FM FC …)` names the modulating
    /// frequency first, and swapping them here would put the 5/TSTOP default
    /// where the 500/TSTOP one belongs.
    pub fn resolve_am_frequencies_with_dialect(
        modulating_freq: Value,
        carrier_freq: Value,
        tstep: Value,
        tstop: Value,
        rules: impl Into<crate::netlist::SourceRules>,
    ) -> (Value, Value) {
        Self::am_frequencies(
            modulating_freq,
            carrier_freq,
            Some(Self::stateless_preview_context(tstep, tstop, rules.into())),
        )
    }

    #[inline]
    fn pulse_step_default(context: Option<TransientSourceContext>) -> Value {
        context.map(|ctx| ctx.tstep).unwrap_or(1e-12).max(1e-18)
    }

    #[inline]
    fn pulse_stop_default(context: Option<TransientSourceContext>) -> Value {
        context.map(|ctx| ctx.tstop).unwrap_or(1e99).max(1e-18)
    }

    #[inline]
    fn pulse_dialect(context: Option<TransientSourceContext>) -> crate::config::SpiceDialect {
        Self::source_rules(context).dialect
    }

    #[inline]
    fn source_rules(context: Option<TransientSourceContext>) -> crate::netlist::SourceRules {
        context.map(|ctx| ctx.rules).unwrap_or_default()
    }

    /// QSPICE, LTspice and Xyce read SFFM's first five values only. TD, both
    /// phases and the zero output through TD belong to the ngspice dialect.
    #[inline]
    fn sffm_reads_delay(context: Option<TransientSourceContext>) -> bool {
        Self::pulse_dialect(context) == crate::config::SpiceDialect::Ngspice
    }

    /// The value an omitted `field` takes under `context`'s rules and
    /// analysis. With no transient, a time default falls back to the
    /// fail-safe step and stop, and a frequency to cycles over 1 ms.
    #[inline]
    fn omitted_default(
        field: crate::netlist::OmittedField,
        context: Option<TransientSourceContext>,
        rise_delay: Value,
    ) -> Value {
        let rule = Self::source_rules(context).default_for(field);
        let stop = if let crate::netlist::DefaultRule::CyclesOverTstop(_) = rule {
            context
                .map(|ctx| ctx.tstop)
                .filter(|tstop| tstop.is_finite() && *tstop > 0.0)
                .unwrap_or(1e-3)
        } else {
            Self::pulse_stop_default(context)
        };
        rule.value(Self::pulse_step_default(context), stop, rise_delay)
    }

    #[inline]
    fn resolve_sin_frequency(frequency: Value, context: Option<TransientSourceContext>) -> Value {
        // Xyce 7.10 and LTspice 26 keep an authored zero (measured); the
        // ngspice manual (§4.1) gives a zero field its default, as ngspice-47
        // runs it.
        if frequency.is_nan() {
            Self::omitted_default(crate::netlist::OmittedField::SinFrequency, context, 0.0)
        } else if frequency != 0.0
            || Self::pulse_dialect(context) != crate::config::SpiceDialect::Ngspice
        {
            frequency
        } else {
            context
                .map(|ctx| ctx.tstop)
                .filter(|tstop| tstop.is_finite() && *tstop > 0.0)
                .map_or(1e3, |tstop| 1.0 / tstop)
        }
    }

    /// A frequency scaled to the analysis, `cycles / tstop`, for an authored
    /// zero that a dialect reads as its default.
    #[inline]
    fn modulated_frequency_default(
        cycles: Value,
        context: Option<TransientSourceContext>,
    ) -> Value {
        context
            .map(|ctx| ctx.tstop)
            .filter(|tstop| tstop.is_finite() && *tstop > 0.0)
            .map(|tstop| cycles / tstop)
            .unwrap_or(cycles * 1e3)
    }

    /// Drop whole cycles of prehistory first. During the first period of
    /// the run there is at most one wrap. After it, subtract its clock from
    /// the sample directly: adding a nearly full period to both would erase
    /// an entire narrow ramp. Retain the published first-endpoint convention
    /// when the sample lies on the wrap.
    #[inline]
    fn pulse_elapsed(time: Value, delay: Value, period: Value) -> Value {
        if delay < 0.0 && period > 0.0 && time >= 0.0 {
            let advance = if delay < -period {
                (-delay) % period
            } else {
                -delay
            };
            if time < period && period.is_finite() {
                let wrap = period - advance;
                if time > wrap {
                    return time - wrap;
                }
                if time == wrap {
                    return period;
                }
                return (time + advance).min(period.next_down());
            }
            let elapsed = time + advance;
            if elapsed.is_infinite() && period.is_finite() {
                // At least one full period is already included.
                time - (period - advance)
            } else {
                elapsed
            }
        } else {
            time - delay
        }
    }

    /// First active cycle and final cutoff for an independent PULSE.
    /// A preview may enter far into an advanced train, including a short
    /// final cycle when the authored count is fractional.
    #[doc(hidden)]
    pub fn pulse_event_bounds(
        delay: Value,
        period: Value,
        maximum_offset: Value,
        pulse_count: Value,
        timing_rule: crate::netlist::PulseTimingRule,
    ) -> (Value, Value) {
        (
            Self::first_pulse_event_cycle(delay, period, maximum_offset),
            Self::pulse_train_end(
                delay,
                period,
                maximum_offset,
                pulse_count,
                timing_rule,
                None,
            ),
        )
    }

    /// The last clock of a bounded train. Retain the small residual if
    /// the authored count almost cancels a large negative delay.
    #[inline]
    pub(crate) fn pulse_train_end(
        delay: Value,
        period: Value,
        maximum_offset: Value,
        pulse_count: Value,
        timing_rule: crate::netlist::PulseTimingRule,
        sample: Option<Value>,
    ) -> Value {
        if !(pulse_count > 0.0 && period.is_finite() && period > 0.0) {
            return Value::INFINITY;
        }
        let end = period.mul_add(pulse_count, delay);
        if delay >= 0.0 || end <= 0.0 {
            return end;
        }
        // QSPICE considers the pulse expired at startup when the
        // rounded duration exactly equals the advance. A fused
        // residual here could invent a short pulse after zero.
        if timing_rule == crate::netlist::PulseTimingRule::Qspice && period * pulse_count == -delay
        {
            return 0.0;
        }
        // After dropping negative cycles, the first positive start can
        // itself be rounded. An integer count must stop on that grid's
        // reset, or the next pulse can start for a single clock.
        // During sampling the adjustment matters only in the final period.
        if delay < -maximum_offset
            && sample.is_none_or(|time| time + period >= end)
            && pulse_count.fract() == 0.0
        {
            let origin = Self::first_pulse_event_cycle(delay, period, maximum_offset);
            if origin > 0.0 {
                let cycle = ((end - origin) / period).round();
                // Allow for rounding in the endpoint, subtraction and
                // quotient. Beyond this range keep the fused endpoint.
                if (0.0..(1_u64 << 50) as Value).contains(&cycle) {
                    return period.mul_add(cycle, origin);
                }
            }
        }
        end
    }

    #[inline]
    fn resolve_pulse_timing(
        spec: &crate::netlist::SourceSpec,
        context: Option<TransientSourceContext>,
    ) -> (Value, Value, Value, Value, Value) {
        Self::resolve_source_pulse_timing_with_defaults(
            spec,
            Self::pulse_step_default(context),
            Self::pulse_stop_default(context),
            Self::source_rules(context),
        )
        .expect("PULSE source")
    }

    /// QSPICE holds V2 indefinitely when PW is absent. A duration equal
    /// to TSTOP can expire during a negative advance or after a restart.
    #[doc(hidden)]
    #[inline]
    pub fn pulse_holds_v2(spec: &crate::netlist::SourceSpec) -> bool {
        matches!(
            spec,
            crate::netlist::SourceSpec::Pulse {
                timing_rule: crate::netlist::PulseTimingRule::Qspice,
                width, period, ..
            } if width.is_nan() && period.is_nan()
        )
    }

    /// Resolve a PULSE card's TD, TR, TF, PW and PER, including its own
    /// input profile. Non-pulse specifications return `None`. A zero
    /// period plays once. See [`Self::pulse_holds_v2`] for a held step.
    #[inline]
    pub fn resolve_source_pulse_timing_with_defaults(
        spec: &crate::netlist::SourceSpec,
        step_default: Value,
        stop_default: Value,
        rules: impl Into<crate::netlist::SourceRules>,
    ) -> Option<(Value, Value, Value, Value, Value)> {
        use crate::netlist::{PulseTimingRule, SourceSpec};
        let SourceSpec::Pulse {
            delay,
            rise,
            fall,
            width,
            period,
            timing_rule,
            ..
        } = spec
        else {
            return None;
        };
        let (td, mut tr, mut tf, pw, mut per) = Self::resolve_pulse_timing_with_defaults(
            *delay,
            *rise,
            *fall,
            *width,
            *period,
            step_default,
            stop_default,
            rules,
        );
        if *timing_rule == PulseTimingRule::Qspice && (*rise == 0.0 || *fall == 0.0) {
            // With an omitted width the step is ideal. With PW supplied,
            // QSPICE limits an automatic edge to 0.01% of the run, 1% of
            // the high interval and 0.5% of the authored period. A zero PW
            // or PER imposes no cap.
            let mut edge = if width.is_nan() {
                0.0
            } else {
                stop_default / 10_000.0
            };
            if *width > 0.0 {
                edge = edge.min(*width / 100.0);
            }
            if *period > 0.0 {
                edge = edge.min(*period / 200.0);
            }
            if *rise == 0.0 {
                tr = edge;
            }
            if *fall == 0.0 {
                tf = edge;
            }
        }
        // Explicit PER=0 repeats at TR+PW+TF. An omitted PER never
        // repeats, even when a negative delay advances the pulse.
        if *timing_rule == PulseTimingRule::Qspice {
            if period.is_nan() {
                per = 0.0;
            } else if *period >= 0.0 {
                per = period.max(tr + pw + tf);
            }
        }
        Some((td, tr, tf, pw, per))
    }

    /// `PULSE` timing with defaults substituted for omitted fields, against
    /// explicit TSTEP and TSTOP. Shared with breakpoint scheduling so accepted
    /// timesteps land on the same edges the waveform actually produces.
    ///
    /// An omitted field takes the default `rules` choose
    /// ([`crate::netlist::SourceRules::default_for`]); a PW left out after
    /// both edges is its own field, because LTspice runs that card as one
    /// triangle while holding V2 when the fall is left out too. An authored
    /// field is read by the dialect: Xyce keys every timing default off whether
    /// the field was authored, so an explicit zero rise or fall is an ideal
    /// edge and an explicit zero period a one-shot. ngspice's manual (§4.1)
    /// gives a zero TR, TF or PER its default, TSTEP or TSTOP, and vsrcload.c
    /// does the same for a negative one. RSpice's own reading gives a zero edge
    /// TSTEP and repeats a zero period on TR + PW + TF, as LTspice 26 does
    /// (measured). Every dialect keeps an authored zero PW, as ngspice-47,
    /// Xyce 7.10 and LTspice 26 all do, and an authored finite delay, including
    /// a negative one, which advances the waveform.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub fn resolve_pulse_timing_with_defaults(
        delay: Value,
        rise: Value,
        fall: Value,
        width: Value,
        period: Value,
        step_default: Value,
        stop_default: Value,
        rules: impl Into<crate::netlist::SourceRules>,
    ) -> (Value, Value, Value, Value, Value) {
        use crate::netlist::OmittedField;
        let rules = rules.into();
        let xyce = rules.dialect == crate::config::SpiceDialect::Xyce;
        let omitted = |field: OmittedField| {
            rules
                .default_for(field)
                .value(step_default, stop_default, 0.0)
        };
        let td = if delay.is_finite() { delay } else { 0.0 };
        let edge = |authored: Value, field: OmittedField| {
            if authored.is_nan() {
                omitted(field)
            } else if xyce || authored > 0.0 {
                authored
            } else {
                step_default
            }
        };
        let tr = edge(rise, OmittedField::PulseRise);
        let tf = edge(fall, OmittedField::PulseFall);
        let pw = if width.is_nan() {
            omitted(if fall.is_nan() {
                OmittedField::PulseWidth
            } else {
                OmittedField::PulseWidthAfterEdges
            })
        } else if xyce || width >= 0.0 {
            width
        } else {
            0.0
        };
        let per = if period.is_nan() {
            omitted(OmittedField::PulsePeriod)
        } else if xyce || period > 0.0 {
            period
        } else if rules.dialect == crate::config::SpiceDialect::Ngspice {
            stop_default
        } else {
            tr + pw + tf
        };

        (td, tr, tf, pw, per)
    }

    /// Resolve EXP timing defaults under `context`'s rules.
    #[inline]
    fn resolve_exp_timing(
        spec: &crate::netlist::SourceSpec,
        context: Option<TransientSourceContext>,
    ) -> (Value, Value, Value, Value) {
        Self::resolve_exp_timing_on_basis(
            spec,
            SourceTimeBasis {
                tstep: Self::pulse_step_default(context),
                tstop: Self::pulse_stop_default(context),
                ltspice_exp_step: context.and_then(|ctx| ctx.ltspice_exp_step),
            },
            Self::source_rules(context),
        )
        .expect("EXP source")
    }

    /// Resolve the two absolute onset clocks and time constants of a
    /// six-field EXP, retaining its own input profile across library scopes.
    #[inline]
    pub fn resolve_source_exp_timing_with_defaults(
        spec: &crate::netlist::SourceSpec,
        step: Value,
        stop: Value,
        maximum: Option<Value>,
        rules: impl Into<crate::netlist::SourceRules>,
    ) -> Option<(Value, Value, Value, Value)> {
        let mut basis = SourceTimeBasis::new(step, stop);
        basis.ltspice_exp_step = Some(SourceTimeBasis::ltspice_step(step, stop, maximum));
        Self::resolve_exp_timing_on_basis(spec, basis, rules.into())
    }

    #[inline]
    pub(crate) fn resolve_exp_timing_on_basis(
        spec: &crate::netlist::SourceSpec,
        basis: SourceTimeBasis,
        rules: crate::netlist::SourceRules,
    ) -> Option<(Value, Value, Value, Value)> {
        use crate::netlist::{ExpTimingRule, SourceRules, SourceSimulator, SourceSpec};
        let SourceSpec::Exp {
            td1,
            tau1,
            td2,
            tau2,
            timing_rule,
            ..
        } = spec
        else {
            return None;
        };
        let profile =
            |source| SourceRules::new(crate::config::SpiceDialect::BestAvailable, Some(source));
        let rules = match timing_rule {
            ExpTimingRule::Dialect => rules,
            ExpTimingRule::Qspice => profile(SourceSimulator::Qspice),
            ExpTimingRule::Ltspice => profile(SourceSimulator::Ltspice),
        };
        let (rise, mut rise_tau, mut fall, mut fall_tau) = Self::resolve_exp_timing_with_defaults(
            *td1,
            *tau1,
            *td2,
            *tau2,
            basis.tstep.max(1e-18),
            rules,
        );
        if *timing_rule == ExpTimingRule::Qspice && fall.is_finite() {
            // Add the authored relative delay only after resolving omissions.
            // A resulting absolute zero is a real clock.
            fall = rise + td2;
        } else if *timing_rule == ExpTimingRule::Ltspice {
            let step = basis
                .ltspice_exp_step
                .unwrap_or_else(|| SourceTimeBasis::ltspice_step(basis.tstep, basis.tstop, None));
            if td2.is_nan() || *td2 == 0.0 {
                fall = rise + step;
            }
            if timing_rule.first_edge(rise, fall) < rise && tau2.is_nan() {
                // LTspice applies a lone TAU to the earlier onset.
                std::mem::swap(&mut rise_tau, &mut fall_tau);
            }
            if rise_tau == 0.0 {
                rise_tau = step;
            }
            if fall_tau == 0.0 {
                fall_tau = step;
            }
        }
        Some((rise, rise_tau, fall, fall_tau))
    }

    /// `EXP` timing with defaults substituted for omitted fields.
    ///
    /// Public for the same reason [`Self::resolve_pulse_timing_with_defaults`]
    /// is: the two time constants an exponential actually runs with are what a
    /// preview states beside its curve, and every one of the four fields has a
    /// substitution the card does not show.
    ///
    /// An omitted field takes the default `rules` choose; a fall that never
    /// comes (QSPICE's omitted TD2 or TAU2) is an infinite TD2 and TAU2. An
    /// authored zero is read by the dialect: the ngspice manual (§4.1) reads
    /// it as omitted, Xyce 7.10 keeps it (measured), and RSpice's own rules
    /// treat a zero time constant as an ideal step and start a zero TD2
    /// at TD1. Explicit source profiles use the card-aware resolver. TD1's
    /// default is 0 everywhere, so a zero TD1 stands in every dialect.
    pub fn resolve_exp_timing_with_defaults(
        td1: Value,
        tau1: Value,
        td2: Value,
        tau2: Value,
        step: Value,
        rules: impl Into<crate::netlist::SourceRules>,
    ) -> (Value, Value, Value, Value) {
        use crate::netlist::OmittedField;
        let rules = rules.into();
        let dialect = rules.dialect;
        let td1 = if td1.is_nan() {
            rules
                .default_for(OmittedField::ExpRiseDelay)
                .value(step, Value::NAN, 0.0)
        } else {
            td1
        };
        let resolve = |authored: Value, field: OmittedField| {
            let omitted = || rules.default_for(field).value(step, Value::NAN, td1);
            if authored.is_nan() {
                omitted()
            } else if authored != 0.0 {
                authored
            } else {
                match dialect {
                    crate::config::SpiceDialect::Ngspice => omitted(),
                    crate::config::SpiceDialect::Xyce => authored,
                    crate::config::SpiceDialect::BestAvailable => {
                        if field == OmittedField::ExpFallDelay {
                            td1
                        } else {
                            authored
                        }
                    }
                }
            }
        };
        let tau1 = resolve(tau1, OmittedField::ExpRiseTau);
        let td2 = resolve(td2, OmittedField::ExpFallDelay);
        let tau2 = resolve(tau2, OmittedField::ExpFallTau);
        if td2.is_infinite() || tau2.is_infinite() {
            return (td1, tau1, Value::INFINITY, Value::INFINITY);
        }
        (td1, tau1, td2, tau2)
    }

    #[inline]
    fn evaluate_source_at_time_with_context(
        spec: &crate::netlist::SourceSpec,
        time: Value,
        context: Option<TransientSourceContext>,
    ) -> Value {
        Self::evaluate_source_at_time_with_context_and_pwl(
            spec,
            time,
            context,
            PwlSnapshot::default(),
        )
    }

    #[inline]
    fn evaluate_source_at_time_with_context_and_pwl(
        spec: &crate::netlist::SourceSpec,
        time: Value,
        context: Option<TransientSourceContext>,
        pwl_waveform: PwlSnapshot<'_>,
    ) -> Value {
        Self::source_time_component::<false>(spec, time, context, pwl_waveform)
    }

    /// Enforce voltage source constraints on solution vector after force-accept
    ///
    /// When Newton iteration fails to converge and we force-accept a solution,
    /// the voltage source node values may not satisfy V(n+) - V(n-) = Vs.
    /// This method corrects the solution vector to enforce this constraint
    /// for display purposes and to prevent drift.
    pub fn enforce_voltage_constraints(
        &self,
        solution: &mut [Value],
        time: Value,
    ) -> Result<bool, CircuitError> {
        self.enforce_voltage_constraints_on_side(solution, time, SourceTimeSide::Published)
    }

    /// Use the same side for ideal-constraint projection as for source stamping.
    pub(crate) fn enforce_voltage_constraints_on_side(
        &self,
        solution: &mut [Value],
        time: Value,
        side: SourceTimeSide,
    ) -> Result<bool, CircuitError> {
        self.project_constraint_components(solution, |source_index| {
            (source_index < self.names.len())
                .then(|| self.transient_value_at_on_side(source_index, time, side))
        })
    }

    /// [`Self::enforce_voltage_constraints_on_side`] with every source's value
    /// at that time already taken.
    pub(crate) fn enforce_voltage_constraint_values(
        &self,
        solution: &mut [Value],
        values: &[Value],
    ) -> Result<bool, CircuitError> {
        if let Some(changed) = self.set_held_nodes(solution, values) {
            return Ok(changed);
        }
        if self.holds_to_rounding(solution, values) {
            return Ok(false);
        }
        self.project_constraint_components(solution, |source_index| {
            values.get(source_index).copied()
        })
    }

    /// Whether every source has its voltage across it in `solution` already:
    /// exactly where it holds a node against ground, and where it floats, to
    /// the rounding of its two nodes' voltages, which a projection is subject
    /// to as well. Newton's corrections leave a floating source that close.
    fn holds_to_rounding(&self, solution: &[Value], values: &[Value]) -> bool {
        let at = |node: usize| match node {
            0 => Some(0.0),
            node => solution.get(node - 1).copied(),
        };
        matches!(
            self.constraint_projection,
            VoltageConstraintProjectionState::Ready(_)
        ) && values.len() == self.names.len()
            && self.node_pos.len() == values.len()
            && self.node_neg.len() == values.len()
            && (self.node_pos.iter().zip(&self.node_neg).zip(values)).all(
                |((&node_pos, &node_neg), value)| {
                    let (Some(positive), Some(negative)) = (at(node_pos), at(node_neg)) else {
                        return false;
                    };
                    let rounding = if node_pos == 0 || node_neg == 0 {
                        0.0
                    } else {
                        2.0 * Value::EPSILON * (positive.abs() + negative.abs())
                    };
                    ((positive - negative) - value).abs() <= rounding
                },
            )
    }

    /// [`Self::project_constraint_components`] where every source holds one
    /// node against ground. None, with `solution` untouched, where one does
    /// not or a value is missing or not finite.
    fn set_held_nodes(&self, solution: &mut [Value], values: &[Value]) -> Option<bool> {
        let VoltageConstraintProjectionState::Ready(projection) = &self.constraint_projection
        else {
            return None;
        };
        let held = projection.held_nodes.as_deref()?;
        let sources = self.node_pos.iter().zip(&self.node_neg);
        let mut stands = true;
        if held.len() != self.names.len()
            || values.len() != held.len()
            || sources.len() != held.len()
            || !held.iter().zip(sources).zip(values).all(
                |((held, (&node_pos, &node_neg)), value)| {
                    let Some(before) = solution.get(held.node - 1) else {
                        return false;
                    };
                    stands &= before.to_bits() == held.projected(*value).to_bits();
                    node_pos + node_neg == held.node
                        && (if held.sign > 0.0 { node_neg } else { node_pos }) == 0
                        && value.is_finite()
                        && before.is_finite()
                },
            )
        {
            return None;
        }
        if stands {
            return Some(false);
        }
        let mut changed = false;
        for (held, value) in held.iter().zip(values) {
            let node = &mut solution[held.node - 1];
            let projected = held.projected(*value);
            changed |= projection_changed(*node, projected);
            *node = projected;
        }
        Some(changed)
    }

    /// Enforce operating-point voltage-source constraints.
    ///
    /// Combined sources such as `DC 1.2 AC 1 SIN(...)` use their explicit DC
    /// value for OP/DC analyses; transient waveform evaluation is reserved for
    /// time-domain projection.
    pub fn enforce_dc_voltage_constraints(
        &self,
        solution: &mut [Value],
    ) -> Result<bool, CircuitError> {
        self.project_constraint_components(solution, |source_index| {
            self.dc_values.get(source_index).copied()
        })
    }

    /// Enforce the scaled DC voltage-source constraints used by source stepping.
    pub fn enforce_scaled_dc_voltage_constraints(
        &self,
        solution: &mut [Value],
        scale: Value,
    ) -> Result<bool, CircuitError> {
        let scale = if scale.is_finite() { scale } else { 1.0 };
        self.project_constraint_components(solution, |source_index| {
            self.dc_values.get(source_index).map(|value| value * scale)
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn evaluate_pat_source(
        vhi: Value,
        vlo: Value,
        delay: Value,
        rise: Value,
        fall: Value,
        sample: Value,
        data: &crate::netlist::PatData,
        repeat_count: i32,
        time: Value,
    ) -> Value {
        Self::pat_time_component::<false>(
            vhi,
            vlo,
            delay,
            rise,
            fall,
            sample,
            data,
            repeat_count,
            time,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn pat_time_component<const DERIVATIVE: bool>(
        vhi: Value,
        vlo: Value,
        delay: Value,
        rise: Value,
        fall: Value,
        sample: Value,
        data: &crate::netlist::PatData,
        repeat_count: i32,
        time: Value,
    ) -> Value {
        let Some(bits) = data.bits() else {
            return 0.0;
        };
        let bit_count = bits.len();
        let first_bit = bits[0];
        let last_bit = bits[bit_count - 1];
        if ![vhi, vlo, delay, rise, fall, sample, time]
            .into_iter()
            .all(Value::is_finite)
            || rise <= 0.0
            || fall <= 0.0
            || sample <= 0.0
        {
            return 0.0;
        }

        let first_value = if first_bit == b'1' { vhi } else { vlo };
        let first_plateau_time = if first_bit == b'1' {
            0.5 * rise
        } else {
            0.5 * fall
        };
        let pattern_duration = bit_count as Value * sample;
        let second_last_time = pattern_duration
            - if last_bit == b'1' {
                0.5 * fall
            } else {
                0.5 * rise
            };
        let second_last_value = if last_bit == b'1' { vhi } else { vlo };
        let last_value = Self::pat_seam_value(vhi, vlo, first_bit, last_bit);

        let first_clock = delay + first_plateau_time;
        if time < first_clock || (!DERIVATIVE && time == first_clock) {
            return if DERIVATIVE { 0.0 } else { first_value };
        }

        let (origin, final_start) = Self::pat_cycle_bounds(delay, pattern_duration, repeat_count);
        if time >= final_start + second_last_time {
            return if DERIVATIVE { 0.0 } else { second_last_value };
        }

        let base = if time < 0.0 { delay } else { origin };
        let elapsed = time - base;
        // This bounds the error in the physical event clock. It only
        // selects an evaluator and never moves the sample to a knot.
        let uncertainty = if base == 0.0 && elapsed < pattern_duration {
            0.0
        } else {
            time.abs().max(base.abs()) * (4.0 * Value::EPSILON)
        };
        let mut source_time = elapsed;
        if elapsed >= pattern_duration {
            // Opposite finite clocks can overflow their unwrapped age.
            // Evaluate directly from the neighbouring physical starts.
            if !elapsed.is_finite() {
                return Self::pat_limit::<DERIVATIVE>(
                    [vhi, vlo],
                    [delay, rise, fall, sample],
                    data,
                    repeat_count,
                    time,
                    SourceTimeSide::RightLimit,
                );
            }
            let cycle = (elapsed / pattern_duration).floor();
            source_time = if !DERIVATIVE {
                // Recover the low part of time - base (FastTwoSum). A fused
                // reduction retains it even millions of patterns later.
                let error = if time.abs() >= base.abs() {
                    (time - elapsed) - base
                } else {
                    time - (elapsed + base)
                };
                (-cycle).mul_add(pattern_duration, elapsed) + error
            } else {
                elapsed - cycle * pattern_duration
            };
        }
        let (raw, near_clock) = Self::interpolate_pat_points::<DERIVATIVE>(
            vhi,
            vlo,
            rise,
            fall,
            sample,
            bits,
            source_time,
            last_value,
            uncertainty,
        );
        if near_clock {
            let physical = Self::pat_limit::<DERIVATIVE>(
                [vhi, vlo],
                [delay, rise, fall, sample],
                data,
                repeat_count,
                time,
                SourceTimeSide::RightLimit,
            );
            if physical.is_finite() {
                return physical;
            }
        }
        raw
    }

    #[allow(clippy::too_many_arguments)]
    fn interpolate_pat_points<const DERIVATIVE: bool>(
        vhi: Value,
        vlo: Value,
        rise: Value,
        fall: Value,
        sample: Value,
        bits: &[u8],
        time: Value,
        last_value: Value,
        uncertainty: Value,
    ) -> (Value, bool) {
        let mut previous: Option<(Value, Value)> = None;
        let mut result = if DERIVATIVE { 0.0 } else { last_value };
        let mut found = false;
        let mut near_clock = time < 0.0;
        Self::visit_pat_region(
            [vhi, vlo],
            [rise, fall, sample],
            bits,
            Some((time, uncertainty)),
            |point_time, point_value| {
                if found {
                    return;
                }
                if time < point_time {
                    result = if let Some((time1, value1)) = previous {
                        let dt = point_time - time1;
                        // A narrow ramp can lose more than 20 of the 52
                        // fraction bits even in a single cycle's local time.
                        // Evaluate that ramp from the physical clock too.
                        near_clock = time - time1 < uncertainty
                            || point_time - time < uncertainty
                            || (!DERIVATIVE
                                && uncertainty > 0.0
                                && value1 != point_value
                                && dt * 2_f64.powi(20) < point_time);
                        if DERIVATIVE {
                            if dt == 0.0 {
                                Value::NAN
                            } else if !dt.is_finite() || !(point_value - value1).is_finite() {
                                sides::segment_component::<true>(
                                    time,
                                    (time1, value1),
                                    (point_time, point_value),
                                )
                            } else {
                                (point_value - value1) / dt
                            }
                        } else if dt == 0.0 {
                            point_value
                        } else {
                            crate::numerics::interpolate_segment(
                                (time1, value1),
                                (point_time, point_value),
                                time,
                            )
                        }
                    } else {
                        if DERIVATIVE { 0.0 } else { point_value }
                    };
                    found = true;
                } else {
                    previous = Some((point_time, point_value));
                }
            },
        );
        (result, near_clock || !found)
    }

    fn pat_seam_value(vhi: Value, vlo: Value, first: u8, last: u8) -> Value {
        if first == last {
            return if first == b'1' { vhi } else { vlo };
        }
        // Xyce uses half the difference across the seam, even for nonzero VLO.
        let delta = vhi - vlo;
        if delta.is_finite() {
            0.5 * delta
        } else {
            0.5 * vhi - 0.5 * vlo
        }
    }

    /// Visit one pattern in local time, including the centred transitions
    /// used by the transient and preview. Invalid bit strings emit no points.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn visit_pat_points<F>(
        vhi: Value,
        vlo: Value,
        rise: Value,
        fall: Value,
        sample: Value,
        data: &str,
        visit: F,
    ) where
        F: FnMut(Value, Value),
    {
        if Self::pat_data_shape(data).is_none()
            || ![vhi, vlo, rise, fall, sample]
                .into_iter()
                .all(Value::is_finite)
            || rise <= 0.0
            || fall <= 0.0
            || sample <= 0.0
        {
            return;
        }
        Self::visit_pat_region(
            [vhi, vlo],
            [rise, fall, sample],
            &data.as_bytes()[1..],
            None,
            visit,
        );
    }

    fn visit_pat_region(
        [vhi, vlo]: [Value; 2],
        [rise, fall, sample]: [Value; 3],
        bits: &[u8],
        query: Option<(Value, Value)>,
        mut visit: impl FnMut(Value, Value),
    ) {
        let count = bits.len();
        let duration = count as Value * sample;
        if !duration.is_finite() {
            return;
        }
        // A centred edge that fits in one bit can only reach its immediate
        // neighbours. Keep an extra bit for rounding the estimated position.
        // Use the complete pattern for overlaps and compressed clocks.
        let (start, end) = if let Some((time, uncertainty)) = query
            && count >= 16
            && rise <= sample
            && fall <= sample
            && 8.0 * uncertainty < sample
            && (0.0..duration).contains(&time)
        {
            let bit = (time / sample) as usize;
            (bit.saturating_sub(2), (bit + 3).min(count))
        } else {
            (0, count)
        };
        let first = bits[0];
        let last = bits[count - 1];
        let seam = Self::pat_seam_value(vhi, vlo, first, last);
        // A bit centre provides the exact plateau level on each side of a
        // cropped run, even when many consecutive bits are equal.
        let centre = |bit: usize| {
            (
                (bit as Value + 0.5) * sample,
                if bits[bit] == b'1' { vhi } else { vlo },
            )
        };
        if start == 0 {
            visit(0.0, seam);
            if first == b'1' {
                visit(0.5 * rise, vhi);
            } else {
                visit(0.5 * fall, vlo);
            }
        } else {
            let (at, value) = centre(start);
            visit(at, value);
        }
        for bit in start + 1..end {
            let current = bits[bit];
            if current == bits[bit - 1] {
                continue;
            }
            let boundary = bit as Value * sample;
            if current == b'0' {
                visit(boundary - 0.5 * fall, vhi);
                visit(boundary + 0.5 * fall, vlo);
            } else {
                visit(boundary - 0.5 * rise, vlo);
                visit(boundary + 0.5 * rise, vhi);
            }
        }
        if end == count {
            if last == b'1' {
                visit(duration - 0.5 * fall, vhi);
            } else {
                visit(duration - 0.5 * rise, vlo);
            }
            visit(duration, seam);
        } else {
            let (at, value) = centre(end - 1);
            visit(at, value);
        }
    }

    /// First PAT cycle that may touch the transient and the start of the
    /// final authored cycle. R counts repeats after the original pattern.
    #[doc(hidden)]
    pub fn pat_cycle_bounds(delay: Value, duration: Value, repeat_count: i32) -> (Value, Value) {
        let origin = Self::first_pulse_event_cycle(delay, duration, duration);
        let final_start = if repeat_count < 0 {
            Value::INFINITY
        } else {
            // Finite train counts fit in i32, so when a cycle remains the
            // number skipped is also representable as an exact integer.
            let skipped = if origin == delay {
                0.0
            } else {
                ((origin - delay) / duration).round()
            };
            crate::numerics::scaled_table_time(
                Value::from(repeat_count) - skipped,
                duration,
                origin,
            )
        };
        (origin, final_start)
    }

    /// The initial and final PAT holds override playback even when their
    /// edges extend beyond their nominal pattern. Such edges occur once,
    /// independently of the number of whole patterns skipped before t = 0.
    #[doc(hidden)]
    pub fn pat_extended_hold_clocks(
        [delay, rise, fall]: [Value; 3],
        data: &str,
        duration: Value,
        final_start: Value,
    ) -> (Option<Value>, Option<Value>) {
        if 0.5 * rise.max(fall) <= duration {
            return (None, None);
        }
        let Some((first, last, _)) = Self::pat_data_shape(data) else {
            return (None, None);
        };
        let release = 0.5 * if first == b'1' { rise } else { fall };
        let hold = duration - 0.5 * if last == b'1' { fall } else { rise };
        (
            (release > duration).then_some(delay + release),
            (hold < 0.0 && final_start.is_finite()).then_some(final_start + hold),
        )
    }

    pub(crate) fn pat_pattern_duration(data: &str, sample: Value) -> Option<Value> {
        let (_, _, bit_count) = Self::pat_data_shape(data)?;
        (sample.is_finite() && sample > 0.0).then_some(bit_count as Value * sample)
    }

    fn pat_data_shape(data: &str) -> Option<(u8, u8, usize)> {
        let bytes = data.as_bytes();
        if bytes.len() < 2 || !matches!(bytes[0], b'B' | b'b') {
            return None;
        }
        if !bytes[1..].iter().all(|bit| matches!(bit, b'0' | b'1')) {
            return None;
        }
        Some((bytes[1], *bytes.last()?, bytes.len() - 1))
    }

    /// Whether a PWL table, inline or from a file, is 0 until its TD under
    /// `dialect`. Xyce's is (`PWLinData::updateSource`). QSPICE and ngspice
    /// shift the table by TD, so before TD it holds its first value, and so
    /// does the operating point; RSpice's own rules and the ngspice dialect
    /// read it that way. Every reader of a PWL waveform asks this.
    pub(crate) fn pwl_is_zero_before_delay(dialect: crate::config::SpiceDialect) -> bool {
        dialect == crate::config::SpiceDialect::Xyce
    }

    #[inline]
    fn pwl_zero_before_delay_in(context: Option<TransientSourceContext>) -> bool {
        Self::pwl_is_zero_before_delay(Self::source_rules(context).dialect)
    }

    /// The waveform at zero for a standalone operating point. Without a
    /// transient, LTspice's automatic EXP step and QSPICE's automatic
    /// PULSE edges are zero. A transient uses its own timing at startup.
    pub(crate) fn value_at_transient_start(
        spec: &crate::netlist::SourceSpec,
        dialect: crate::config::SpiceDialect,
        resource_limits: crate::resource::ResourceLimits,
    ) -> Value {
        use crate::netlist::{PulseTimingRule, SourceSpec};
        if let SourceSpec::Pulse {
            v1,
            v2,
            period,
            pulse_count,
            timing_rule: PulseTimingRule::Qspice,
            ..
        } = spec
        {
            let (td, tr, tf, pw, resolved) =
                Self::resolve_source_pulse_timing_with_defaults(spec, 0.0, 0.0, dialect)
                    .expect("PULSE source");
            if Self::pulse_holds_v2(spec) && td + tr <= 0.0 {
                return *v2;
            }
            // QSPICE uses the authored duration here, before the transient
            // stretches a short period to accommodate TR + PW + TF.
            let elapsed = -td;
            if *period < 0.0 || (*pulse_count > 0.0 && elapsed >= period * pulse_count) {
                return *v1;
            }
            // The first period includes its endpoint. Subsequent seams
            // publish V1. Keep a finite cycle for an uncounted zero PER.
            let per = if *period > 0.0 { *period } else { resolved };
            let phase = if per > 0.0 && elapsed > per {
                let cycle = (elapsed / per).floor();
                if cycle < 2.0_f64.powi(52) {
                    elapsed - cycle * per
                } else {
                    elapsed % per
                }
            } else {
                elapsed
            };
            if phase <= 0.0 {
                return *v1;
            }
            return Self::pulse_limit::<false>(
                [*v1, *v2],
                [0.0, tr, tf, pw, 0.0],
                Value::INFINITY,
                phase,
                SourceTimeSide::RightLimit,
            );
        }
        let mut context = Self::stateless_preview_context(0.0, 0.0, dialect.into());
        context.resource_limits = resource_limits;
        context.ltspice_exp_step = Some(0.0);
        Self::evaluate_source_at_time_with_context(&preview_spec(spec, context), 0.0, Some(context))
    }

    /// `sorted` is the source's build-time record that the table's times
    /// never decrease ([`sorted_pwl_times`]). `zero_before_delay` is the
    /// dialect's rule for the time before TD ([`Self::pwl_is_zero_before_delay`]);
    /// without it the table is only shifted by TD.
    fn pwl_time_component<const DERIVATIVE: bool>(
        points: &[(Value, Value)],
        time: Value,
        delay: Value,
        repeat_from: Option<Value>,
        sorted: bool,
        zero_before_delay: bool,
    ) -> Value {
        if points.is_empty() {
            return 0.0;
        }
        if zero_before_delay && time < delay {
            return 0.0;
        }
        let first_clock = points[0].0 + delay;
        let last = points[points.len() - 1].0;
        if time < first_clock || (!DERIVATIVE && time == first_clock) {
            return if DERIVATIVE { 0.0 } else { points[0].1 };
        }
        let clock = time;
        let (mut time, offset) = if DERIVATIVE && clock == first_clock {
            (points[0].0, 0.0)
        } else if repeat_from.is_none() {
            (clock - delay, 0.0)
        } else {
            crate::numerics::pwl_repeated_time_and_offset(
                clock,
                points[0].0,
                last,
                repeat_from,
                delay,
            )
        };
        let outgoing = || {
            Self::pwl_limit::<DERIVATIVE>(
                points,
                clock,
                delay,
                repeat_from,
                SourceTimeSide::RightLimit,
                zero_before_delay,
            )
        };
        // With a negative delay, a clock just before the end can round
        // onto the local endpoint before segment selection.
        if time >= last
            && clock < (last + delay) + offset
            && offset.is_finite()
            && (sorted || sorted_pwl_times(points))
        {
            return outgoing();
        }
        if DERIVATIVE
            && time == last
            && let Some(start) = repeat_from.filter(|start| start.is_finite())
        {
            let start = start.max(points[0].0);
            let period = time - start;
            if period.is_finite() && period > 0.0 {
                // A repeated start can include vertical steps or several
                // knots projected onto one clock. Its published first
                // level need not be the one on the outgoing ramp.
                if sorted || sorted_pwl_times(points) {
                    let next = Self::pwl_limit::<false>(
                        points,
                        clock,
                        delay,
                        repeat_from,
                        SourceTimeSide::RightLimit,
                        zero_before_delay,
                    );
                    return if next == points[points.len() - 1].1 {
                        outgoing()
                    } else {
                        Value::NAN
                    };
                }
                if Self::pwl_time_component::<false>(points, start, 0.0, None, sorted, false)
                    != points[points.len() - 1].1
                {
                    return Value::NAN;
                }
                time = start;
            }
        }
        if time >= last {
            return if DERIVATIVE {
                0.0
            } else {
                points[points.len() - 1].1
            };
        }
        if let Some(segment) = pwl_segment(points, time, sorted) {
            let (t1, v1) = points[segment];
            let (t2, v2) = points[segment + 1];
            // An inverse shift can land either side of an exact event clock.
            // Recover the scheduled value and outgoing slope at ordinary
            // knots as well as at vertical steps.
            if (delay != 0.0 || offset != 0.0)
                // A distinct ramp may project onto the first clock. Skip it
                // without changing the authored first-knot jump rule below.
                && (!(DERIVATIVE && clock == first_clock) || (v1 == points[0].1 && clock == t2 + delay))
                && (clock <= (t1 + delay) + offset
                    || clock >= (t2 + delay) + offset
                    || (!DERIVATIVE && crate::numerics::near_segment_knot(t1, t2, time)))
                && offset.is_finite()
                && (sorted || sorted_pwl_times(points))
            {
                return outgoing();
            }
            let dt = t2 - t1;
            if dt == 0.0 {
                return if DERIVATIVE { 0.0 } else { v1 };
            }
            return if DERIVATIVE {
                if clock == first_clock && v1 != points[0].1 {
                    Value::NAN
                } else if !dt.is_finite() || !(v2 - v1).is_finite() {
                    sides::segment_component::<true>(time, (t1, v1), (t2, v2))
                } else {
                    (v2 - v1) / dt
                }
            } else {
                crate::numerics::interpolate_segment((t1, v1), (t2, v2), time)
            };
        }
        if DERIVATIVE {
            0.0
        } else {
            points.last().map(|(_, value)| *value).unwrap_or(0.0)
        }
    }
}

/// Current source storage (SoA)
#[derive(Debug, Default, Clone)]
pub struct CurrentSources {
    pub names: Vec<String>,
    pub node_pos: Vec<NodeId>,
    pub node_neg: Vec<NodeId>,
    pub dc_values: Vec<Value>,
    /// Only non-unit authored or inherited M factors. A sweep replaces the
    /// per-copy current while the solver stores the aggregate current.
    pub(crate) dc_multipliers: std::collections::BTreeMap<usize, Value>,
    /// AC magnitude for HB/AC analysis
    pub ac_magnitudes: Vec<Value>,
    /// AC phase in radians for HB/AC analysis
    pub ac_phases: Vec<Value>,
    /// Full source specification for transient waveform evaluation
    pub source_specs: Vec<Option<crate::netlist::SourceSpec>>,
    /// Circuit-owned PWL records aligned with `source_specs`.
    pwl_records: Vec<PwlRecord>,
    /// Optional transient context used to resolve source defaults.
    transient_context: Option<TransientSourceContext>,
    incoming_clocks: Option<IncomingClocks>,
    incidence: OnceLock<Arc<CurrentRows>>,
}

impl CurrentSources {
    pub fn index_by_name(&self, name: &str) -> Option<usize> {
        self.names
            .iter()
            .position(|source_name| source_name.eq_ignore_ascii_case(name))
    }

    pub fn value_at_time(&self, index: usize, time: Value) -> Value {
        self.value_at_time_on_side(index, time, SourceTimeSide::Published)
    }

    pub(crate) fn value_at_time_on_side(
        &self,
        index: usize,
        time: Value,
        side: SourceTimeSide,
    ) -> Value {
        let Some(dc_value) = self.dc_values.get(index).copied() else {
            return 0.0;
        };
        match self.source_specs.get(index).and_then(Option::as_ref) {
            Some(spec) => VoltageSources::source_time_component_on_side::<false>(
                spec,
                self.source_clock(index, time, side),
                self.transient_context,
                self.pwl_records[index].snapshot(),
                side,
            ),
            None => dc_value,
        }
    }

    pub fn values_at_time(&self, time: Value) -> Vec<Value> {
        (0..self.names.len())
            .map(|index| self.value_at_time(index, time))
            .collect()
    }

    pub(crate) fn time_derivative_at(
        &self,
        index: usize,
        time: Value,
        order: usize,
    ) -> Option<Value> {
        self.time_derivative_at_on_side(index, time, order, SourceTimeSide::Published)
    }

    /// Regular one-sided derivative at the original physical timestamp.
    /// Impulses are separate from these finite left/right slopes. Higher
    /// distributional derivatives require an owning descriptor and are not
    /// inferred from a value on either side of a discontinuity.
    pub(crate) fn time_derivative_at_on_side(
        &self,
        index: usize,
        time: Value,
        order: usize,
        side: SourceTimeSide,
    ) -> Option<Value> {
        if side != SourceTimeSide::Published {
            if !time.is_finite() {
                return None;
            }
            let time = self.source_clock(index, time, side);
            return match order {
                0 => Some(self.value_at_time_on_side(index, time, side)),
                1 => self.source_specs[index].as_ref().map_or(Some(0.0), |spec| {
                    let value = VoltageSources::source_time_component_on_side::<true>(
                        spec,
                        time,
                        self.transient_context,
                        self.pwl_records[index].snapshot(),
                        side,
                    );
                    value.is_finite().then_some(value)
                }),
                _ => self.source_specs[index].as_ref().map_or(Some(0.0), |spec| {
                    VoltageSources::higher_time_derivative_on_side(
                        spec,
                        time,
                        order,
                        self.transient_context,
                        self.pwl_records[index].snapshot(),
                        side,
                    )
                }),
            };
        }
        match order {
            0 => Some(self.value_at_time(index, time)),
            1 => Some(self.right_derivative_at_time(index, time)),
            _ => self.source_specs[index].as_ref().map_or(Some(0.0), |spec| {
                if VoltageSources::constant_waveform_over_orbit(
                    spec,
                    time,
                    self.transient_context,
                    self.pwl_records[index].snapshot(),
                ) {
                    Some(0.0)
                } else {
                    VoltageSources::higher_time_derivative(
                        spec,
                        time,
                        order,
                        self.transient_context,
                    )
                }
            }),
        }
    }

    pub(crate) fn has_regular_periodic_derivative(
        &self,
        index: usize,
        period: Value,
        order: usize,
    ) -> bool {
        self.source_specs[index].as_ref().is_none_or(|spec| {
            VoltageSources::regular_periodic_derivative(
                spec,
                period,
                order,
                self.transient_context,
                self.pwl_records[index].snapshot(),
            )
        })
    }

    /// Analytic outgoing time derivative under the same waveform defaults
    /// and circuit-owned PWL snapshot used by transient stamping.
    pub(crate) fn right_derivative_at_time(&self, index: usize, time: Value) -> Value {
        self.source_specs[index].as_ref().map_or(0.0, |spec| {
            VoltageSources::source_time_component::<true>(
                spec,
                time,
                self.transient_context,
                self.pwl_records[index].snapshot(),
            )
        })
    }

    /// Whether source `index` repeats once its drive settles into a period,
    /// and jumps somewhere in that period.
    pub(crate) fn jumps_as_it_repeats(&self, index: usize) -> bool {
        self.source_specs[index].as_ref().is_some_and(|spec| {
            let pwl = self.pwl_records[index].snapshot();
            matches!(
                VoltageSources::steady_drive(spec, self.transient_context, pwl),
                SteadyDrive::Periodic { .. }
            ) && VoltageSources::jumps_as_it_repeats(spec, self.transient_context, pwl)
        })
    }

    /// Certify a continuous periodic forcing before eliminating its prescribed
    /// winding current from the shooting state. Otherwise an empty residual
    /// can hide a nonperiodic source or an unrepresented impulse voltage.
    pub(crate) fn has_regular_periodic_waveform(&self, index: usize, period: Value) -> bool {
        self.source_specs[index].as_ref().is_none_or(|spec| {
            VoltageSources::periodic_waveform(
                spec,
                period,
                self.transient_context,
                self.pwl_records[index].snapshot(),
                true,
            )
        })
    }

    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&mut self, name: String, node_pos: NodeId, node_neg: NodeId, dc_value: Value) {
        self.incidence.take();
        self.names.push(name);
        self.node_pos.push(node_pos);
        self.node_neg.push(node_neg);
        self.dc_values.push(dc_value);
        self.ac_magnitudes.push(0.0);
        self.ac_phases.push(0.0);
        self.source_specs.push(None);
        self.pwl_records.push(PwlRecord::default());
    }

    /// Add current source with AC and transient specification.
    ///
    /// Only the storage tests drive a source through one authored excitation
    /// spec at a time; the builder assembles a source from its parts.
    #[cfg(test)]
    pub(crate) fn add_with_ac_and_spec(
        &mut self,
        name: String,
        node_pos: NodeId,
        node_neg: NodeId,
        excitation: SourceExcitation,
    ) {
        self.add_with_ac_spec_and_pwl_waveform(name, node_pos, node_neg, excitation, None);
    }

    pub(crate) fn add_with_ac_spec_and_pwl_waveform(
        &mut self,
        name: String,
        node_pos: NodeId,
        node_neg: NodeId,
        excitation: SourceExcitation,
        pwl_waveform: Option<Arc<crate::device::pwl_file::PwlWaveform>>,
    ) {
        let SourceExcitation {
            dc_value,
            ac_magnitude,
            ac_phase,
            source_spec,
        } = excitation;
        // The low-level PWL constructor permits NaN to mean no DC field.
        // Consume that sentinel once. An overflow or a later invalid sweep
        // value must reach the nonfinite check, never turn into zero current.
        let dc_value = if dc_value.is_nan()
            && matches!(
                source_spec,
                Some(
                    crate::netlist::SourceSpec::Pwl { .. }
                        | crate::netlist::SourceSpec::PwlFile { .. }
                )
            ) {
            0.0
        } else {
            dc_value
        };
        self.incidence.take();
        self.names.push(name);
        self.node_pos.push(node_pos);
        self.node_neg.push(node_neg);
        self.dc_values.push(dc_value);
        self.ac_magnitudes.push(ac_magnitude);
        self.ac_phases.push(ac_phase);
        self.pwl_records
            .push(PwlRecord::new(source_spec.as_ref(), pwl_waveform));
        self.source_specs.push(source_spec);
    }

    shared_source_methods!();

    pub(crate) fn freeze_transient_source_at_time(
        &mut self,
        name: &str,
        time: Value,
    ) -> Option<Value> {
        let index = self.index_by_name(name)?;
        let value = self.value_at_time(index, time);
        self.dc_values[index] = value;
        // See the voltage-source implementation above: a frozen source must
        // not retain a separate AC/HB drive contract.
        self.ac_magnitudes[index] = 0.0;
        self.ac_phases[index] = 0.0;
        self.source_specs[index] = None;
        self.pwl_records[index] = PwlRecord::default();
        Some(value)
    }

    /// Stamp all current sources
    #[inline]
    pub fn stamp_all(&self, rhs: &mut [Value]) {
        self.stamp_all_scaled(rhs, 1.);
    }

    /// Stamp current sources with scaled values (for source stepping)
    #[inline]
    pub fn stamp_all_scaled(&self, rhs: &mut [Value], scale: Value) {
        self.stamp_currents(
            rhs,
            |i| Some(self.dc_values[i] * scale),
            crate::numerics::compensated_add,
        )
        .expect("DC excitations are always defined");
    }

    /// Stamp every independent current source at the requested transient time.
    /// The transient base matrix excludes their DC contributions so a large DC
    /// specification cannot cancel a small waveform through a rounded delta.
    #[inline]
    pub fn stamp_transient_rhs(&self, rhs: &mut [Value], time: Value) {
        self.stamp_transient_rhs_on_side(rhs, time, SourceTimeSide::Published);
    }

    /// Assemble current-source incidence for one side of a source event.
    pub(crate) fn stamp_transient_rhs_on_side(
        &self,
        rhs: &mut [Value],
        time: Value,
        side: SourceTimeSide,
    ) {
        self.stamp_currents(
            rhs,
            |i| Some(self.value_at_time_on_side(i, time, side)),
            crate::numerics::compensated_add,
        )
        .expect("transient excitations are always defined");
    }

    /// Fold the correction into each shared row and carry only what that
    /// final addition lost, in case a later module cancels the high part.
    pub(crate) fn stamp_with_roundoff(
        &self,
        rhs: &mut [Value],
        current: impl Fn(usize) -> Value,
    ) -> Option<BiasCurrents> {
        let mut parts = StampRemainders::default();
        self.stamp_currents_with(
            rhs,
            |i| Some(current(i)),
            crate::numerics::compensated_add,
            |row, sum, error| parts.add(row, sum, error),
        )
        .expect("independent current values are always defined");
        (!parts.is_empty()).then_some(BiasCurrents::Roundoff(parts))
    }

    /// Keep the last rounding error on a shared row until a behavioral
    /// current has had a chance to cancel the high part. The common case
    /// of zero or one nonzero remainder needs no allocation.
    pub(crate) fn transient_rhs_with_tails(
        &self,
        rhs: &mut [Value],
        time: Value,
        side: SourceTimeSide,
        mixed: bool,
    ) -> impl Iterator<Item = (usize, Value)> + use<> {
        let mut first = None;
        let mut more = Vec::new();
        if !mixed || self.len() < 2 {
            self.stamp_transient_rhs_on_side(rhs, time, side);
        } else {
            self.stamp_currents_with(
                rhs,
                |i| Some(self.value_at_time_on_side(i, time, side)),
                crate::numerics::compensated_add,
                |row, sum, error| {
                    let mut tail = 0.;
                    crate::numerics::compensated_add(sum, &mut tail, error);
                    if tail != 0. {
                        if first.is_none() {
                            first = Some((row, tail));
                        } else {
                            more.push((row, tail));
                        }
                    }
                },
            )
            .expect("transient excitations are always defined");
        }
        first.into_iter().chain(more)
    }

    /// Assemble the rate of the current-source incidence on one side of
    /// `time`; `None` where a source has no finite slope.
    pub(crate) fn stamp_transient_rhs_rate_on_side(
        &self,
        rhs: &mut [Value],
        time: Value,
        side: SourceTimeSide,
    ) -> Option<()> {
        self.stamp_currents(
            rhs,
            |i| self.time_derivative_at_on_side(i, time, 1, side),
            crate::numerics::compensated_add,
        )
    }

    /// Keep source terms separate for rows that may also have an ac_stim.
    #[cfg(feature = "veriloga")]
    pub(crate) fn ac_injections(&self) -> Vec<(usize, Complex64)> {
        let mut currents = Vec::new();
        for i in 0..self.names.len() {
            let (p, n) = (self.node_pos[i], self.node_neg[i]);
            if p != n && self.ac_magnitudes[i] != 0.0 {
                let drive = ac_phasor(self.ac_magnitudes[i], self.ac_phases[i]);
                if p != 0 {
                    currents.push((p, -drive));
                }
                if n != 0 {
                    currents.push((n, drive));
                }
            }
        }
        currents
    }

    pub(crate) fn stamp_ac_rhs(&self, rhs: &mut [Complex64]) {
        self.stamp_currents(
            rhs,
            |i| Some(ac_phasor(self.ac_magnitudes[i], self.ac_phases[i])),
            |sum, correction, value| {
                crate::numerics::compensated_add(&mut sum.re, &mut correction.re, value.re);
                crate::numerics::compensated_add(&mut sum.im, &mut correction.im, value.im);
            },
        )
        .expect("AC excitations are always defined");
    }

    /// Keep ordinary disjoint incidence on the direct path.
    #[inline]
    fn stamp_currents<T>(
        &self,
        rhs: &mut [T],
        current: impl Fn(usize) -> Option<T>,
        add: impl Fn(&mut T, &mut T, T),
    ) -> Option<()>
    where
        T: Copy + Default + PartialEq + std::ops::Neg<Output = T> + std::ops::AddAssign,
    {
        self.stamp_currents_with(rhs, current, add, |_, sum, error| *sum += error)
    }

    #[inline]
    fn stamp_currents_with<T>(
        &self,
        rhs: &mut [T],
        current: impl Fn(usize) -> Option<T>,
        add: impl Fn(&mut T, &mut T, T),
        finish: impl FnMut(usize, &mut T, T),
    ) -> Option<()>
    where
        T: Copy + Default + PartialEq + std::ops::Neg<Output = T> + std::ops::AddAssign,
    {
        if self.names.len() > 1 {
            let rows = self
                .incidence
                .get_or_init(|| Arc::new(CurrentRows::new(&self.node_pos, &self.node_neg)));
            let fresh;
            let plan = if self.node_pos == rows.positive && self.node_neg == rows.negative {
                rows.as_ref()
            } else {
                fresh = CurrentRows::new(&self.node_pos, &self.node_neg);
                &fresh
            };
            if !plan.shared.is_empty() {
                return self.stamp_shared(rhs, current, add, plan, finish);
            }
        }
        for i in 0..self.names.len() {
            let (p, n) = (self.node_pos[i], self.node_neg[i]);
            if p == n {
                continue;
            }
            let value = current(i)?;
            if p > 0 {
                rhs[p - 1] += -value;
            }
            if n > 0 {
                rhs[n - 1] += value;
            }
        }
        Some(())
    }

    /// Compensate in source order. Scratch belongs to just this assembly
    /// and worker, even when multiple analyses share the same incidence.
    fn stamp_shared<T>(
        &self,
        rhs: &mut [T],
        current: impl Fn(usize) -> Option<T>,
        add: impl Fn(&mut T, &mut T, T),
        plan: &CurrentRows,
        mut finish: impl FnMut(usize, &mut T, T),
    ) -> Option<()>
    where
        T: Copy + Default + PartialEq + std::ops::Neg<Output = T> + std::ops::AddAssign,
    {
        let mut inline = [T::default(); 8];
        let mut spill;
        let errors: &mut [T] = if plan.shared.len() <= inline.len() {
            &mut inline
        } else {
            spill = vec![T::default(); plan.shared.len()];
            &mut spill
        };
        for (i, slots) in plan.slots.iter().enumerate() {
            let (p, n) = (self.node_pos[i], self.node_neg[i]);
            if p == n {
                continue;
            }
            let value = current(i)?;
            if value == T::default() {
                continue;
            }
            for (node, term, slot) in [(p, -value, slots[0]), (n, value, slots[1])] {
                if node == 0 {
                    continue;
                }
                let sum = &mut rhs[node - 1];
                if let Some(error) = errors.get_mut(slot) {
                    add(sum, error, term);
                } else {
                    *sum += term;
                }
            }
        }
        for (&row, &error) in plan.shared.iter().zip(errors.iter()) {
            finish(row, &mut rhs[row], error);
        }
        Some(())
    }

    /// The steepest slope any of the sources has over a transient, where all of
    /// them have a known one.
    pub(crate) fn steepest_slope(&self) -> Option<Value> {
        let context = self.transient_context;
        (self.source_specs.iter().flatten())
            .map(|spec| VoltageSources::steepest_slope_of(spec, context))
            .try_fold(0.0, |steepest, slope| Some(slope?.max(steepest)))
    }

    /// Maximum absolute change expected from time-varying current sources over [t0, t1].
    #[inline]
    pub fn max_expected_delta(&self, t0: Value, t1: Value) -> Value {
        let context = self.transient_context;
        self.source_specs
            .iter()
            .zip(&self.pwl_records)
            .filter_map(|(spec, record)| spec.as_ref().map(|spec| (spec, record.snapshot())))
            .map(|(spec, pwl)| {
                (VoltageSources::evaluate_source_at_time_with_context_and_pwl(
                    spec, t1, context, pwl,
                ) - VoltageSources::evaluate_source_at_time_with_context_and_pwl(
                    spec, t0, context, pwl,
                ))
                .abs()
            })
            .fold(0.0, Value::max)
    }

    #[inline]
    pub fn max_dc_to_transient_delta(&self, time: Value) -> Value {
        let context = self.transient_context;
        self.source_specs
            .iter()
            .enumerate()
            .filter_map(|(idx, spec)| spec.as_ref().map(|spec| (idx, spec)))
            .map(|(idx, spec)| {
                (VoltageSources::evaluate_source_at_time_with_context_and_pwl(
                    spec,
                    time,
                    context,
                    self.pwl_records[idx].snapshot(),
                ) - self.dc_values[idx])
                    .abs()
            })
            .fold(0.0, Value::max)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::netlist::SourceSpec;
    use std::time::{SystemTime, UNIX_EPOCH};

    pub(super) fn current_source_with_waveform(text: &str) -> CurrentSources {
        let netlist =
            crate::netlist::Netlist::parse(&format!("source waveform\nI1 0 a {text}\n.end\n"))
                .unwrap();
        let crate::netlist::ElementKind::CurrentSource(spec) = &netlist.elements[0].kind else {
            panic!("expected a resolved current-source waveform: {text}");
        };
        let mut sources = CurrentSources::new();
        sources.add_with_ac_and_spec(
            "I1".to_owned(),
            0,
            1,
            SourceExcitation {
                dc_value: 0.0,
                ac_magnitude: 0.0,
                ac_phase: 0.0,
                source_spec: Some(spec.clone()),
            },
        );
        sources
    }

    fn assert_close(actual: Value, expected: Value) {
        let tolerance = expected.abs().max(1.0) * 1.0e-12;
        assert!(
            (actual - expected).abs() <= tolerance,
            "actual={actual:.17e} expected={expected:.17e} tolerance={tolerance:.17e}"
        );
    }

    fn rf_port(power: Option<Value>, frequency: Option<Value>, phase: Option<Value>) -> SourceSpec {
        SourceSpec::RfPort {
            inner: Box::new(SourceSpec::DcAc {
                dc_value: 0.0,
                ac_magnitude: 1.0,
                ac_phase: 0.0,
            }),
            port: crate::netlist::SourceRfPort {
                portnum: 1,
                z0: 100.0,
                power,
                frequency,
                phase,
                reference_plane: None,
            },
        }
    }

    /// ngspice's `examples/sp/sp1.cir` drives its first port with
    /// `pwr 0.001 freq 2.3e9` into `z0 100`, which is a 632.4 mV peak cosine.
    /// RSpice used to unwrap the port and evaluate only the `dc 0 ac 1` beneath
    /// it, so the deck ran with no transient excitation at all.
    #[test]
    fn a_port_that_declares_power_and_frequency_drives_a_transient_cosine() {
        let spec = rf_port(Some(0.001), Some(2.3e9), None);
        let amplitude = 0.4_f64.sqrt();
        let period = 1.0 / 2.3e9;

        assert_close(source_at(&spec, 0.0, None), amplitude);
        assert_close(source_at(&spec, period / 2.0, None), -amplitude);
        let quarter = source_at(&spec, period / 4.0, None);
        assert!(
            quarter.abs() < 1.0e-6,
            "quarter period should cross zero, got {quarter}"
        );
    }

    /// Naming one of the two is enough to make the port a generator; the other
    /// takes ngspice's default, which for power is 0 dBm.
    #[test]
    fn a_port_drive_fills_the_unnamed_half_from_the_defaults() {
        let spec = rf_port(None, Some(2.0e9), None);
        assert_close(
            source_at(&spec, 0.0, None),
            (4.0 * 1.0e-3 * 100.0_f64).sqrt(),
        );

        let spec = rf_port(Some(0.001), None, None);
        let default_period = 1.0 / 1.0e9;
        assert_close(
            source_at(&spec, default_period / 2.0, None),
            -0.4_f64.sqrt(),
        );
    }

    /// `portnum`/`z0` alone say how to normalize a measurement, not what to
    /// inject. Driving such a port would corrupt every deck that declares a
    /// reference plane and supplies its own stimulus.
    #[test]
    fn a_port_with_no_declared_drive_injects_nothing() {
        let spec = rf_port(None, None, None);
        assert_close(source_at(&spec, 1.0e-10, None), 0.0);
    }

    /// ngspice stores the phase and never applies it. A port started at 90
    /// degrees has to start at a zero crossing.
    #[test]
    fn a_port_drive_starts_at_its_declared_phase() {
        let spec = rf_port(Some(0.001), Some(2.3e9), Some(90.0));
        let start = source_at(&spec, 0.0, None);
        assert!(
            start.abs() < 1.0e-12,
            "90 degrees should start at zero, got {start}"
        );
        assert_close(source_at(&spec, 1.0 / (4.0 * 2.3e9), None), -0.4_f64.sqrt());
    }

    #[test]
    fn circuit_owned_external_pwl_snapshot_does_not_reopen_the_source_file() {
        let waveform = Arc::new(
            crate::device::pwl_file::PwlWaveform::new(vec![(0.0, 1.0), (1.0, 3.0)])
                .expect("valid waveform"),
        );
        let spec = SourceSpec::PwlFile {
            path: "this-file-must-not-be-opened-during-evaluation.pwl".to_string(),
            time_scale: 1.0,
            value_scale: 1.0,
            time_offset: 0.0,
            value_offset: 0.0,
            delay: 0.0,
            repeat_from: None,
            wav_channel: None,
            data_rule: Default::default(),
        };
        let mut sources = CurrentSources::new();
        sources.add_with_ac_spec_and_pwl_waveform(
            "I1".to_string(),
            1,
            0,
            SourceExcitation {
                dc_value: 1.0,
                ac_magnitude: 0.0,
                ac_phase: 0.0,
                source_spec: Some(spec),
            },
            Some(waveform),
        );

        assert_close(sources.value_at_time(0, 0.5), 2.0);
        assert_close(sources.right_derivative_at_time(0, 0.0), 2.0);
        assert_close(sources.right_derivative_at_time(0, 0.5), 2.0);
        assert_close(sources.right_derivative_at_time(0, 1.0), 0.0);
        assert_close(sources.max_expected_delta(0.25, 0.75), 1.0);
        assert_close(sources.max_dc_to_transient_delta(0.5), 1.0);
    }

    /// Held by a test that empties the shared PWL cache and by one that
    /// counts on it keeping what it loaded.
    static PWL_CACHE_RETENTION: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn pwl_loader_honors_zero_shared_cache_retention() {
        let _retention = PWL_CACHE_RETENTION
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let path = std::env::temp_dir().join(format!("rspice-pwl-cache-{unique}.csv"));
        std::fs::write(&path, "0 0\n1 1\n").expect("write PWL cache fixture");
        let path_text = path.to_string_lossy().into_owned();
        let limits = crate::resource::ResourceLimits::default()
            .with(|limits| limits.max_shared_cache_bytes = 0);

        let waveform = VoltageSources::load_pwl_waveform_cached_with_limits(
            &path_text,
            1.0,
            1.0,
            0.0,
            0.0,
            Default::default(),
            limits,
        )
        .expect("zero-retention policy still returns the parsed waveform");
        assert_eq!(waveform.len(), 2);
        let key = PwlCacheKey::new(&path_text, 1.0, 1.0, 0.0, 0.0, Default::default());
        let cache = pwl_waveform_cache().read().expect("read PWL cache");
        assert!(cache.get(&key).is_none());

        let _ = std::fs::remove_file(path);
    }

    /// A PWL fixture file of `text` under a name no other test uses.
    fn pwl_fixture(name: &str, text: &str) -> std::path::PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let path = std::env::temp_dir().join(format!("rspice-{name}-{unique}.csv"));
        std::fs::write(&path, text).expect("write PWL fixture");
        path
    }

    #[test]
    fn pwl_cache_distinguishes_profiles_and_counts_all_authored_values() {
        use crate::device::pwl_file::PwlFileError;
        use crate::netlist::PwlDataRule::{Ltspice, Native, Qspice};

        let _retention = PWL_CACHE_RETENTION
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let path = pwl_fixture("pwl-profiles", "0 1\n1 3\n0 12\n1 5\n2 0\n");
        let text = path.to_string_lossy();
        let limits = crate::resource::ResourceLimits::default();
        let load = |rule, scale, budget| {
            VoltageSources::load_pwl_waveform_cached_with_limits(
                &text,
                1.0,
                scale,
                0.0,
                0.0,
                (None, rule),
                budget,
            )
        };
        for (rule, expected) in [(Ltspice, 4.0), (Qspice, 20.0 / 3.0)] {
            let scaled = load(rule, 2.0, limits).unwrap();
            assert_eq!(scaled.value_at(1.0), expected * 2.0);
            let strict = limits.with(|limits| limits.max_external_data_values = 6);
            for scale in [1.0, 2.0] {
                assert!(matches!(
                    load(rule, scale, strict),
                    Err(PwlFileError::ResourceLimit(_))
                ));
            }
        }
        assert!(matches!(
            load(Native, 1.0, limits),
            Err(PwlFileError::NonMonotonic)
        ));
        let _ = std::fs::remove_file(&path);
    }

    /// A table is parsed once as it stands, whatever card scales it, and a
    /// card that scales it plays what a parse of its own would play.
    #[test]
    fn a_table_is_parsed_once_whatever_card_scales_it() {
        let _retention = PWL_CACHE_RETENTION
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let path = pwl_fixture("pwl-parsed-once", "0 0\n1 2\n2 -1\n");
        let text = path.to_string_lossy().into_owned();
        let limits = crate::resource::ResourceLimits::default();
        PWL_PARSES.with(|parses| parses.set(0));
        let scaled = [
            (1.0, 1.0, 0.0),
            (2.0, 1.0, 0.0),
            (1.0, 3.0, 0.5),
            (2.0, 3.0, 0.5),
        ]
        .map(|(time_scale, value_scale, value_offset)| {
            VoltageSources::load_pwl_waveform_cached_with_limits(
                &text,
                time_scale,
                value_scale,
                0.0,
                value_offset,
                Default::default(),
                limits,
            )
            .expect("the fixture loads")
        });
        assert_eq!(PWL_PARSES.with(Cell::get), 1, "one parse for four cards");

        let own = crate::device::pwl_file::load_pwl_file_with_limits(&path, None, limits)
            .expect("the fixture parses")
            .with_scaling(2.0, 3.0, 0.0, 0.5);
        for time in [0.0, 0.5, 1.0, 2.0, 3.0, 4.0, 5.0] {
            assert_eq!(
                scaled[3].value_at(time).to_bits(),
                own.value_at(time).to_bits(),
                "at {time}"
            );
        }
        let _ = std::fs::remove_file(path);
    }

    /// A file source made ready once plays the table it loaded at every
    /// instant, exactly as each instant's own evaluation plays it, and never
    /// looks the file up again: here the file is gone before the first
    /// instant is read.
    #[test]
    fn a_prepared_file_source_plays_the_table_it_loaded() {
        // A background reader on Windows may briefly deny a rename.
        // The test still requires the file to be absent during playback.
        fn move_fixture(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
            #[cfg(windows)]
            for delay in [1, 4, 16, 64, 128] {
                match std::fs::rename(from, to) {
                    Err(e) if e.raw_os_error() == Some(32) => {
                        std::thread::sleep(std::time::Duration::from_millis(delay));
                    }
                    result => return result,
                }
            }
            std::fs::rename(from, to)
        }
        let path = pwl_fixture("pwl-prepared", "0 0\n1 2\n2 -1\n");
        let file = SourceSpec::PwlFile {
            path: path.to_string_lossy().into_owned(),
            time_scale: 2.0,
            value_scale: 0.5,
            time_offset: 0.0,
            value_offset: 0.25,
            delay: 0.5,
            repeat_from: None,
            wav_channel: None,
            data_rule: Default::default(),
        };
        let wrapped = SourceSpec::DcTransient {
            dc_value: 0.0,
            transient: Box::new(file.clone()),
        };
        let rules = crate::config::SpiceDialect::BestAvailable;
        let times = [0.0, 0.4, 0.5, 1.0, 1.75, 2.5, 3.0, 4.5, 6.0];
        for spec in [&file, &wrapped] {
            let each = times.map(|time| {
                VoltageSources::evaluate_source_spec_at_time_with_dialect(
                    spec, time, 1e-3, 6.0, rules,
                )
            });
            assert!(
                each.iter().any(|value| *value != each[0]),
                "the table played: {each:?}"
            );
            let prepared = VoltageSources::prepare_source_spec_with_dialect(spec, 1e-3, 6.0, rules);
            let moved = path.with_extension("gone");
            move_fixture(&path, &moved).expect("move the fixture away");
            assert_eq!(
                times.map(|time| prepared.value_at(time).to_bits()),
                each.map(f64::to_bits)
            );
            move_fixture(&moved, &path).expect("put the fixture back");
        }
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn ltspice_exp_train_reuses_the_card_when_the_step_changes() {
        let netlist = crate::netlist::Netlist::parse(
            "EXP train\n.options rspice_exp_repeat=ltspice\nI1 n 0 DC 0 AC 2 EXP(0 1 1n 0 0 0 5n 2 8n)\nR1 n 0 1k\n.end",
        ).unwrap();
        let mut circuit = crate::engine::Engine::default()
            .build_circuit(&netlist)
            .unwrap();
        let sources = &mut circuit.current_sources;
        let raw = sources.source_specs[0].as_ref().unwrap().clone();
        let rules = crate::config::SpiceDialect::BestAvailable;
        // LTspice 26.1.1, 2 ps after each onset. Zero TAU and TD2 all
        // take the same initial step, including at the next burst.
        for (written, step) in [(0.0, 2e-12), (0.5e-12, 0.5e-12), (0.0, 2e-12)] {
            let prepared = VoltageSources::prepare_source_spec_with_max_step(
                &raw,
                written,
                13e-9,
                Some(2e-9),
                rules,
            );
            let train = prepared.exp_train().unwrap();
            assert_eq!(
                [train.tau1, train.td2, train.tau2],
                [step, 1e-9 + step, step]
            );
            sources.set_transient_context_with_dialect(step, 13e-6, rules);
            let expected = (1.0 - 2e-12_f64 / step).exp() - (-2e-12_f64 / step).exp();
            for time in [1.002e-9, 6.002e-9, 9.002e-9] {
                for value in [
                    prepared.value_at(time),
                    sources.value_at_time(0, time),
                    VoltageSources::evaluate_source_spec_at_time_with_dialect(
                        &raw, time, step, 13e-6, rules,
                    ),
                ] {
                    assert!(
                        (value - expected).abs() < 1e-10,
                        "{step:e} {time:e} {value}"
                    );
                }
            }
        }
    }

    /// An inline table made ready once is searched rather than scanned, and
    /// reads what the scan reads at every instant, its corners included.
    #[test]
    fn a_prepared_inline_table_reads_what_each_instant_reads() {
        let spec = SourceSpec::Pwl {
            points: vec![
                (0.0, 0.0),
                (1e-6, 1.0),
                (2e-6, 1.0),
                (2e-6, -1.0),
                (5e-6, 0.5),
            ],
            delay: 1e-7,
            repeat_from: None,
        };
        let rules = crate::config::SpiceDialect::BestAvailable;
        let prepared = VoltageSources::prepare_source_spec_with_dialect(&spec, 1e-8, 1e-5, rules);
        let times = (0..=120)
            .map(|step| f64::from(step) * 1e-7)
            .chain([1.1e-6, 2.1e-6, 5.1e-6]);
        for time in times {
            assert_eq!(
                prepared.value_at(time).to_bits(),
                VoltageSources::evaluate_source_spec_at_time_with_dialect(
                    &spec, time, 1e-8, 1e-5, rules
                )
                .to_bits(),
                "at {time}"
            );
        }
    }

    fn transient_context(tstep: Value, tstop: Value) -> Option<TransientSourceContext> {
        Some(TransientSourceContext {
            tstep,
            tstop,
            ltspice_exp_step: None,
            rules: crate::config::SpiceDialect::BestAvailable.into(),
            xyce_breakpoint_tolerance: None,
            resource_limits: crate::resource::ResourceLimits::default(),
        })
    }

    fn ngspice_transient_context(tstep: Value, tstop: Value) -> Option<TransientSourceContext> {
        Some(TransientSourceContext {
            tstep,
            tstop,
            ltspice_exp_step: None,
            rules: crate::config::SpiceDialect::Ngspice.into(),
            xyce_breakpoint_tolerance: None,
            resource_limits: crate::resource::ResourceLimits::default(),
        })
    }

    fn xyce_transient_context(tstep: Value, tstop: Value) -> Option<TransientSourceContext> {
        Some(TransientSourceContext {
            tstep,
            tstop,
            ltspice_exp_step: None,
            rules: crate::config::SpiceDialect::Xyce.into(),
            xyce_breakpoint_tolerance: Some(0.0),
            resource_limits: crate::resource::ResourceLimits::default(),
        })
    }

    /// The value `spec` takes at `time` under `context`.
    fn source_at(spec: &SourceSpec, time: Value, context: Option<TransientSourceContext>) -> Value {
        VoltageSources::evaluate_source_at_time_with_context(spec, time, context)
    }

    /// `PULSE(V1 V2 TD TR TF PW PER NP)` in card order, with an authored PW.
    fn pulse(card: [Value; 8]) -> SourceSpec {
        let [v1, v2, delay, rise, fall, width, period, pulse_count] = card;
        SourceSpec::Pulse {
            v1,
            v2,
            delay,
            rise,
            fall,
            width,
            period,
            pulse_count,
            width_defaults_to_zero: false,
            timing_rule: Default::default(),
        }
    }

    #[test]
    fn dc_constraint_projection_uses_dc_value_for_combined_transient_source() {
        let mut sources = VoltageSources::new();
        sources.add_with_ac_and_spec(
            "vin".to_string(),
            1,
            0,
            1,
            SourceExcitation {
                dc_value: 1.44,
                ac_magnitude: 0.1,
                ac_phase: 0.0,
                source_spec: Some(SourceSpec::DcAcTransient {
                    dc_value: 1.44,
                    ac_magnitude: 0.1,
                    ac_phase: 0.0,
                    transient: Box::new(SourceSpec::Sin {
                        offset: 0.0,
                        amplitude: 1.0,
                        frequency: 1.0e5,
                        delay: 0.0,
                        damping: 0.0,
                        phase: 0.0,
                        cycles: None,
                        timing_rule: crate::netlist::SinTimingRule::Dialect,
                    }),
                }),
            },
        );
        sources
            .finalize_constraint_projection(1)
            .expect("single-source projection topology finalizes");

        let mut dc_solution = vec![0.0];
        assert!(
            sources
                .enforce_dc_voltage_constraints(&mut dc_solution)
                .expect("DC projection succeeds")
        );
        assert_close(dc_solution[0], 1.44);

        let mut transient_solution = vec![1.44];
        assert!(
            sources
                .enforce_voltage_constraints(&mut transient_solution, 0.0)
                .expect("transient projection succeeds")
        );
        assert_close(transient_solution[0], 0.0);
    }

    #[test]
    fn grounded_source_stack_projects_every_constraint_exactly() {
        for reverse_order_and_orientation in [false, true] {
            let mut sources = VoltageSources::new();
            if reverse_order_and_orientation {
                sources.add("vmon".to_string(), 2, 1, 2, 0.0);
                sources.add("vdrive".to_string(), 1, 0, 1, -4.0);
            } else {
                sources.add("vdrive".to_string(), 1, 0, 1, -4.0);
                sources.add("vmon".to_string(), 1, 2, 2, 0.0);
            }
            sources
                .finalize_constraint_projection(2)
                .expect("stacked source topology finalizes");

            let mut solution = [-3.999_999_999_998_709, -4.000_000_000_001];
            assert!(
                sources
                    .enforce_dc_voltage_constraints(&mut solution)
                    .expect("stack projection succeeds")
            );
            assert_eq!(solution[0].to_bits(), (-4.0_f64).to_bits());
            assert_eq!(solution[1].to_bits(), (-4.0_f64).to_bits());
            assert_eq!((solution[0] - solution[1]).to_bits(), 0.0_f64.to_bits());
        }
    }

    #[test]
    fn a_node_held_against_ground_takes_the_value_the_forest_gives() {
        let mut sources = VoltageSources::new();
        sources.add("v1".to_string(), 2, 0, 1, 0.0);
        sources.add("v2".to_string(), 0, 1, 2, 0.0);
        sources.add("v3".to_string(), 0, 4, 3, 0.0);
        sources
            .finalize_constraint_projection(4)
            .expect("grounded sources finalize");
        for before in [[0.25, 5.0, 7.0, 0.0], [-3.0, 5.0, 7.0, 0.0]] {
            let values = [5.0, 3.0, 0.0];
            let (mut held, mut projected) = (before, before);
            let changed = sources.set_held_nodes(&mut held, &values);
            let expected = sources
                .project_constraint_components(&mut projected, |source| Some(values[source]))
                .expect("the forest projects");
            assert_eq!(changed, Some(expected));
            assert_eq!(held.map(Value::to_bits), projected.map(Value::to_bits));
        }

        // What the forest refuses is left to it, untouched.
        let mut solution = [0.0, 1.0, 2.0, 3.0];
        for values in [&[1.0, Value::NAN, 0.0][..], &[1.0, 2.0]] {
            assert_eq!(sources.set_held_nodes(&mut solution, values), None);
            assert_eq!(solution, [0.0, 1.0, 2.0, 3.0]);
        }
        sources.node_neg[1] = 3;
        assert_eq!(
            sources.set_held_nodes(&mut solution, &[1.0, 2.0, 3.0]),
            None
        );
        sources.node_neg[1] = 1;
        sources.add("v4".to_string(), 3, 4, 4, 0.0);
        assert_eq!(sources.set_held_nodes(&mut solution, &[1.0; 4]), None);
        sources
            .finalize_constraint_projection(4)
            .expect("the added source finalizes");
        assert_eq!(sources.set_held_nodes(&mut solution, &[1.0; 4]), None);
    }

    #[test]
    fn a_floating_source_within_the_rounding_of_its_nodes_is_left_alone() {
        let mut sources = VoltageSources::new();
        sources.add("drive".to_string(), 1, 0, 1, 0.0);
        sources.add("sense".to_string(), 2, 3, 2, 0.0);
        let values = [5.0, 0.3];
        let mut unprojected = [5.0, 100.3, 100.0];
        assert!(!sources.holds_to_rounding(&unprojected, &values));
        sources
            .finalize_constraint_projection(3)
            .expect("a grounded and a floating source finalize");
        // 100.3 - 100.0 is not 0.3, and no other double at that voltage is
        // closer to it.
        assert_ne!(unprojected[1] - unprojected[2], values[1]);
        let changed = sources.enforce_voltage_constraint_values(&mut unprojected, &values);
        assert!(!changed.expect("a held solution projects"));
        assert_eq!(unprojected, [5.0, 100.3, 100.0]);

        // Off by more, or a node held against ground off by any amount, and
        // the sources take their nodes.
        for off in [
            [5.0, 100.3 + 1.0e-9, 100.0],
            [5.0_f64.next_up(), 100.3, 100.0],
            [5.0, Value::NAN, 100.0],
        ] {
            assert!(!sources.holds_to_rounding(&off, &values));
        }
        let mut off = [5.0_f64.next_up(), 100.3 + 1.0e-9, 100.0];
        let changed = sources.enforce_voltage_constraint_values(&mut off, &values);
        assert!(changed.expect("the sources project"));
        assert_eq!(off[0], 5.0);
        assert!(sources.holds_to_rounding(&off, &values));
    }

    #[test]
    fn grounded_source_chain_projects_in_linear_forest_order() {
        let mut sources = VoltageSources::new();
        sources.add("v3".to_string(), 3, 2, 3, -0.5);
        sources.add("v1".to_string(), 1, 0, 1, 1.0);
        sources.add("v2".to_string(), 2, 1, 2, 2.0);
        sources
            .finalize_constraint_projection(3)
            .expect("three-source tree finalizes");

        let mut solution = [0.9, 3.2, 2.4];
        sources
            .enforce_dc_voltage_constraints(&mut solution)
            .expect("chain projection succeeds");

        assert_eq!(
            solution.map(Value::to_bits),
            [1.0, 3.0, 2.5].map(Value::to_bits)
        );
    }

    #[test]
    fn floating_source_stack_preserves_least_squares_common_mode() {
        let mut sources = VoltageSources::new();
        sources.add("v12".to_string(), 2, 1, 1, 2.0);
        sources.add("v23".to_string(), 3, 2, 2, -0.5);
        sources
            .finalize_constraint_projection(3)
            .expect("floating source tree finalizes");

        let raw = [10.0, 13.0, 11.0];
        let expected_common_mode = (raw[0] + (raw[1] - 2.0) + (raw[2] - 1.5)) / 3.0;
        let mut solution = raw;
        sources
            .enforce_dc_voltage_constraints(&mut solution)
            .expect("floating projection succeeds");

        assert_close(solution[0], expected_common_mode);
        assert_close(solution[1] - solution[0], 2.0);
        assert_close(solution[2] - solution[1], -0.5);
    }

    #[test]
    fn cached_source_tree_uses_current_transient_and_scaled_dc_targets() {
        let mut sources = VoltageSources::new();
        sources.add_with_ac_and_spec(
            "vdrive".to_string(),
            1,
            0,
            1,
            SourceExcitation {
                dc_value: 2.0,
                ac_magnitude: 0.0,
                ac_phase: 0.0,
                source_spec: Some(SourceSpec::Sin {
                    offset: 1.0,
                    amplitude: 2.0,
                    frequency: 1.0,
                    delay: 0.0,
                    damping: 0.0,
                    phase: 0.0,
                    cycles: None,
                    timing_rule: crate::netlist::SinTimingRule::Dialect,
                }),
            },
        );
        sources.add("vstack".to_string(), 2, 1, 2, 3.0);
        sources
            .finalize_constraint_projection(2)
            .expect("dynamic source tree finalizes");

        let mut solution = [0.0, 0.0];
        sources
            .enforce_voltage_constraints(&mut solution, 0.0)
            .expect("initial transient projection succeeds");
        assert_eq!(solution.map(Value::to_bits), [1.0, 4.0].map(Value::to_bits));

        sources
            .enforce_voltage_constraints(&mut solution, 0.25)
            .expect("later transient projection succeeds");
        assert_close(solution[0], 3.0);
        assert_close(solution[1], 6.0);

        sources
            .enforce_scaled_dc_voltage_constraints(&mut solution, 0.5)
            .expect("scaled DC projection succeeds");
        assert_eq!(solution.map(Value::to_bits), [1.0, 2.5].map(Value::to_bits));
    }

    #[test]
    fn component_projection_evaluates_each_source_once() {
        let mut sources = VoltageSources::new();
        sources.add("v1".to_string(), 1, 0, 1, 1.0);
        sources.add("v2".to_string(), 2, 1, 2, 2.0);
        sources.add("v3".to_string(), 3, 2, 3, 3.0);
        sources
            .finalize_constraint_projection(3)
            .expect("source tree finalizes");

        let evaluations = [Cell::new(0_usize), Cell::new(0), Cell::new(0)];
        let mut solution = [0.0; 3];
        sources
            .project_constraint_components(&mut solution, |source_index| {
                evaluations[source_index].set(evaluations[source_index].get() + 1);
                sources.dc_values.get(source_index).copied()
            })
            .expect("component projection succeeds");

        assert_eq!(evaluations.map(|count| count.get()), [1, 1, 1]);
    }

    #[test]
    fn invalid_projection_input_never_partially_mutates_solution() {
        let mut sources = VoltageSources::new();
        sources.add("v1".to_string(), 1, 0, 1, 1.0);
        sources.add("v2".to_string(), 2, 1, 2, 2.0);
        sources
            .finalize_constraint_projection(2)
            .expect("source tree finalizes");

        let mut truncated = [7.0];
        let before = truncated.map(Value::to_bits);
        assert!(
            sources
                .enforce_dc_voltage_constraints(&mut truncated)
                .is_err()
        );
        assert_eq!(truncated.map(Value::to_bits), before);

        let mut non_finite = [7.0, Value::NAN];
        let before = non_finite.map(Value::to_bits);
        assert!(
            sources
                .enforce_dc_voltage_constraints(&mut non_finite)
                .is_err()
        );
        assert_eq!(non_finite.map(Value::to_bits), before);

        sources.dc_values[1] = Value::INFINITY;
        let mut bad_target = [7.0, 8.0];
        let before = bad_target.map(Value::to_bits);
        assert!(
            sources
                .enforce_dc_voltage_constraints(&mut bad_target)
                .is_err()
        );
        assert_eq!(bad_target.map(Value::to_bits), before);
    }

    #[test]
    fn ideal_source_loops_are_typed_topology_errors() {
        let mut parallel = VoltageSources::new();
        parallel.add("v1".to_string(), 1, 0, 1, 1.0);
        parallel.add("vparallel".to_string(), 1, 0, 2, 1.0);
        let error = parallel
            .finalize_constraint_projection(1)
            .expect_err("parallel ideal sources have non-unique branch currents");
        let message = error.to_string();
        assert!(message.contains("vparallel"));
        assert!(message.contains("singular ideal-source loop"));

        let mut self_loop = VoltageSources::new();
        self_loop.add("vself".to_string(), 1, 1, 1, 0.0);
        let error = self_loop
            .finalize_constraint_projection(1)
            .expect_err("self-loop ideal source has a non-unique branch current");
        assert!(error.to_string().contains("vself"));
    }

    #[test]
    fn topology_mutation_requires_explicit_projection_refinalization() {
        let mut sources = VoltageSources::new();
        sources.add("v1".to_string(), 1, 0, 1, 1.0);
        sources
            .finalize_constraint_projection(2)
            .expect("initial source topology finalizes");
        sources.node_pos[0] = 2;

        let mut solution = [9.0, 8.0];
        let before = solution.map(Value::to_bits);
        let error = sources
            .enforce_dc_voltage_constraints(&mut solution)
            .expect_err("stale topology is rejected");
        assert!(error.to_string().contains("changed after finalization"));
        assert_eq!(solution.map(Value::to_bits), before);

        sources.invalidate_constraint_projection();
        sources
            .finalize_constraint_projection(2)
            .expect("mutated topology refinalizes");
        sources
            .enforce_dc_voltage_constraints(&mut solution)
            .expect("refinalized topology projects");
        assert_eq!(solution[1].to_bits(), 1.0_f64.to_bits());
    }

    #[test]
    fn xyce_voltage_pulse_advertises_dynamic_device_max_timestep() {
        let mut sources = VoltageSources::new();
        sources.add_with_ac_and_spec(
            "vin".to_string(),
            1,
            0,
            1,
            SourceExcitation {
                dc_value: 0.0,
                ac_magnitude: 0.0,
                ac_phase: 0.0,
                source_spec: Some(pulse([
                    0.0, 1.0, 10.0e-9, 1.0e-9, 1.0e-9, 10.0e-9, 30.0e-9, 0.0,
                ])),
            },
        );
        sources.set_transient_context_with_dialect(
            1.0e-9,
            100.0e-9,
            crate::config::SpiceDialect::Xyce,
        );

        assert_close(
            sources
                .xyce_max_timestep_at(TimestepPolicy::Xyce, 9.0e-9)
                .expect("pre-delay cap"),
            1.0e-9,
        );
        assert_close(
            sources
                .xyce_max_timestep_at(TimestepPolicy::Xyce, 10.0e-9)
                .expect("post-delay cap"),
            3.0e-9,
        );
    }

    #[test]
    fn voltage_pulse_device_max_timestep_is_xyce_only() {
        let mut sources = VoltageSources::new();
        sources.add_with_ac_and_spec(
            "vin".to_string(),
            1,
            0,
            1,
            SourceExcitation {
                dc_value: 0.0,
                ac_magnitude: 0.0,
                ac_phase: 0.0,
                source_spec: Some(pulse([
                    0.0, 1.0, 10.0e-9, 1.0e-9, 1.0e-9, 10.0e-9, 30.0e-9, 0.0,
                ])),
            },
        );

        sources.set_transient_context_with_dialect(
            1.0e-9,
            100.0e-9,
            crate::config::SpiceDialect::Ngspice,
        );
        assert_eq!(
            sources.xyce_max_timestep_at(TimestepPolicy::Ngspice, 0.0),
            None
        );
        assert_close(
            sources
                .xyce_max_timestep_at(TimestepPolicy::Xyce, 0.0)
                .expect("explicit Xyce cap"),
            1.0e-9,
        );

        sources.set_transient_context(1.0e-9, 100.0e-9);
        assert_eq!(
            sources.xyce_max_timestep_at(TimestepPolicy::Native, 0.0),
            None
        );
    }

    #[test]
    fn xyce_voltage_sine_advertises_period_fraction_device_max_timestep() {
        let mut sources = VoltageSources::new();
        sources.add_with_ac_and_spec(
            "vin".to_string(),
            1,
            0,
            1,
            SourceExcitation {
                dc_value: 0.0,
                ac_magnitude: 0.0,
                ac_phase: 0.0,
                source_spec: Some(SourceSpec::Sin {
                    offset: 0.0,
                    amplitude: 1.0,
                    frequency: 20.0e6,
                    delay: 0.0,
                    damping: 0.0,
                    phase: 0.0,
                    cycles: None,
                    timing_rule: crate::netlist::SinTimingRule::Dialect,
                }),
            },
        );
        sources.set_transient_context_with_dialect(
            1.0e-9,
            100.0e-9,
            crate::config::SpiceDialect::Xyce,
        );

        assert_close(
            sources
                .xyce_max_timestep_at(TimestepPolicy::Xyce, 0.0)
                .expect("sine cap"),
            5.0e-9,
        );

        sources.source_specs[0] = Some(SourceSpec::Sin {
            offset: 0.0,
            amplitude: 1.0,
            frequency: Value::NAN,
            delay: 0.0,
            damping: 0.0,
            phase: 0.0,
            cycles: None,
            timing_rule: crate::netlist::SinTimingRule::Dialect,
        });
        // Xyce 7.10 refuses a SIN without FREQ ("V0, VA and FREQ are
        // required"), so the Xyce dialect takes the precedence default,
        // LTspice 26's 0 Hz: a constant waveform with no device cap. A deck
        // written for ngspice keeps the manual's 1/TSTOP and its cap.
        assert_eq!(
            sources.xyce_max_timestep_at(TimestepPolicy::Xyce, 0.0),
            None
        );
        sources.set_transient_context_with_dialect(
            1.0e-9,
            100.0e-9,
            crate::netlist::SourceRules::new(
                crate::config::SpiceDialect::Xyce,
                Some(crate::netlist::SourceSimulator::Ngspice),
            ),
        );
        assert_close(
            sources
                .xyce_max_timestep_at(TimestepPolicy::Xyce, 0.0)
                .expect("default-frequency sine cap"),
            10.0e-9,
        );

        sources.source_specs[0] = Some(SourceSpec::Sin {
            offset: 0.0,
            amplitude: 1.0,
            frequency: 0.0,
            delay: 0.0,
            damping: 0.0,
            phase: 0.0,
            cycles: None,
            timing_rule: crate::netlist::SinTimingRule::Dialect,
        });
        // Xyce SinData::getMaxTimeStepSize returns 0.1 / FREQ. An
        // authored zero is a constant waveform with no finite device cap.
        assert_eq!(
            sources.xyce_max_timestep_at(TimestepPolicy::Xyce, 0.0),
            None
        );
    }

    fn sine(frequency: Value) -> SourceSpec {
        SourceSpec::Sin {
            offset: 0.0,
            amplitude: 1.0,
            frequency,
            delay: 0.0,
            damping: 0.0,
            phase: 0.0,
            cycles: None,
            timing_rule: crate::netlist::SinTimingRule::Dialect,
        }
    }

    /// `SIN(0 1)`: FREQ omitted is 1/TSTOP in the ngspice manual (§4.1.2),
    /// and ngspice-47 measured runs one cycle over TSTOP. LTspice 26 measured
    /// runs the same card at 0 Hz, a constant VO, and RSpice's own rules
    /// follow LTspice, the first measured oracle in precedence. Xyce 7.10
    /// refuses a SIN without FREQ, so its dialect takes RSpice's value.
    #[test]
    fn sin_omitted_frequency_is_one_cycle_over_tstop_only_under_ngspice() {
        let spec = sine(Value::NAN);

        let ngspice = source_at(&spec, 2.5e-9, ngspice_transient_context(1.0e-9, 10.0e-9));
        assert_close(ngspice, 1.0);
        for ctx in [
            transient_context(1.0e-9, 10.0e-9),
            xyce_transient_context(1.0e-9, 10.0e-9),
        ] {
            assert_close(source_at(&spec, 2.5e-9, ctx), 0.0);
        }
    }

    /// An authored zero FREQ takes its default under the ngspice manual
    /// (§4.1: a parameter set to zero takes its default), as ngspice-47
    /// measured runs it. Xyce 7.10 and LTspice 26 measured keep the zero.
    #[test]
    fn sin_zero_frequency_is_one_cycle_over_tstop_only_under_ngspice() {
        let spec = sine(0.0);

        let ngspice = source_at(&spec, 2.5e-9, ngspice_transient_context(1.0e-9, 10.0e-9));
        assert_close(ngspice, 1.0);
        for ctx in [
            transient_context(1.0e-9, 10.0e-9),
            xyce_transient_context(1.0e-9, 10.0e-9),
        ] {
            assert_close(source_at(&spec, 2.5e-9, ctx), 0.0);
        }
    }

    fn exponential(timing: [Value; 4]) -> SourceSpec {
        let [td1, tau1, td2, tau2] = timing;
        SourceSpec::Exp {
            v1: 0.0,
            v2: 1.0,
            td1,
            tau1,
            td2,
            tau2,
            timing_rule: Default::default(),
        }
    }

    /// `EXP(0 1)` under the ngspice manual (§4.1.3) and Xyce 7.10 measured:
    /// TD1 = 0, TAU1 = TAU2 = TSTEP, TD2 = TD1 + TSTEP. ngspice-47 measured
    /// delays the rise by TSTEP, against its manual's TD1 default of 0.
    #[test]
    fn exp_omitted_timing_follows_the_manual_under_ngspice_and_xyce() {
        let spec = exponential([Value::NAN; 4]);

        for ctx in [
            ngspice_transient_context(1.0e-9, 10.0e-9),
            xyce_transient_context(1.0e-9, 10.0e-9),
        ] {
            // Rising from TD1 = 0: V1 + (V2-V1)*(1 - exp(-t/TAU1)).
            assert_close(source_at(&spec, 0.5e-9, ctx), 1.0 - (-0.5f64).exp());
            // Past TD2 = 1 ns the decay term comes in.
            assert_close(
                source_at(&spec, 1.5e-9, ctx),
                (1.0 - (-1.5f64).exp()) - (1.0 - (-0.5f64).exp()),
            );
        }
    }

    /// `EXP(0 1)` under RSpice's own rules, field by field: QSPICE refuses
    /// an EXP without TD1 and TAU1, so they take LTspice 26's measured 0, an
    /// ideal rise at 0 s; QSPICE measured never falls when TD2 and TAU2 are
    /// left out, so the card steps to V2 and holds. Under RSPICE_SOURCE=LTSPICE
    /// the fall starts at TD1 too and the card is a constant V1, as LTspice
    /// runs it.
    #[test]
    fn exp_omitted_timing_steps_and_holds_under_rspices_rules() {
        let spec = exponential([Value::NAN; 4]);

        let ctx = transient_context(1.0e-9, 10.0e-9);
        assert_close(source_at(&spec, 0.0, ctx), 0.0);
        for time in [0.5e-9, 1.5e-9, 9.0e-9] {
            assert_close(source_at(&spec, time, ctx), 1.0);
        }

        let mut ltspice = ctx;
        ltspice.as_mut().expect("transient context").rules = crate::netlist::SourceRules::new(
            crate::config::SpiceDialect::BestAvailable,
            Some(crate::netlist::SourceSimulator::Ltspice),
        );
        for time in [0.5e-9, 1.5e-9, 9.0e-9] {
            assert_close(source_at(&spec, time, ltspice), 0.0);
        }
    }

    /// `EXP(0 1 10u 5u 30u)` over `tran 1u 100u`: QSPICE measured never
    /// falls with TAU2 left out, so RSpice's own rules hold V2 past TD2;
    /// Xyce and ngspice fall from TD2 with a TSTEP time constant.
    #[test]
    fn exp_without_a_fall_time_constant_holds_under_rspices_rules() {
        let spec = exponential([10.0e-6, 5.0e-6, 30.0e-6, Value::NAN]);

        let best = transient_context(1.0e-6, 100.0e-6);
        assert_close(source_at(&spec, 60.0e-6, best), 1.0 - (-10.0f64).exp());
        let ngspice = ngspice_transient_context(1.0e-6, 100.0e-6);
        assert_close(
            source_at(&spec, 60.0e-6, ngspice),
            (-30.0f64).exp() - (-10.0f64).exp(),
        );
    }

    /// An authored zero TAU1, TD2 or TAU2 reads as omitted under the ngspice
    /// manual (§4.1); the authored zero TD1 is its default and stands. QSPICE
    /// and LTspice 26 measured run a zero time constant as an ideal step and a
    /// zero TD2 as a fall with the rise, so under RSpice's own rules the card
    /// is a constant V1.
    #[test]
    fn exp_explicit_zero_timing_is_read_by_the_dialect() {
        let spec = exponential([0.0; 4]);

        let ngspice = ngspice_transient_context(1.0e-9, 10.0e-9);
        assert_close(source_at(&spec, 0.5e-9, ngspice), 1.0 - (-0.5f64).exp());
        assert_close(
            source_at(&spec, 1.5e-9, ngspice),
            (1.0 - (-1.5f64).exp()) - (1.0 - (-0.5f64).exp()),
        );

        let best = transient_context(1.0e-9, 10.0e-9);
        for time in [0.5e-9, 1.5e-9] {
            assert_close(source_at(&spec, time, best), 0.0);
        }
    }

    /// `EXP(0 1 10u 5u 0 10u)` over `tran 1u 100u`: QSPICE and LTspice 26
    /// measured start the zero TD2's fall at TD1, with the rise (max error
    /// 2.9e-5 and 2.4e-5 against that reading, 0.62 against a fall from 0 s);
    /// ngspice-47 measured starts it at TD1 + TSTEP, the manual's default.
    /// Xyce keeps the zero.
    #[test]
    fn exp_zero_fall_delay_falls_with_the_rise_under_rspices_rules() {
        let spec = exponential([10.0e-6, 5.0e-6, 0.0, 10.0e-6]);
        let at = 20.0e-6;

        let best = source_at(&spec, at, transient_context(1.0e-6, 100.0e-6));
        assert_close(best, (-1.0f64).exp() - (-2.0f64).exp());

        let ngspice = source_at(&spec, at, ngspice_transient_context(1.0e-6, 100.0e-6));
        assert_close(ngspice, (-0.9f64).exp() - (-2.0f64).exp());
    }

    #[test]
    fn xyce_exp_explicit_zero_td1_starts_immediately() {
        let spec = SourceSpec::Exp {
            v1: 0.0,
            v2: 1.0,
            td1: 0.0,
            tau1: 1.0e-9,
            td2: 1.0,
            tau2: 1.0,
            timing_rule: Default::default(),
        };
        let value = source_at(&spec, 0.5e-9, xyce_transient_context(1.0e-9, 10.0e-9));
        assert_close(value, 1.0 - (-0.5f64).exp());
    }

    #[test]
    fn sin_holds_phase_value_before_delay() {
        // SIN with PHASE=90deg holds VO + VA*sin(PHASE) until TD.
        let spec = SourceSpec::Sin {
            offset: 1.0,
            amplitude: 2.0,
            frequency: 1.0e3,
            delay: 5.0e-9,
            damping: 0.0,
            phase: std::f64::consts::FRAC_PI_2,
            cycles: None,
            timing_rule: crate::netlist::SinTimingRule::Dialect,
        };
        let value = source_at(&spec, 1.0e-9, transient_context(1.0e-9, 10.0e-9));
        assert_close(value, 3.0);
    }

    /// `PULSE(V1 V2 TD TR TF)` holds V2 to TSTOP: PW omitted is TSTOP in the
    /// ngspice manual (§4.1.1), and QSPICE and Xyce 7.10 measured hold
    /// `PULSE(0 5 10u 4u 2u)` over `tran 1u 100u`. ngspice-47 measured runs
    /// that card as one triangle, back at 0 V by 16 us, against its own
    /// manual; the manual is ngspice's default. LTspice 26 measured runs the
    /// same triangle, and a deck that says it came from LTspice gets it.
    #[test]
    fn pulse_width_omitted_after_explicit_rise_and_fall_holds_to_the_stop() {
        let spec = SourceSpec::Pulse {
            v1: 0.0,
            v2: 1.0,
            delay: 1.0e-9,
            rise: 2.0e-9,
            fall: 3.0e-9,
            width: Value::NAN,
            period: Value::NAN,
            pulse_count: 0.0,
            width_defaults_to_zero: true,
            timing_rule: Default::default(),
        };

        for ctx in [
            transient_context(0.5e-9, 20.0e-9),
            ngspice_transient_context(0.5e-9, 20.0e-9),
            xyce_transient_context(0.5e-9, 20.0e-9),
        ] {
            assert_close(source_at(&spec, 2.0e-9, ctx), 0.5);
            assert_close(source_at(&spec, 3.5e-9, ctx), 1.0);
            assert_close(source_at(&spec, 19.0e-9, ctx), 1.0);
        }

        let mut ltspice = transient_context(0.5e-9, 20.0e-9);
        ltspice.as_mut().expect("transient context").rules = crate::netlist::SourceRules::new(
            crate::config::SpiceDialect::BestAvailable,
            Some(crate::netlist::SourceSimulator::Ltspice),
        );
        assert_close(source_at(&spec, 2.0e-9, ltspice), 0.5);
        assert_close(source_at(&spec, 3.5e-9, ltspice), 5.0 / 6.0);
        assert_close(source_at(&spec, 19.0e-9, ltspice), 0.0);
    }

    /// An omitted PER is TSTOP, so the pulse fires once: the ngspice manual
    /// (§4.1.1) and the Xyce Reference Guide (Table 2-60) say so.
    ///
    /// ngspice-47 measured, `PULSE(0 5 10u 4u 2u 20u)` over `tran 1u 100u`:
    /// one pulse, falling at 34-36 us and holding 0 V to 99 us. ngspice-46
    /// repeated it on TR + PW + TF, against its manual.
    #[test]
    fn pulse_omitted_period_is_the_stop_time() {
        let spec = pulse([0.0, 1.0, 10.0e-6, 1.0e-6, 1.0e-6, 100.0e-3, Value::NAN, 0.0]);

        for ctx in [
            transient_context(0.5e-6, 400.0e-3),
            ngspice_transient_context(0.5e-6, 400.0e-3),
        ] {
            assert_close(source_at(&spec, 100.0115e-3, ctx), 0.5);
            assert_close(source_at(&spec, 100.01208e-3, ctx), 0.0);
            assert_close(source_at(&spec, 150.0e-3, ctx), 0.0);
            assert_close(source_at(&spec, 250.0e-3, ctx), 0.0);
        }
    }

    /// An authored zero PER takes its default, TSTOP, under the ngspice
    /// manual (§4.1: a parameter set to zero takes its default). ngspice-47
    /// measured, `PULSE(0 5 10u 4u 2u 20u 0)` over `tran 1u 100u`: one pulse,
    /// 0 V from 36 us to 99 us. Xyce keeps the authored zero, a one-shot.
    #[test]
    fn ngspice_pulse_authored_zero_period_is_the_stop_time() {
        let spec = pulse([0.0, 5.0, 10.0e-6, 4.0e-6, 2.0e-6, 20.0e-6, 0.0, 0.0]);

        let ctx = ngspice_transient_context(1.0e-6, 100.0e-6);
        assert_close(source_at(&spec, 12.0e-6, ctx), 2.5);
        assert_close(source_at(&spec, 35.0e-6, ctx), 2.5);
        for time in [37.0e-6, 50.0e-6, 70.0e-6, 99.0e-6] {
            assert_close(source_at(&spec, time, ctx), 0.0);
        }
    }

    #[test]
    fn ngspice_two_level_pulse_omitted_width_defaults_to_stop_time() {
        let spec = pulse([
            0.0,
            1.0,
            0.0,
            Value::NAN,
            Value::NAN,
            Value::NAN,
            Value::NAN,
            0.0,
        ]);

        assert_close(
            source_at(&spec, 7.0, ngspice_transient_context(0.1, 7.0)),
            1.0,
        );
    }

    /// `PULSE(V1 V2 TD TR)` is a step under the default dialect, not an
    /// oscillator.
    ///
    /// The source is `v1 1 0 0.0 pulse(0 1 1e-4 1e-6)` from
    /// `tests/paranoia/xspice/xspice_c3.cir` over `tran 1e-5 1e-3`. With PW
    /// omitted and only TR authored, the ngspice 47 oracle holds v(1) at 1.0
    /// for the rest of the run. Resolving PW to zero instead makes the
    /// omitted PER collapse to TR + TF — an 11 us period — and the step comes
    /// back down: ngspice 46 ends that run at 0.2 V, and so did every
    /// `BestAvailable` run before this rule stopped being dialect-gated.
    #[test]
    fn two_level_pulse_omitted_width_holds_to_stop_under_the_default_dialect() {
        let spec = pulse([
            0.0,
            1.0,
            1.0e-4,
            1.0e-6,
            Value::NAN,
            Value::NAN,
            Value::NAN,
            0.0,
        ]);

        let ctx = transient_context(1.0e-5, 1.0e-3);
        for time in [1.5e-4, 5.0e-4, 1.0e-3] {
            assert_close(source_at(&spec, time, ctx), 1.0);
        }
    }

    #[test]
    fn xyce_pulse_omitted_period_defaults_to_transient_stop_time() {
        let spec = pulse([0.0, 1.0, 10.0e-6, 1.0e-6, 1.0e-6, 100.0e-3, Value::NAN, 0.0]);

        let ctx = xyce_transient_context(0.5e-6, 400.0e-3);
        assert_close(source_at(&spec, 100.0115e-3, ctx), 0.5);
        assert_close(source_at(&spec, 100.01208e-3, ctx), 0.0);
    }

    #[test]
    fn xyce_pulse_defaults_only_omitted_timing_fields() {
        let explicit = VoltageSources::resolve_pulse_timing_with_defaults(
            -1.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.02,
            0.8,
            crate::config::SpiceDialect::Xyce,
        );
        assert_eq!(explicit, (-1.0, 0.0, 0.0, 0.0, 0.0));

        let omitted = VoltageSources::resolve_pulse_timing_with_defaults(
            Value::NAN,
            Value::NAN,
            Value::NAN,
            Value::NAN,
            Value::NAN,
            0.02,
            0.8,
            crate::config::SpiceDialect::Xyce,
        );
        assert_eq!(omitted, (0.0, 0.02, 0.02, 0.8, 0.8));
    }

    #[test]
    fn ngspice_pulse_keeps_authored_delay_and_nonpositive_edge_compatibility() {
        let resolved = VoltageSources::resolve_pulse_timing_with_defaults(
            -1.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.02,
            0.8,
            crate::config::SpiceDialect::Ngspice,
        );
        // ngspice manual §4.1: a zero TR, TF or PER takes its default; an
        // authored zero PW stays zero.
        assert_eq!(resolved, (-1.0, 0.02, 0.02, 0.0, 0.8));
    }

    #[test]
    fn xyce_explicit_zero_pulse_edges_are_instantaneous() {
        let spec = pulse([0.0, 20.0, 0.0, 0.0, 0.0, 0.2, 0.4, 0.0]);
        let context = xyce_transient_context(0.02, 0.8);

        assert_eq!(source_at(&spec, 0.0, context).to_bits(), 0.0_f64.to_bits());
        assert_eq!(
            source_at(&spec, 1.0e-12, context).to_bits(),
            20.0_f64.to_bits()
        );
        assert_eq!(source_at(&spec, 0.2, context).to_bits(), 20.0_f64.to_bits());
        assert_eq!(
            source_at(&spec, 0.2 + 1.0e-12, context).to_bits(),
            0.0_f64.to_bits()
        );
    }

    #[test]
    fn xyce_pulse_exact_rise_endpoint_is_bounded_with_zero_tolerance() {
        for rise in [1e-15_f64, 1e-9, 0.25] {
            let spec = pulse([0.0, -2.0, 0.0, rise, rise, 10.0, 20.0, 0.0]);
            let mut context = xyce_transient_context(rise, 20.0);
            context.as_mut().unwrap().xyce_breakpoint_tolerance = Some(0.0);
            for time in [
                f64::from_bits(rise.to_bits() - 1),
                rise,
                f64::from_bits(rise.to_bits() + 1),
            ] {
                let actual = source_at(&spec, time, context);
                assert!(
                    (actual + 2.0).abs() < 1e-14,
                    "rise={rise}, time={time}, value={actual}"
                );
            }
        }
    }

    #[test]
    fn xyce_pulse_boundaries_use_accepted_state_breakpoint_tolerance() {
        let spec = pulse([0.0, 20.0, 0.0, 0.0, 0.0, 0.2, 0.4, 0.0]);
        let mut context = xyce_transient_context(0.02, 0.8);
        let tolerance = 1.0e-9;
        context
            .as_mut()
            .expect("test transient context")
            .xyce_breakpoint_tolerance = Some(tolerance);

        assert_eq!(
            source_at(&spec, 0.2 + tolerance * 0.5, context).to_bits(),
            20.0_f64.to_bits()
        );
        assert_eq!(
            source_at(&spec, 0.2 + tolerance * 2.0, context).to_bits(),
            0.0_f64.to_bits()
        );
    }

    #[test]
    fn xyce_negative_pulse_period_matches_nonzero_period_wrapping() {
        let spec = pulse([-2.0, 5.0, 0.0, 0.0, 0.0, 0.2, -0.4, 0.0]);
        let context = xyce_transient_context(0.02, 0.8);

        for time in [0.0, 1.0e-12, 0.1, 0.4, 1.0] {
            assert_eq!(
                source_at(&spec, time, context).to_bits(),
                (-2.0_f64).to_bits(),
                "time={time:.17e}"
            );
        }
    }

    /// `tests/paranoia/xspice/original-examples/arbitrary_phase.deck`, whose
    /// own comment calls the eighth argument a phase. ngspice reads it that
    /// way only under `set ngbehavior=xs`; by default it is a pulse count, so
    /// the waveform is an ordinary PULSE and the 45 periods it allows run
    /// far past this deck's 2 ms stop time.
    #[test]
    fn eighth_pulse_argument_counts_periods_rather_than_shifting_phase() {
        let spec = pulse([-1.0, 1.0, 0.0, 1.0e-5, 1.0e-5, 5.0e-4, 1.0e-3, 45.0]);

        let ctx = transient_context(2.0e-5, 2.0e-3);
        for (time, expected) in [
            (0.0, -1.0),
            (1.0e-7, -0.98),
            (4.0e-7, -0.92),
            (1.6e-6, -0.68),
        ] {
            assert_close(source_at(&spec, time, ctx), expected);
        }

        // Past 45 periods the train has ended and the source holds V1.
        assert_close(source_at(&spec, 4.52e-2, ctx), -1.0);
    }

    /// `pulse(0 1 2e-8 1e-9 1e-9)` from
    /// `tests/paranoia/xspice/original-examples/digital_models.deck`, whose
    /// comment calls it an enable: PW and PER are both omitted, so both are
    /// TSTOP (ngspice manual §4.1.1) and the source steps to V2 at 20 ns and
    /// holds. ngspice-47 fires a single triangle instead, against its manual.
    #[test]
    fn pulse_with_no_width_and_no_period_steps_and_holds() {
        let spec = SourceSpec::Pulse {
            v1: 0.0,
            v2: 1.0,
            delay: 2.0e-8,
            rise: 1.0e-9,
            fall: 1.0e-9,
            width: Value::NAN,
            period: Value::NAN,
            pulse_count: 0.0,
            width_defaults_to_zero: true,
            timing_rule: Default::default(),
        };

        let ctx = ngspice_transient_context(1.0e-8, 1.0e-7);
        for (time, expected) in [
            (1.9e-8, 0.0),
            (2.05e-8, 0.5),
            (2.1e-8, 1.0),
            (2.2e-8, 1.0),
            (5.0e-8, 1.0),
            (1.0e-7, 1.0),
        ] {
            assert_close(source_at(&spec, time, ctx), expected);
        }
    }

    /// `pulse(0 5 2ns 2ns 2ns 80ns)` from `tests/ngspice/general/rtlinv.cir`
    /// over `tran 1ns 400ns`: PER omitted is TSTOP, so one pulse. ngspice-47
    /// measured: high from 4 ns, falling at 84-86 ns, 0 V to 400 ns.
    #[test]
    fn ngspice_pulse_with_authored_width_and_no_period_fires_once() {
        let spec = pulse([0.0, 5.0, 2.0e-9, 2.0e-9, 2.0e-9, 8.0e-8, Value::NAN, 0.0]);

        let ctx = ngspice_transient_context(1.0e-9, 4.0e-7);
        assert_close(source_at(&spec, 5.0e-8, ctx), 5.0);
        assert_close(source_at(&spec, 8.5e-8, ctx), 2.5);
        for time in [8.8e-8, 1.72e-7, 3.0e-7] {
            assert_close(source_at(&spec, time, ctx), 0.0);
        }
    }

    /// TD shifts the table and R repeats it from its knot in every dialect.
    /// Before TD, Xyce's table is 0 (`PWLinData::updateSource`); QSPICE and
    /// ngspice (`vsrcload.c`: `time -= td; if (time <= t0) value = v0`) hold
    /// the first value, under RSpice's own rules and the ngspice dialect.
    #[test]
    fn pwl_delay_and_repeat_follow_the_dialect_before_td() {
        let spec = SourceSpec::Pwl {
            points: vec![(0.0, 2.0), (2.0, 4.0), (4.0, 0.0)],
            delay: 1.0,
            repeat_from: Some(2.0),
        };
        for (context, before_td) in [
            (None, 2.0),
            (transient_context(1e-3, 10.0), 2.0),
            (ngspice_transient_context(1e-3, 10.0), 2.0),
            (xyce_transient_context(1e-3, 10.0), 0.0),
        ] {
            for time in [0.0, 0.5] {
                assert_close(source_at(&spec, time, context), before_td);
                for side in [SourceTimeSide::LeftLimit, SourceTimeSide::RightLimit] {
                    assert_eq!(
                        VoltageSources::source_time_component_on_side::<false>(
                            &spec,
                            time.max(1e-3),
                            context,
                            PwlSnapshot::default(),
                            side,
                        ),
                        before_td,
                    );
                }
                assert_eq!(
                    VoltageSources::source_time_component::<true>(
                        &spec,
                        time,
                        context,
                        PwlSnapshot::default()
                    ),
                    0.0
                );
            }
            assert_close(source_at(&spec, 1.0, context), 2.0);
            assert_close(source_at(&spec, 3.5, context), 3.0);
            assert_close(source_at(&spec, 5.5, context), 3.0);
            assert_close(source_at(&spec, 7.0, context), 0.0);
        }
    }

    #[test]
    fn a_nonfinite_dc_current_is_not_silently_removed() {
        let mut sources = CurrentSources::new();
        sources.add("I1".into(), 1, 0, 0.0);
        for value in [
            0.0,
            Value::MAX,
            Value::INFINITY,
            Value::NEG_INFINITY,
            Value::NAN,
        ] {
            sources.dc_values[0] = value;
            let mut rhs = [0.0];
            sources.stamp_all(&mut rhs);
            if value.is_nan() {
                assert!(rhs[0].is_nan());
                assert!(sources.value_at_time(0, 0.0).is_nan());
            } else {
                assert_eq!(rhs[0], -value);
                assert_eq!(sources.value_at_time(0, 0.0), value);
            }
        }
    }

    #[test]
    fn current_source_pwl_without_dc_uses_zero_transient_baseline() {
        let mut sources = CurrentSources::new();
        sources.add_with_ac_and_spec(
            "is".to_string(),
            1,
            0,
            SourceExcitation {
                dc_value: Value::NAN,
                ac_magnitude: 0.0,
                ac_phase: 0.0,
                source_spec: Some(SourceSpec::Pwl {
                    points: vec![(0.0, 0.0), (1.0e-6, 1.0e-3)],
                    delay: 0.0,
                    repeat_from: None,
                }),
            },
        );

        let mut rhs = vec![0.0];
        sources.stamp_all(&mut rhs);
        assert_eq!(rhs[0], 0.0);

        sources.stamp_transient_rhs(&mut rhs, 0.5e-6);
        assert_close(rhs[0], -0.5e-3);
        assert_close(sources.max_dc_to_transient_delta(0.5e-6), 0.5e-3);
    }

    #[test]
    fn pwl_ramps_keep_finite_values_and_slopes_across_large_changes() {
        let points = [(-1e308, -1e308), (1e308, 1e308)];
        for sorted in [false, true] {
            for time in [0.0, 1.0, 1e-300] {
                assert_eq!(
                    VoltageSources::pwl_time_component::<false>(
                        &points, time, 0.0, None, sorted, false
                    ),
                    time
                );
                assert_eq!(
                    VoltageSources::pwl_time_component::<true>(
                        &points, time, 0.0, None, sorted, false
                    ),
                    1.0
                );
                for side in [SourceTimeSide::LeftLimit, SourceTimeSide::RightLimit] {
                    assert_eq!(
                        VoltageSources::pwl_limit::<false>(&points, time, 0.0, None, side, false),
                        time
                    );
                }
            }
        }
    }

    #[test]
    fn long_pat_windows_match_repeated_short_words() {
        for word in ["00001111", "01010011"] {
            let short = crate::netlist::PatData::from(format!("B{word}"));
            let long = crate::netlist::PatData::from(format!("B{}", word.repeat(32)));
            // Cross an interior run, then the long pattern's own seam.
            for tick in 0..=2048 {
                let time = Value::from(tick) / 8.0;
                let sample = |data: &crate::netlist::PatData| {
                    let slope = |side| {
                        VoltageSources::pat_limit::<true>(
                            [1., 0.],
                            [-80., 0.25, 0.5, 1.],
                            data,
                            -1,
                            time,
                            side,
                        )
                    };
                    [
                        VoltageSources::pat_time_component::<false>(
                            1., 0., -80., 0.25, 0.5, 1., data, -1, time,
                        ),
                        slope(SourceTimeSide::LeftLimit),
                        slope(SourceTimeSide::RightLimit),
                    ]
                };
                assert_eq!(sample(&long), sample(&short), "{word} t={time}");
            }
        }
    }

    #[test]
    fn published_pat_keeps_large_finite_plateaus_slopes_and_seams() {
        for (data, sign) in [("B10", 1.0), ("B01", -1.0)] {
            let data = &crate::netlist::PatData::from(data);
            let value = |hi, lo, time| {
                VoltageSources::pat_time_component::<false>(
                    hi, lo, 0.0, 4.0, 4.0, 10.0, data, -1, time,
                )
            };
            assert_eq!(value(1e308, -1e308, 4.0), sign * 1e308);
            assert_eq!(value(1e308, -1e308, 10.0), 0.0);
            assert_eq!(
                VoltageSources::pat_time_component::<true>(
                    1e308, -1e308, 0.0, 4.0, 4.0, 10.0, data, -1, 10.0,
                ),
                -sign * 5e307
            );
            assert_eq!(value(1e308, -1e308, 20.0), 1e308);
            assert_eq!(value(7.0, 3.0, 20.0), 2.0);
        }
    }

    #[test]
    fn published_pat_uses_the_outgoing_edge_and_exact_cycle_clock() {
        let delay = 2_f64.powi(52);
        for (data, after) in [("B01", 1.), ("B10", 0.)] {
            let data = &crate::netlist::PatData::from(data);
            let time = delay + 1.0;
            assert_eq!(
                VoltageSources::pat_time_component::<false>(
                    1., 0., delay, 0.25, 0.25, 1., data, 0, time,
                ),
                after
            );
            assert_eq!(
                VoltageSources::pat_time_component::<true>(
                    1., 0., delay, 0.25, 0.25, 1., data, 0, time,
                ),
                0.0
            );

            let seam = 0.1e-9 + 999927.0 * (2.0 * 10e-9);
            let value = VoltageSources::pat_time_component::<false>(
                1.3, 0.2, 0.1e-9, 20e-15, 20e-15, 10e-9, data, -1, seam,
            );
            assert_eq!(value, 0.5 * (1.3 - 0.2));
        }
    }

    #[test]
    fn repeated_pat_keeps_narrow_ramps_inside_their_scheduled_levels() {
        for (delay, sample, width, time, rising) in [
            (0.13, 0.7, 0.07, 1400000.83, 6.000000018665564),
            // At cycle 197 the ideal numerator is time - origin - 197 *
            // (2 * sample) - (sample - width / 2), with all operands kept
            // as exact binary rationals through the ramp interpolation.
            (
                -1000.0,
                1e-5,
                1e-17,
                0.003930000000081804,
                6.356489325652321,
            ),
            // One tick inside a late edge. The inverse projection lies
            // outside its authored segment and must not create a new peak.
            (-0.13, 0.7, 7e-10, 1400000.5700000003, 10.0),
        ] {
            for (data, expected) in [("B01", rising), ("B10", 12.0 - rising)] {
                let data = &crate::netlist::PatData::from(data);
                let published = VoltageSources::pat_time_component::<false>(
                    10.0, 2.0, delay, width, width, sample, data, -1, time,
                );
                assert!((published - expected).abs() < 1e-13);
                for side in [SourceTimeSide::LeftLimit, SourceTimeSide::RightLimit] {
                    let value = VoltageSources::pat_limit::<false>(
                        [10.0, 2.0],
                        [delay, width, width, sample],
                        data,
                        -1,
                        time,
                        side,
                    );
                    assert!((value - expected).abs() < 1e-13);
                }
            }
        }
    }

    #[test]
    fn projected_first_knots_use_the_next_distinct_segment() {
        let delay = 2_f64.powi(52);
        for sorted in [false, true] {
            for end in [0.0, 2.0] {
                let points = [(0., 0.), (0.25, 1.), (0.4, end), (1., 3.)];
                assert_eq!(
                    VoltageSources::pwl_time_component::<false>(
                        &points, delay, delay, None, sorted, false
                    ),
                    0.0
                );
                assert_eq!(
                    VoltageSources::pwl_time_component::<true>(
                        &points, delay, delay, None, sorted, false
                    ),
                    (3.0 - end) / 0.6
                );
            }
        }
    }

    #[test]
    fn inverse_pwl_clocks_keep_the_last_sample_before_a_knot() {
        let points = [(0.0, 1e30), (1.0, 1.0)];
        for (delay, repeat) in [(-0.5, None), (-1.5, Some(0.0))] {
            let mut time = 0.5_f64;
            for _ in 0..5 {
                time = time.next_down();
                let expected = (0.5 - time) * 1e30 + 1.0;
                let value = VoltageSources::pwl_time_component::<false>(
                    &points, time, delay, repeat, true, false,
                );
                assert!((value / expected - 1.0).abs() < 1e-15);
                for side in [SourceTimeSide::LeftLimit, SourceTimeSide::RightLimit] {
                    let value = VoltageSources::pwl_limit::<false>(
                        &points, time, delay, repeat, side, false,
                    );
                    assert!((value / expected - 1.0).abs() < 1e-15);
                }
            }
        }
    }

    #[test]
    fn published_pwl_ramps_use_the_scheduled_knots_and_outgoing_slopes() {
        for (delay, period) in [(1e-3, 1e-15), (1e12, 1.0), (1.8e16, 100.0)] {
            let peak = period * 0.1;
            let points = [(0.0, 0.0), (peak, 1.0), (period, 0.0)];
            for sorted in [false, true] {
                for cycle in [0.0, 1.0, 17.0] {
                    let knot: Value = (delay + peak) + period * cycle;
                    let value = |time| {
                        VoltageSources::pwl_time_component::<false>(
                            &points,
                            time,
                            delay,
                            Some(0.0),
                            sorted,
                            false,
                        )
                    };
                    let slope = |time| {
                        VoltageSources::pwl_time_component::<true>(
                            &points,
                            time,
                            delay,
                            Some(0.0),
                            sorted,
                            false,
                        )
                    };
                    assert_eq!(value(knot), 1.0);
                    assert!(value(knot.next_down()) < 1.0);
                    assert!(value(knot.next_up()) < 1.0);
                    assert!(slope(knot.next_down()) > 0.0);
                    assert!(slope(knot) < 0.0);
                    assert!(slope(knot.next_up()) < 0.0);
                }
            }
        }
        let falling = [(0.1, 1.0), (0.2, 0.0)];
        let slope = |time| {
            VoltageSources::pwl_time_component::<true>(&falling, time, 1e12, None, true, false)
        };
        assert_eq!(slope(1e12 + 0.1), -10.0);
        assert_eq!(slope(1e12 + 0.2), 0.0);

        let shifted = [(1e12 + 0.1, 1.0), (1e12 + 0.2, 0.0)];
        let end: Value = shifted[1].0 - 1e12;
        assert!(
            VoltageSources::pwl_time_component::<true>(
                &shifted,
                end.next_down(),
                -1e12,
                None,
                true,
                false,
            ) < 0.0
        );
    }

    #[test]
    fn published_pwl_seam_impulses_use_the_level_after_the_whole_step() {
        use crate::device::pwl_file::PwlWaveform;

        for (delay, second) in [(0.125, 0.0), (2_f64.powi(52), 0.25)] {
            for end in [1.0, 7.0] {
                // The repeat starts at two authored or projected levels.
                // The endpoint is published, then the ramp leaves from 7.
                let points = [(0.0, 1.0), (second, 7.0), (1.0, 4.0), (2.0, end)];
                let file = (second > 0.0).then(|| PwlWaveform::new(points.to_vec()).unwrap());
                for cycle in [1.0, 2.0, 4.0] {
                    let time = delay + 2.0 * cycle;
                    let check = |slope: Value| {
                        if end == 7.0 {
                            assert_eq!(slope, -3.0 / (1.0 - second));
                        } else {
                            assert!(slope.is_nan());
                        }
                    };
                    check(VoltageSources::pwl_time_component::<true>(
                        &points,
                        time,
                        delay,
                        Some(0.0),
                        true,
                        false,
                    ));
                    if let Some(file) = &file {
                        check(file.published_at_repeating::<true>(time, Some(0.0), delay));
                    }
                }
            }
        }
    }

    #[test]
    fn published_pwl_steps_and_seams_use_the_scheduled_clock() {
        let delay = 0.13;
        let period = 0.1;
        let jump = 0.037;
        let points = [(0.0, 0.0), (jump, 0.0), (jump, 1.0), (period, 1.0)];
        for sorted in [false, true] {
            let value = |time| {
                VoltageSources::pwl_time_component::<false>(
                    &points,
                    time,
                    delay,
                    Some(0.0),
                    sorted,
                    false,
                )
            };
            for cycle in [0., 2., 3., 10., 18., 1e9] {
                let step = (jump + delay) + period * cycle;
                let seam = (period + delay) + period * cycle;
                assert_eq!(
                    [step.next_down(), step, step.next_up()].map(value),
                    [0., 1., 1.]
                );
                assert_eq!(
                    [seam.next_down(), seam, seam.next_up()].map(value),
                    [1., 1., 0.]
                );
            }
        }
    }

    /// A table whose times never decrease is looked up by binary search. It
    /// must pick the segment the first-match scan picks, to the bit, for
    /// values and slopes: at and beside every knot, on repeated times, before
    /// and after the table, after a delay and through every repeat.
    #[test]
    fn sorted_pwl_lookup_matches_the_first_match_scan() {
        let tables: [&[(Value, Value)]; 4] = [
            &[(0.0, 0.0), (1.0, 2.0), (2.0, -1.0), (3.5, 4.0)],
            // Vertical steps, one of them three values deep, and a repeated
            // last time.
            &[
                (0.0, 1.0),
                (1.0, 2.0),
                (1.0, 5.0),
                (2.0, 3.0),
                (2.0, -3.0),
                (2.0, 7.0),
                (3.0, 0.5),
                (3.0, 0.5),
            ],
            &[(0.25, 3.0), (0.75, -2.0), (1.5, 1.0), (1.5, 6.0)],
            &[(0.0, 2.0), (1.0e-9, 2.0)],
        ];
        for table in tables {
            assert!(sorted_pwl_times(table));
            let last = table[table.len() - 1].0;
            let mut probes = vec![-1.0, 0.0, 0.5 * last, last, 2.0 * last, 7.3 * last];
            for &(time, _) in table {
                probes.extend([time, time.next_down(), time.next_up()]);
            }
            for pair in table.windows(2) {
                probes.push(0.5 * (pair[0].0 + pair[1].0));
            }
            for delay in [0.0, 0.125] {
                for repeat_from in [None, Some(0.0), Some(table[1].0), Some(last), Some(-1.0)] {
                    for &probe in &probes {
                        let shifted = probe + delay;
                        for time in [shifted, shifted.next_down(), shifted.next_up()] {
                            let case = format!(
                                "{table:?} at {time:e}, delay {delay}, repeat {repeat_from:?}"
                            );
                            assert_eq!(
                                VoltageSources::pwl_time_component::<false>(
                                    table,
                                    time,
                                    delay,
                                    repeat_from,
                                    true,
                                    false
                                )
                                .to_bits(),
                                VoltageSources::pwl_time_component::<false>(
                                    table,
                                    time,
                                    delay,
                                    repeat_from,
                                    false,
                                    false
                                )
                                .to_bits(),
                                "value of {case}"
                            );
                            assert_eq!(
                                VoltageSources::pwl_time_component::<true>(
                                    table,
                                    time,
                                    delay,
                                    repeat_from,
                                    true,
                                    false
                                )
                                .to_bits(),
                                VoltageSources::pwl_time_component::<true>(
                                    table,
                                    time,
                                    delay,
                                    repeat_from,
                                    false,
                                    false
                                )
                                .to_bits(),
                                "slope of {case}"
                            );
                        }
                    }
                }
            }
        }
    }

    /// A source records at build whether its table's times never decrease. A
    /// table with a decreasing time keeps the first-match scan, which gives
    /// ngspice-46's values for `PWL(0 0 2m 1 1m 2 3m 3)`; a sorted one, under
    /// any wrapper, takes the binary search.
    #[test]
    fn a_pwl_source_records_whether_its_times_never_decrease() {
        let pwl = |points: Vec<(Value, Value)>| SourceSpec::Pwl {
            points,
            delay: 0.0,
            repeat_from: None,
        };
        let mut sources = VoltageSources::new();
        for (name, spec) in [
            (
                "v1",
                pwl(vec![(0.0, 0.0), (2e-3, 1.0), (1e-3, 2.0), (3e-3, 3.0)]),
            ),
            (
                "v2",
                SourceSpec::DcTransient {
                    dc_value: 0.0,
                    transient: Box::new(pwl(vec![(0.0, 0.0), (1e-3, 1.0), (1e-3, 2.0)])),
                },
            ),
        ] {
            sources.add_with_ac_and_spec(
                name.to_string(),
                1,
                0,
                1,
                SourceExcitation {
                    dc_value: 0.0,
                    ac_magnitude: 0.0,
                    ac_phase: 0.0,
                    source_spec: Some(spec),
                },
            );
        }
        assert!(!sources.pwl_records[0].sorted);
        assert!(sources.pwl_records[1].sorted);
        for (time, ngspice) in [
            (0.5e-3, 0.25),
            (1e-3, 0.5),
            (1.5e-3, 0.75),
            (2.5e-3, 2.75),
            (3.5e-3, 3.0),
        ] {
            assert_close(sources.transient_value_at(0, time), ngspice);
        }
    }

    #[test]
    fn tied_current_terminals_preserve_every_existing_rhs_entry() {
        for node in [0, 1, 2] {
            for magnitude in [1e20, Value::MAX, -Value::MAX] {
                let mut sources = CurrentSources::new();
                sources.add_with_ac_and_spec(
                    "tied".to_owned(),
                    node,
                    node,
                    SourceExcitation {
                        dc_value: magnitude,
                        ac_magnitude: 0.0,
                        ac_phase: 0.0,
                        source_spec: None,
                    },
                );
                for mode in 0..3 {
                    let mut rhs = [1.0, -2.0];
                    match mode {
                        0 => sources.stamp_all(&mut rhs),
                        1 => sources.stamp_all_scaled(&mut rhs, 0.5),
                        _ => sources.stamp_transient_rhs(&mut rhs, 1e-9),
                    }
                    assert_eq!(
                        rhs,
                        [1.0, -2.0],
                        "node={node}, magnitude={magnitude}, mode={mode}"
                    );
                }
            }
        }
    }

    /// `FS < 0` makes `FC/FM` negative; ngspice's MDI limiter is an
    /// if/else-if chain, so MDI lands on that negative ratio (or on 0 when
    /// below it) and the run keeps going. This used to call `f64::clamp` with
    /// min > max, panicking and aborting the whole run. Both branches are
    /// pinned against ngspice-46 `ngspice_con` output for the same decks.
    #[test]
    fn sffm_negative_signal_frequency_limits_mdi_instead_of_panicking() {
        use std::f64::consts::PI;

        let sffm = |mdi: Value| SourceSpec::Sffm {
            offset: 0.0,
            amplitude: 1.0,
            carrier_freq: 1.0e6,
            modulation_index: mdi,
            signal_freq: -1.0e5,
            delay: 0.0,
            phase_modulation: 0.0,
            phase_carrier: 0.0,
        };
        let ctx = ngspice_transient_context(1.0e-8, 2.0e-6);

        // MDI=5 exceeds FC/FM=-10 and lands on the ratio itself.
        let limited = sffm(5.0);
        for &t in &[0.0, 3.7e-7, 1.234e-6] {
            let expected = if t <= 0.0 {
                0.0
            } else {
                ((2.0 * PI * 1.0e6 * t) + (-10.0) * (2.0 * PI * -1.0e5 * t).sin()).sin()
            };
            assert_close(source_at(&limited, t, ctx), expected);
        }

        // MDI=-25 sits below the ratio, so the MDI<0 floor zeroes it and only
        // the carrier remains.
        let floored = sffm(-25.0);
        let t = 3.7e-7;
        assert_close(source_at(&floored, t, ctx), (2.0 * PI * 1.0e6 * t).sin());
    }
}
