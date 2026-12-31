//! The shooting coordinates of an event orbit, read from and written into
//! live images.
//!
//! An image splits into two parts. `z`, the continuous coordinates the
//! Newton iteration solves for, is the accepted MNA solution (every node
//! voltage and branch current, from which a segment takes the native
//! reactive histories exactly as a run takes them from its starting point),
//! followed by each runtime Verilog-A instance's integrator states (`ddt`
//! charges, `idt` outputs), the states of its `laplace_*` and `zi_*` filters
//! ([`filters`]) and its real-valued retained variables, and by
//! the real state each code model event shooting carries keeps (a logic
//! output's slewing source). `σ`, the combinatorial state the iteration
//! holds fixed, is everything else the image carries; it is compared through
//! a [`DiscreteFingerprint`]: switch states, the integer-valued retained and
//! event-written Verilog-A variables, the sample each `zi_*` takes next, the
//! code models' discrete words (a logic output's level, a flip-flop's state)
//! and the sides of the `cross` detectors.
//!
//! A retained Verilog-A variable whose accepted value is an exact integer is
//! discrete: a level an event block set (an output state, a count, a flag).
//!
//! A code model's angle (a modulator's phase) is kept within one turn, so
//! its end is read in the chart of its start: the start plus the turn's
//! wrapped difference. The map is continuous there, with no jump of a whole
//! turn, and a period that holds whole turns closes.
//!
//! A Verilog-A `idtmod` with a fixed modulus `M` is an angle too. Its
//! integral `y` and its visible value `z` satisfy `y = n·M + z` (Verilog-AMS
//! LRM 4.5.5), and the circuit sees only `z`, so moving the start by a whole
//! modulus changes the chart, not the orbit. The coordinate is `z`. A period
//! starts with the origin the runtime keeps of the translation reset, so the
//! integral reads in the chart of the start, and it ends `z` plus the exact
//! advance, less the whole turns `k` the stabilization fixed: the map has no
//! jump, and the orbit closes where the phase advances `k·M` per period.

use super::EVENT_BASIS_PREFIX;
use crate::engine::SimulationError;
use crate::engine::transient::state_capture::CapturedTransientState;
use crate::{CircuitData, Value};

mod filters;
#[cfg(feature = "veriloga")]
pub(super) use filters::FilterCoordinates;
pub(super) use filters::FilterPeaks;
#[cfg(feature = "veriloga")]
use filters::FilterReading;
pub(super) use filters::sample_landings;
use filters::{InstanceReadings, SampleClock};
#[cfg(feature = "veriloga")]
pub(super) use filters::{ramp_progress, sampled_output};

/// What a coordinate measures, for its tolerances.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CoordinateUnit {
    Volt,
    Ampere,
    /// A Verilog-A state or variable, in the units its module gives it.
    Model,
    /// An angle: a code model's phase in radians, or an `idtmod` phase in
    /// its module's units, held to TOL of its unwrapped integral.
    Angle,
}

impl CoordinateUnit {
    /// The scale a coordinate's finite-difference step is measured against.
    pub(super) fn scale(self, value: Value) -> Value {
        match self {
            Self::Volt => value.abs().max(1.0),
            Self::Ampere => value.abs().max(1.0e-3),
            Self::Model => value.abs().max(1.0e-12),
            // A radian, wherever in the turn the angle stands.
            Self::Angle => 1.0,
        }
    }
}

/// `difference` reduced into `(−modulus/2, modulus/2]`.
fn wrapped(difference: Value, modulus: Value) -> Value {
    let half = 0.5 * modulus;
    let reduced = (difference + half).rem_euclid(modulus) - half;
    if reduced == -half { half } else { reduced }
}

/// Whose state an angle coordinate is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AngleOwner {
    /// A code model, by index among the circuit's code model instances.
    CodeModel(usize),
    /// A runtime Verilog-A instance's `idtmod`, by index among the carried
    /// Verilog-A models. A build without Verilog-A carries none.
    #[cfg_attr(not(feature = "veriloga"), allow(dead_code))]
    VerilogA(usize),
}

/// An angle coordinate: a carried code model's phase or a Verilog-A
/// `idtmod`'s.
#[derive(Clone, Copy, Debug)]
pub(super) struct AngleCoordinate {
    /// Its index in `z`.
    pub(super) index: usize,
    pub(super) owner: AngleOwner,
    /// Its accepted-state slot.
    pub(super) slot: usize,
    /// One turn.
    pub(super) modulus: Value,
    /// Where its turn starts. Only an `idtmod`'s is read; a code model's
    /// angle starts at zero.
    #[cfg_attr(not(feature = "veriloga"), allow(dead_code))]
    pub(super) offset: Value,
    /// The whole turns an `idtmod` advances over a period, as the
    /// stabilization fixed them; zero for a code model's angle, which is
    /// read in the chart of its start instead.
    pub(super) turns: Value,
}

/// An `idtmod` state's wrap.
#[cfg(feature = "veriloga")]
#[derive(Clone, Copy, Debug)]
struct Wrap {
    modulus: Value,
    offset: Value,
    /// The whole moduli its integral advances over a period.
    turns: Value,
}

/// `value` as the runtime stores an `idtmod` that integrated to it from a
/// reset origin: within `[offset, offset + modulus)`.
#[cfg(feature = "veriloga")]
fn within_turn(value: Value, wrap: Wrap) -> Result<Value, SimulationError> {
    rspice_veriloga_runtime::arithmetic::IdtModOrigin::ZERO
        .wrapped_value(value, wrap.modulus, wrap.offset)
        .map_err(|error| SimulationError::Circuit(format!("an idtmod phase: {error}")))
}

/// Why the stabilization cannot fix an `idtmod`'s turns per period.
#[derive(Clone, Debug)]
pub(super) enum TurnsUnsettled {
    /// The last two periods turned different whole numbers of times.
    Changed {
        instance: String,
        earlier: Value,
        last: Value,
    },
    /// The stabilization recorded no phase around one of the instants.
    Unrecorded,
}

/// What an accepted point holds of one crossing detector.
#[derive(Clone, Copy, Debug)]
#[cfg_attr(not(feature = "veriloga"), allow(dead_code))]
pub(super) struct Crossing {
    /// The expression it watches.
    pub(super) value: Value,
    /// The sign of that expression, whichever way it last crossed.
    side: i8,
    /// When the detector last fired and the crossing it last dated, neither
    /// of which a crossing the other way than its own changes.
    fired: [u64; 2],
}

impl Crossing {
    /// Whether the detector fired since the accepted point `earlier` holds.
    /// The model is told nothing of a crossing against its direction, so such
    /// a crossing changes only the side.
    pub(super) fn fired_since(&self, earlier: &Self) -> bool {
        self.fired != earlier.fired
    }
}

/// What an accepted point holds of the discrete state and of the events
/// around it, read without changing the circuit.
#[derive(Clone, Debug)]
pub(super) struct Probe {
    pub(super) time: Value,
    /// On-state of every voltage and then current switch.
    switches: Vec<u64>,
    /// Exact four-state words and real nets from every mixed participant.
    signals: Vec<u64>,
    /// The clock of every `zi_*` filter that runs, in device order.
    clocks: Vec<SampleClock>,
    /// Every runtime Verilog-A instance's retained variables, in device order.
    retained: Vec<Value>,
    /// Every carried code model's discrete words, in instance order.
    words: Vec<u64>,
    /// Every `cross`, `above` and `last_crossing` detector, in device order.
    pub(super) crossings: Vec<Crossing>,
    /// A Verilog-A instance with a `transition` or `slew` ramp in flight, or
    /// a code model with an output change pending or a ramp in flight.
    pub(super) ramping: Option<String>,
    /// Every runtime Verilog-A `idtmod`'s integral since its origin was last
    /// reset: its carried model's index, its slot, and the integral.
    phases: Vec<(usize, usize, Value)>,
    /// The filters of every runtime Verilog-A instance that has any.
    filters: Vec<InstanceReadings>,
}

#[cfg(test)]
impl Probe {
    /// A point with no discrete state and nothing pending.
    pub(super) fn quiet(time: Value) -> Self {
        Self {
            time,
            switches: Vec::new(),
            signals: Vec::new(),
            clocks: Vec::new(),
            retained: Vec::new(),
            words: Vec::new(),
            crossings: Vec::new(),
            ramping: None,
            phases: Vec::new(),
            filters: Vec::new(),
        }
    }
}

/// One carried code model's place in `z`.
#[derive(Clone, Debug)]
struct CodeModelCoordinates {
    /// Index among the circuit's code model instances.
    instance: usize,
    /// Accepted-state slots in `z`, each with the modulus of an angle.
    slots: Vec<(usize, Option<Value>)>,
}

/// One runtime Verilog-A instance's place in `z`.
#[cfg(feature = "veriloga")]
#[derive(Clone, Debug)]
struct ModelCoordinates {
    /// Index among the circuit's runtime Verilog-A devices.
    device: usize,
    /// Integrator state slots in `z`, each with an `idtmod`'s wrap.
    states: Vec<(usize, Option<Wrap>)>,
    /// `laplace_*` and then `zi_*` filters whose states are in `z`.
    filters: Vec<FilterCoordinates>,
    /// Real-valued retained variable slots in `z`.
    reals: Vec<usize>,
}

/// What one runtime Verilog-A instance holds of `z`, in its order there.
#[cfg(feature = "veriloga")]
pub(super) struct InstanceCoordinates<'a> {
    /// Index among the circuit's runtime Verilog-A devices.
    pub(super) device: usize,
    /// Integrator state slots.
    pub(super) integrators: Vec<usize>,
    pub(super) filters: &'a [FilterCoordinates],
    /// Slots of the real variables it keeps.
    pub(super) reals: &'a [usize],
}

/// The coordinate layout of one orbit, fixed at its boundary image.
#[derive(Clone, Debug)]
pub(super) struct ShootingBasis {
    unknowns: usize,
    /// Physical voltage floors by matrix row and their corresponding
    /// perturbation scales. Usually empty.
    potential_limits: std::collections::BTreeMap<usize, (Option<Value>, Value)>,
    #[cfg(feature = "veriloga")]
    models: Vec<ModelCoordinates>,
    /// The carried code models, which close `z` and follow the discrete
    /// retained variables in the fingerprint.
    code_models: Vec<CodeModelCoordinates>,
    names: Vec<String>,
    units: Vec<CoordinateUnit>,
    /// How many switches lead the discrete fingerprint.
    switches: usize,
    signals: usize,
    /// How many samples each running `zi_*` filter takes over a period, once
    /// [`Self::fix_clocks`] has told.
    clocks: Vec<u64>,
    /// Indices into [`Probe::retained`] of the discrete retained variables.
    discrete_retained: Vec<usize>,
    /// How many code model words follow them.
    words: usize,
    discrete_names: Vec<String>,
}

/// The discrete state of an accepted point, as comparable values named by
/// [`ShootingBasis::discrete_name`].
#[derive(Clone, Debug, PartialEq)]
pub(super) struct DiscreteFingerprint {
    pub(super) values: Vec<u64>,
}

impl DiscreteFingerprint {
    /// The first discrete quantity two fingerprints disagree on.
    pub(super) fn first_difference(&self, other: &Self) -> Option<usize> {
        self.values
            .iter()
            .zip(&other.values)
            .position(|(left, right)| left != right)
            .or_else(|| (self.values.len() != other.values.len()).then_some(0))
    }
}

/// Read the discrete state and the event context of `circuit` at `time`.
pub(super) fn probe(time: Value, circuit: &CircuitData) -> Result<Probe, SimulationError> {
    let mut switches = Vec::with_capacity(circuit.vswitches.len() + circuit.iswitches.len());
    for switch in &circuit.vswitches {
        switches.push(switch.state() as u64);
    }
    for switch in &circuit.iswitches {
        switches.push(switch.state() as u64);
    }
    let mut probe = Probe {
        time,
        switches,
        signals: Vec::new(),
        clocks: Vec::new(),
        retained: Vec::new(),
        words: Vec::new(),
        crossings: Vec::new(),
        ramping: None,
        phases: Vec::new(),
        filters: Vec::new(),
    };
    probe_models(time, circuit, &mut probe)?;
    for instance in &circuit.xspice_instances {
        if let Some(state) = instance.event_state() {
            probe
                .words
                .extend(state.words.iter().map(|&(_, word)| word));
            if state.busy && probe.ramping.is_none() {
                probe.ramping = Some(instance.name.to_string());
            }
        }
    }
    Ok(probe)
}

#[cfg(feature = "veriloga")]
pub(super) fn models(
    circuit: &CircuitData,
) -> impl Iterator<Item = &crate::device::veriloga::VerilogADevice> {
    circuit.veriloga_devices().iter().chain(
        circuit
            .mixed_signal_hosts
            .iter()
            .map(|host| host.analog_device()),
    )
}

#[cfg(feature = "veriloga")]
fn checkpoints(
    circuit: &CircuitData,
) -> Result<Vec<crate::device::veriloga::VerilogADeviceCheckpoint>, SimulationError> {
    let mut states = circuit
        .runtime_veriloga_checkpoint_states()
        .map_err(SimulationError::Circuit)?;
    for host in &circuit.mixed_signal_hosts {
        states.push(
            host.analog_device()
                .checkpoint_state()
                .map_err(|error| SimulationError::Circuit(error.to_string()))?,
        );
    }
    Ok(states)
}

#[cfg(feature = "veriloga")]
fn probe_models(
    time: Value,
    circuit: &CircuitData,
    probe: &mut Probe,
) -> Result<(), SimulationError> {
    if circuit.veriloga_devices().is_empty() && !circuit.has_mixed_signal_hosts() {
        return Ok(());
    }
    for host in &circuit.mixed_signal_hosts {
        host.periodic_signal_words(|_, word| probe.signals.push(word));
    }
    let states = checkpoints(circuit)?;
    for (device, (checkpoint, live)) in states.into_iter().zip(models(circuit)).enumerate() {
        let accepted = checkpoint.accepted;
        for &(slot, _) in &accepted.idtmod_origins {
            if let Some(integral) = live.idtmod_unwrapped(slot, 0.0) {
                probe.phases.push((device, slot, integral));
            }
        }
        for slot in retained_slots(live) {
            probe
                .retained
                .push(accepted.variables.get(slot).copied().unwrap_or(Value::NAN));
        }
        for detector in &accepted.cross_detectors {
            probe.crossings.push(Crossing {
                value: detector.value,
                side: detector.side,
                fired: [
                    detector.last_event_time.to_bits(),
                    detector.last_crossing_time.to_bits(),
                ],
            });
        }
        let ramping = accepted.transition_filters.iter().any(|filter| {
            filter
                .active
                .as_ref()
                .is_some_and(|segment| segment.end_time > time)
                || !filter.pending.is_empty()
        }) || accepted
            .slew_filters
            .iter()
            .any(|filter| filter.is_rate_limited());
        if ramping && probe.ramping.is_none() {
            probe.ramping = Some(live.name.to_string());
        }
        probe.clocks.extend(
            accepted
                .zi_filters
                .iter()
                .filter(|kept| kept.transient_active)
                .map(|kept| SampleClock {
                    next: kept.next_sample_index,
                    ramping: filters::ramping(kept, time),
                }),
        );
        if !accepted.laplace_filters.is_empty() || !accepted.zi_filters.is_empty() {
            let sampled = accepted.zi_filters.iter();
            probe.filters.push(InstanceReadings {
                device,
                sampled: sampled.map(filters::sampled_reading).collect(),
                laplace: accepted
                    .laplace_filters
                    .into_iter()
                    .map(|filter| FilterReading {
                        state: filter.state,
                        rate: filter.derivative,
                        visible: 0.0,
                    })
                    .collect(),
            });
        }
    }
    Ok(())
}

#[cfg(not(feature = "veriloga"))]
fn probe_models(
    _time: Value,
    _circuit: &CircuitData,
    _probe: &mut Probe,
) -> Result<(), SimulationError> {
    Ok(())
}

/// The variable slots of a Verilog-A instance that keep their value from the
/// last accepted point, in slot order: the inputs some path reads before
/// assigning them, and the variables an event block or `@(initial_step)`
/// writes (a toggle an event flips is accepted state even where no path
/// reads it first).
#[cfg(feature = "veriloga")]
pub(super) fn retained_slots(device: &crate::device::veriloga::VerilogADevice) -> Vec<usize> {
    let retained = device.retained_variables();
    device
        .variables()
        .enumerate()
        .filter(|(slot, (name, _))| {
            let base = name.split_once('[').map_or(*name, |(base, _)| base);
            retained.contains(&base) || device.discrete_state_value(*slot).is_some()
        })
        .map(|(slot, _)| slot)
        .collect()
}

impl Probe {
    /// Whether the output of a `zi_*` filter jumped since `earlier`.
    pub(super) fn jumped_since(&self, earlier: &Self) -> bool {
        self.clocks
            .iter()
            .zip(&earlier.clocks)
            .any(|(now, before)| now.next != before.next && !now.ramping)
    }
}

impl ShootingBasis {
    /// Lay out the coordinates of `image`.
    pub(super) fn of(
        image: &CapturedTransientState,
        (voltage_abstol, current_abstol): (Value, Value),
    ) -> Result<Self, SimulationError> {
        let circuit = &image.circuit;
        let unknowns = image.solution.len();
        let num_nodes = circuit.num_nodes();
        let node_names = circuit.node_names_sorted();
        let branch_names = circuit.branch_names_sorted();
        let mut names = Vec::with_capacity(unknowns);
        let mut units = Vec::with_capacity(unknowns);
        for index in 0..unknowns {
            if index < num_nodes {
                let node = node_names
                    .get(index)
                    .cloned()
                    .unwrap_or_else(|| format!("node {}", index + 1));
                names.push(format!("{EVENT_BASIS_PREFIX}V({node})"));
                units.push(CoordinateUnit::Volt);
            } else {
                let branch = index - num_nodes;
                let name = branch_names
                    .get(branch)
                    .cloned()
                    .unwrap_or_else(|| format!("branch {}", branch + 1));
                names.push(format!("{EVENT_BASIS_PREFIX}I({name})"));
                units.push(CoordinateUnit::Ampere);
            }
        }
        let discrete_names = circuit
            .vswitches
            .iter()
            .map(|switch| format!("switch {}", switch.name))
            .chain(
                circuit
                    .iswitches
                    .iter()
                    .map(|switch| format!("switch {}", switch.name)),
            )
            .collect();
        let mut basis = Self {
            unknowns,
            potential_limits: circuit
                .nature_tolerances
                .iter()
                .map(|(&node, row)| {
                    // A fixed one-volt scale can jump outside the device's
                    // domain. For a sensitive KCL row use the host voltage
                    // resolution as the minimum probe scale. This changes
                    // the difference step, never the voltage acceptance bound.
                    let potential = row.limits.potential;
                    let mut scale = potential
                        .map_or(1.0, |limit| limit / voltage_abstol.max(Value::MIN_POSITIVE));
                    if row.limits.flow.is_some_and(|limit| limit < current_abstol) {
                        scale = scale.min(voltage_abstol);
                    }
                    (node - 1, (potential, scale.clamp(Value::EPSILON, 1.0)))
                })
                .collect(),
            #[cfg(feature = "veriloga")]
            models: Vec::new(),
            code_models: Vec::new(),
            names,
            units,
            switches: circuit.vswitches.len() + circuit.iswitches.len(),
            signals: 0,
            clocks: Vec::new(),
            discrete_retained: Vec::new(),
            words: 0,
            discrete_names,
        };
        basis.lay_out_models(circuit, image.time)?;
        basis.lay_out_code_models(circuit);
        Ok(basis)
    }

    /// The carried code models' real coordinates, which close `z`, and their
    /// words, which follow the discrete retained variables.
    fn lay_out_code_models(&mut self, circuit: &CircuitData) {
        let mut names = Vec::new();
        for (index, instance) in circuit.xspice_instances.iter().enumerate() {
            let Some(state) = instance.event_state() else {
                continue;
            };
            names.extend(
                state
                    .words
                    .iter()
                    .map(|(word, _)| format!("{}: {word}", instance.name)),
            );
            let mut slots = Vec::with_capacity(state.reals.len());
            for (real, slot, modulus) in state.reals {
                slots.push((slot, modulus));
                self.names
                    .push(format!("{EVENT_BASIS_PREFIX}{}: {real}", instance.name));
                self.units.push(if modulus.is_some() {
                    CoordinateUnit::Angle
                } else {
                    CoordinateUnit::Volt
                });
            }
            self.code_models.push(CodeModelCoordinates {
                instance: index,
                slots,
            });
        }
        let at = self.crossing_offset();
        self.words = names.len();
        self.discrete_names.splice(at..at, names);
    }

    /// What each runtime Verilog-A instance holds of `z`, in the order they
    /// follow the circuit's unknowns there.
    #[cfg(feature = "veriloga")]
    pub(super) fn instance_coordinates(&self) -> impl Iterator<Item = InstanceCoordinates<'_>> {
        self.models.iter().map(|model| InstanceCoordinates {
            device: model.device,
            integrators: model.states.iter().map(|&(slot, _)| slot).collect(),
            filters: &model.filters,
            reals: &model.reals,
        })
    }

    /// The most each carried filter of `circuit` amplifies the angular
    /// `frequencies`, in `z` order; zero where it has no gain at any.
    #[cfg(feature = "veriloga")]
    pub(super) fn filter_gains(&self, circuit: &CircuitData, frequencies: &[Value]) -> Vec<Value> {
        let live: Vec<_> = models(circuit).collect();
        self.models
            .iter()
            .flat_map(|model| {
                model
                    .filters
                    .iter()
                    .map(|filter| (model.device, filter.site()))
            })
            .map(|(device, site)| {
                let live = live.get(device);
                let transfer = |frequency: Value| {
                    if site.kind == rspice_veriloga::vm::PeriodicOperatorKind::Sampled {
                        let filter = live?.zi_filter(site.slot)?;
                        filter
                            .frequency_response_rectangular(frequency / std::f64::consts::TAU)
                            .ok()
                    } else {
                        live?.laplace_filter(site.slot)?.transfer_at(frequency).ok()
                    }
                };
                frequencies
                    .iter()
                    .filter_map(|&frequency| transfer(frequency))
                    .map(|(re, im)| re.hypot(im))
                    .filter(|gain| gain.is_finite())
                    .fold(0.0, Value::max)
            })
            .collect()
    }

    #[cfg(not(feature = "veriloga"))]
    pub(super) fn filter_gains(
        &self,
        _circuit: &CircuitData,
        _frequencies: &[Value],
    ) -> Vec<Value> {
        Vec::new()
    }

    /// How many coordinates the runtime Verilog-A instances hold.
    pub(super) fn instance_slots(&self) -> usize {
        self.dimension() - self.unknowns - self.code_model_reals()
    }

    /// Each carried code model coordinate's instance and accepted-state
    /// slot, in the order they close `z`.
    pub(super) fn code_model_slots(&self) -> Vec<(usize, usize)> {
        self.code_models
            .iter()
            .flat_map(|model| model.slots.iter().map(|&(slot, _)| (model.instance, slot)))
            .collect()
    }

    /// The angle coordinates, in `z` order: the Verilog-A `idtmod` phases,
    /// then the carried code models' angles.
    pub(super) fn angles(&self) -> Vec<AngleCoordinate> {
        let mut angles = self.idtmod_angles();
        let first = self.dimension() - self.code_model_reals();
        angles.extend(
            self.code_models
                .iter()
                .flat_map(|model| {
                    model
                        .slots
                        .iter()
                        .map(move |&(slot, modulus)| (model.instance, slot, modulus))
                })
                .enumerate()
                .filter_map(|(offset, (instance, slot, modulus))| {
                    Some(AngleCoordinate {
                        index: first + offset,
                        owner: AngleOwner::CodeModel(instance),
                        slot,
                        modulus: modulus?,
                        offset: 0.0,
                        turns: 0.0,
                    })
                }),
        );
        angles
    }

    /// The Verilog-A `idtmod` phases among the coordinates, in `z` order.
    #[cfg(feature = "veriloga")]
    fn idtmod_angles(&self) -> Vec<AngleCoordinate> {
        let mut angles = Vec::new();
        let mut index = self.unknowns;
        for model in &self.models {
            for &(slot, wrap) in &model.states {
                if let Some(wrap) = wrap {
                    angles.push(AngleCoordinate {
                        index,
                        owner: AngleOwner::VerilogA(model.device),
                        slot,
                        modulus: wrap.modulus,
                        offset: wrap.offset,
                        turns: wrap.turns,
                    });
                }
                index += 1;
            }
            let filtered = model.filters.iter().map(|filter| filter.weights.len());
            index += filtered.sum::<usize>() + model.reals.len();
        }
        angles
    }

    #[cfg(not(feature = "veriloga"))]
    fn idtmod_angles(&self) -> Vec<AngleCoordinate> {
        Vec::new()
    }

    /// `end`, coordinates read at a period's end in `circuit`, with each
    /// angle read in the chart of `start`, where the period began. A code
    /// model's angle is the start plus the wrapped difference. An `idtmod`
    /// is the start plus the exact advance of its integral over the period,
    /// less the whole turns the stabilization fixed.
    pub(super) fn chart(
        &self,
        end: &mut [Value],
        start: &[Value],
        circuit: &CircuitData,
    ) -> Result<(), SimulationError> {
        for angle in self.angles() {
            let (Some(end), Some(&start)) = (end.get_mut(angle.index), start.get(angle.index))
            else {
                continue;
            };
            *end = match angle.owner {
                AngleOwner::CodeModel(_) => start + wrapped(*end - start, angle.modulus),
                AngleOwner::VerilogA(_) => {
                    start + self.idtmod_advance(&angle, start, circuit)?
                        - angle.turns * angle.modulus
                }
            };
        }
        Ok(())
    }

    /// How far the `idtmod` `angle` advanced in `circuit` from where a period
    /// that started at the coordinate `start` wrote it.
    #[cfg(feature = "veriloga")]
    fn idtmod_advance(
        &self,
        angle: &AngleCoordinate,
        start: Value,
        circuit: &CircuitData,
    ) -> Result<Value, SimulationError> {
        let written = within_turn(
            start,
            Wrap {
                modulus: angle.modulus,
                offset: angle.offset,
                turns: angle.turns,
            },
        )?;
        self.idtmod_integral(angle, circuit, written)
    }

    #[cfg(not(feature = "veriloga"))]
    fn idtmod_advance(
        &self,
        _angle: &AngleCoordinate,
        _start: Value,
        _circuit: &CircuitData,
    ) -> Result<Value, SimulationError> {
        Err(SimulationError::Circuit(
            "an idtmod phase needs Verilog-A".to_string(),
        ))
    }

    /// The `idtmod` `angle`'s integral in `circuit` since the period's start
    /// reset its origin, less `from`.
    #[cfg(feature = "veriloga")]
    pub(super) fn idtmod_integral(
        &self,
        angle: &AngleCoordinate,
        circuit: &CircuitData,
        from: Value,
    ) -> Result<Value, SimulationError> {
        let AngleOwner::VerilogA(device) = angle.owner else {
            return Err(SimulationError::Circuit(
                "a code model's angle is not an idtmod".to_string(),
            ));
        };
        models(circuit)
            .nth(device)
            .and_then(|live| live.idtmod_unwrapped(angle.slot, from))
            .ok_or_else(|| SimulationError::Circuit("an idtmod phase left the orbit".to_string()))
    }

    #[cfg(not(feature = "veriloga"))]
    pub(super) fn idtmod_integral(
        &self,
        _angle: &AngleCoordinate,
        _circuit: &CircuitData,
        _from: Value,
    ) -> Result<Value, SimulationError> {
        Err(SimulationError::Circuit(
            "an idtmod phase needs Verilog-A".to_string(),
        ))
    }

    /// What a refusal calls the owner of `angle` in `circuit`: "MODULATOR
    /// 'A1'" or "idtmod in 'X1'".
    pub(super) fn angle_subject(&self, angle: &AngleCoordinate, circuit: &CircuitData) -> String {
        match angle.owner {
            AngleOwner::CodeModel(instance) => circuit.xspice_instances.get(instance).map_or_else(
                || "A code model".to_string(),
                |instance| format!("{} '{}'", instance.model_name(), instance.name),
            ),
            AngleOwner::VerilogA(device) => {
                format!("idtmod in '{}'", self.model_name(circuit, device))
            }
        }
    }

    #[cfg(feature = "veriloga")]
    fn model_name(&self, circuit: &CircuitData, device: usize) -> String {
        models(circuit)
            .nth(device)
            .map_or_else(|| "?".to_string(), |live| live.name.to_string())
    }

    #[cfg(not(feature = "veriloga"))]
    fn model_name(&self, _circuit: &CircuitData, _device: usize) -> String {
        "?".to_string()
    }

    /// Fix each `idtmod` phase's whole turns per period from the
    /// stabilization's `probes`: over each of its last two periods, the one
    /// that ends at `boundary` and the one after it, the count is the
    /// integral's advance over `M`, and it is taken when the two agree, as
    /// whole numbers or within the transient's own test of the integral,
    /// `tolerance` (TOL and ABSTOL).
    pub(super) fn count_turns(
        &mut self,
        probes: &[Probe],
        boundary: Value,
        period: Value,
        tolerance: (Value, Value),
        circuit: &CircuitData,
    ) -> Result<(), TurnsUnsettled> {
        let angles = self.idtmod_angles();
        let mut counted = Vec::with_capacity(angles.len());
        for angle in &angles {
            let AngleOwner::VerilogA(device) = angle.owner else {
                continue;
            };
            // The integral at each accepted instant, the later of two
            // readings at one instant kept.
            let mut readings: Vec<(Value, Value)> = Vec::new();
            for probe in probes {
                let Some(&(_, _, integral)) = probe
                    .phases
                    .iter()
                    .find(|&&(owner, slot, _)| owner == device && slot == angle.slot)
                else {
                    continue;
                };
                match readings.last_mut() {
                    Some(last) if probe.time <= last.0 => *last = (probe.time, integral),
                    _ => readings.push((probe.time, integral)),
                }
            }
            let at = |time: Value| -> Option<Value> {
                let after = readings.partition_point(|&(instant, _)| instant < time);
                let &(t1, y1) = readings.get(after)?;
                if t1 == time {
                    return Some(y1);
                }
                let &(t0, y0) = readings.get(after.checked_sub(1)?)?;
                Some(y0 + (y1 - y0) * (time - t0) / (t1 - t0))
            };
            let (Some(first), Some(middle), Some(last)) =
                (at(boundary - period), at(boundary), at(boundary + period))
            else {
                return Err(TurnsUnsettled::Unrecorded);
            };
            let earlier = (middle - first) / angle.modulus;
            let latest = (last - middle) / angle.modulus;
            let (reltol, abstol) = tolerance;
            let test = reltol * (earlier.abs().max(latest.abs()) + 1.0) + abstol / angle.modulus;
            if earlier.round() != latest.round() && (earlier - latest).abs() > test {
                return Err(TurnsUnsettled::Changed {
                    instance: self.model_name(circuit, device),
                    earlier: earlier.round(),
                    last: latest.round(),
                });
            }
            counted.push((device, angle.slot, latest.round()));
        }
        #[cfg(feature = "veriloga")]
        for model in &mut self.models {
            for (slot, wrap) in &mut model.states {
                if let Some(wrap) = wrap
                    && let Some(&(_, _, turns)) = counted
                        .iter()
                        .find(|&&(device, counted, _)| device == model.device && counted == *slot)
                {
                    wrap.turns = turns;
                }
            }
        }
        Ok(())
    }

    /// How many coordinates the carried code models hold.
    fn code_model_reals(&self) -> usize {
        self.code_models.iter().map(|model| model.slots.len()).sum()
    }

    /// Give each running `zi_*` filter of `circuit` the number of samples it
    /// takes over `period`, which its clock repeats after.
    pub(super) fn fix_clocks(&mut self, circuit: &CircuitData, period: Value) {
        #[cfg(feature = "veriloga")]
        {
            let clocks: Vec<u64> = models(circuit)
                .filter_map(|live| live.checkpoint_state().ok())
                .flat_map(|state| state.accepted.zi_filters)
                .filter(|kept| kept.transient_active)
                .map(|kept| (period / kept.period).round() as u64)
                .collect();
            for (clock, samples) in self.clocks.iter_mut().zip(clocks) {
                *clock = samples.max(1);
            }
        }
        #[cfg(not(feature = "veriloga"))]
        let _ = (circuit, period);
    }

    #[cfg(feature = "veriloga")]
    fn lay_out_models(
        &mut self,
        circuit: &CircuitData,
        time: Value,
    ) -> Result<(), SimulationError> {
        if circuit.veriloga_devices().is_empty() && !circuit.has_mixed_signal_hosts() {
            return Ok(());
        }
        for host in &circuit.mixed_signal_hosts {
            host.periodic_signal_words(|name, _| {
                self.discrete_names
                    .push(format!("{}.{}", host.instance_name(), name));
                self.signals += 1;
            });
        }
        let states = checkpoints(circuit)?;
        let mut flat = 0;
        let mut cross_names = Vec::new();
        for (device, (checkpoint, live)) in states.iter().zip(models(circuit)).enumerate() {
            let instance = live.name.to_string();
            let accepted = &checkpoint.accepted;
            let mut coordinates = ModelCoordinates {
                device,
                states: Vec::new(),
                filters: Vec::new(),
                reals: Vec::new(),
            };
            let wraps = if accepted.idtmod_origins.is_empty() {
                Vec::new()
            } else {
                live.idtmod_wraps()
            };
            for (slot, initialized) in accepted.state_initialized.iter().enumerate() {
                if *initialized {
                    // An idtmod whose modulus is not fixed is refused before
                    // the orbit is laid out.
                    let wrap = wraps
                        .iter()
                        .find(|(wrapped, _)| *wrapped == slot)
                        .and_then(|(_, wrap)| *wrap)
                        .filter(|&(modulus, _)| modulus > 0.0)
                        .map(|(modulus, offset)| Wrap {
                            modulus,
                            offset,
                            turns: 0.0,
                        });
                    coordinates.states.push((slot, wrap));
                    self.names
                        .push(format!("{EVENT_BASIS_PREFIX}{instance}: state {slot}"));
                    self.units.push(if wrap.is_some() {
                        CoordinateUnit::Angle
                    } else {
                        CoordinateUnit::Model
                    });
                }
            }
            for slot in 0..accepted.laplace_filters.len() {
                let Some(filter) = live.laplace_filter(slot) else {
                    continue;
                };
                let written = live
                    .analog_operator_origin("laplace", slot)
                    .map_or("laplace_*", |origin| origin.operator.as_str());
                let name = format!("{instance}: {written} filter {}", slot + 1);
                let Some(filter) = FilterCoordinates::of(slot, name.clone(), filter)? else {
                    continue;
                };
                self.name_filter(&name, &filter);
                coordinates.filters.push(filter);
            }
            for (slot, kept) in accepted.zi_filters.iter().enumerate() {
                if !kept.transient_active {
                    continue;
                }
                let written = live
                    .analog_operator_origin("zi", slot)
                    .map_or("zi_*", |origin| origin.operator.as_str());
                let name = format!("{instance}: {written} filter {}", slot + 1);
                let filter = FilterCoordinates::sampled(slot, name.clone(), kept, time);
                self.name_filter(&name, &filter);
                coordinates.filters.push(filter);
                // Its clock stands before the discrete variables.
                let at = self.switches + self.signals + self.clocks.len();
                self.discrete_names
                    .insert(at, format!("the clock of {name}"));
                self.clocks.push(u64::MAX);
            }
            let variable_names: Vec<&str> = live.variables().map(|(name, _)| name).collect();
            for slot in retained_slots(live) {
                let name = variable_names.get(slot).copied().unwrap_or("?");
                let value = accepted.variables.get(slot).copied().unwrap_or(Value::NAN);
                if value.is_finite() && value.fract() == 0.0 && value.abs() < 9.007e15 {
                    self.discrete_retained.push(flat);
                    self.discrete_names.push(format!("{instance}.{name}"));
                } else {
                    coordinates.reals.push(slot);
                    self.names
                        .push(format!("{EVENT_BASIS_PREFIX}{instance}.{name}"));
                    self.units.push(CoordinateUnit::Model);
                }
                flat += 1;
            }
            for index in 0..accepted.cross_detectors.len() {
                cross_names.push(format!("{instance}: cross detector {index}"));
            }
            self.models.push(coordinates);
        }
        self.discrete_names.extend(cross_names);
        Ok(())
    }

    #[cfg(not(feature = "veriloga"))]
    fn lay_out_models(
        &mut self,
        _circuit: &CircuitData,
        _time: Value,
    ) -> Result<(), SimulationError> {
        Ok(())
    }

    /// Name the coordinates of `filter`, which is called `name`.
    #[cfg(feature = "veriloga")]
    fn name_filter(&mut self, name: &str, filter: &FilterCoordinates) {
        for state in 0..filter.weights.len() {
            let state = filter.state_name(state);
            self.names
                .push(format!("{EVENT_BASIS_PREFIX}{name}, {state}"));
            self.units.push(CoordinateUnit::Model);
        }
    }

    /// How many coordinates `z` has.
    pub(super) fn dimension(&self) -> usize {
        self.names.len()
    }

    pub(super) fn name(&self, index: usize) -> &str {
        self.names
            .get(index)
            .map_or("?", |name| name.trim_start_matches(EVENT_BASIS_PREFIX))
    }

    /// Every coordinate's retained name, prefixed so a retained operating
    /// point names the engine whose coordinates they are.
    pub(super) fn names(&self) -> &[String] {
        &self.names
    }

    pub(super) fn unit(&self, index: usize) -> CoordinateUnit {
        self.units
            .get(index)
            .copied()
            .unwrap_or(CoordinateUnit::Model)
    }

    pub(super) fn discrete_name(&self, index: usize) -> &str {
        self.discrete_names.get(index).map_or("?", String::as_str)
    }

    /// Whether a discrete quantity changes with the analog state: a switch, a
    /// code model's word or a crossing detector. A retained variable an event
    /// block writes follows the event that wrote it. A code model's words
    /// change where its inputs cross a threshold, a delay after that, or
    /// where its output's ramp ends, every one of which moves with the state.
    pub(super) fn is_state_dependent(&self, quantity: usize) -> bool {
        let offset = self.crossing_offset();
        quantity < self.switches || quantity >= offset - self.words
    }

    /// Whether a `zi_*` filter runs in the circuit.
    pub(super) fn samples(&self) -> bool {
        !self.clocks.is_empty()
    }

    /// Where the crossing detectors start in the fingerprint.
    pub(super) fn crossing_offset(&self) -> usize {
        self.switches + self.signals + self.clocks.len() + self.discrete_retained.len() + self.words
    }

    /// The discrete state a probe read.
    pub(super) fn fingerprint(&self, probe: &Probe) -> DiscreteFingerprint {
        let mut values = Vec::with_capacity(self.discrete_names.len());
        values.extend_from_slice(&probe.switches);
        values.extend_from_slice(&probe.signals);
        // A sample, and the end of the ramp that follows it, are each a change.
        values.extend(
            probe
                .clocks
                .iter()
                .zip(&self.clocks)
                .map(|(clock, &samples)| {
                    (clock.next % samples)
                        .wrapping_mul(2)
                        .wrapping_add(u64::from(clock.ramping))
                }),
        );
        values.extend(self.discrete_retained.iter().map(|&index| {
            probe
                .retained
                .get(index)
                .copied()
                .unwrap_or(Value::NAN)
                .to_bits()
        }));
        values.extend_from_slice(&probe.words);
        values.extend(
            probe
                .crossings
                .iter()
                .map(|crossing| u64::from(crossing.side as u8)),
        );
        DiscreteFingerprint { values }
    }

    /// The coordinates `z` of `image`.
    pub(super) fn read(
        &self,
        image: &CapturedTransientState,
    ) -> Result<Vec<Value>, SimulationError> {
        if image.solution.len() != self.unknowns {
            return Err(SimulationError::Circuit(format!(
                "a shooting image holds {} unknowns where its orbit has {}",
                image.solution.len(),
                self.unknowns
            )));
        }
        let mut z = Vec::with_capacity(self.dimension());
        z.extend_from_slice(&image.solution);
        self.read_models(&image.circuit, &mut z)?;
        for model in &self.code_models {
            let instance = image
                .circuit
                .xspice_instances
                .get(model.instance)
                .ok_or_else(|| {
                    SimulationError::Circuit("a code model left the orbit".to_string())
                })?;
            z.extend(
                model
                    .slots
                    .iter()
                    .map(|&(slot, _)| instance.accepted_state(slot)),
            );
        }
        if z.len() != self.dimension() {
            return Err(SimulationError::Circuit(
                "a shooting image's model state changed shape over the period".to_string(),
            ));
        }
        Ok(z)
    }

    #[cfg(feature = "veriloga")]
    fn read_models(
        &self,
        circuit: &CircuitData,
        z: &mut Vec<Value>,
    ) -> Result<(), SimulationError> {
        if self.models.is_empty() {
            return Ok(());
        }
        let states = checkpoints(circuit)?;
        for model in &self.models {
            let accepted = &states
                .get(model.device)
                .ok_or_else(|| {
                    SimulationError::Circuit("a Verilog-A instance left the orbit".to_string())
                })?
                .accepted;
            for &(slot, _) in &model.states {
                z.push(accepted.state_values_prev.get(slot).copied().unwrap_or(0.0));
            }
            for filter in &model.filters {
                let sampled;
                let kept = match filter.site().kind {
                    rspice_veriloga::vm::PeriodicOperatorKind::Sampled => {
                        let kept = accepted.zi_filters.get(filter.slot);
                        sampled = kept.map_or_else(Vec::new, filters::kept_samples);
                        &sampled
                    }
                    _ => accepted
                        .laplace_filters
                        .get(filter.slot)
                        .map_or(&[][..], |kept| kept.state.as_slice()),
                };
                z.extend(
                    filter
                        .weights
                        .iter()
                        .zip(kept)
                        .map(|(weight, x)| weight * x),
                );
            }
            for &slot in &model.reals {
                z.push(accepted.variables.get(slot).copied().unwrap_or(0.0));
            }
        }
        Ok(())
    }

    #[cfg(not(feature = "veriloga"))]
    fn read_models(
        &self,
        _circuit: &CircuitData,
        _z: &mut Vec<Value>,
    ) -> Result<(), SimulationError> {
        Ok(())
    }

    /// `image` with its coordinates replaced by `z`; its discrete state is
    /// kept.
    pub(super) fn write(
        &self,
        image: &CapturedTransientState,
        z: &[Value],
    ) -> Result<CapturedTransientState, SimulationError> {
        if z.len() != self.dimension() || z.iter().any(|value| !value.is_finite()) {
            return Err(SimulationError::Circuit(
                "a shooting iterate is not a finite point of its orbit's coordinates".to_string(),
            ));
        }
        let mut written = image.clone();
        written.solution.copy_from_slice(&z[..self.unknowns]);
        let reals = self.dimension() - self.code_model_reals();
        self.write_models(&mut written.circuit, &z[self.unknowns..reals])?;
        let mut cursor = reals;
        for model in &self.code_models {
            let instance = written
                .circuit
                .xspice_instances
                .get_mut(model.instance)
                .ok_or_else(|| SimulationError::Circuit("a code model left the orbit".to_string()))?
                .make_mut();
            for &(slot, modulus) in &model.slots {
                // An angle is stored within its turn, as the model keeps it.
                let value = modulus.map_or(z[cursor], |modulus| z[cursor].rem_euclid(modulus));
                instance.set_accepted_state(slot, value);
                cursor += 1;
            }
            instance.restart_event_inputs(&written.solution);
        }
        Ok(written)
    }

    #[cfg(feature = "veriloga")]
    fn write_models(&self, circuit: &mut CircuitData, z: &[Value]) -> Result<(), SimulationError> {
        if self.models.is_empty() {
            return Ok(());
        }
        let mut states = checkpoints(circuit)?;
        let mut cursor = 0;
        for model in &self.models {
            let accepted = &mut states
                .get_mut(model.device)
                .ok_or_else(|| {
                    SimulationError::Circuit("a Verilog-A instance left the orbit".to_string())
                })?
                .accepted;
            for &(slot, wrap) in &model.states {
                // An idtmod starts the period within its turn, as the runtime
                // keeps it, with its origin reset so that the period reads its
                // integral in the chart of the start.
                let written = match wrap {
                    Some(wrap) => within_turn(z[cursor], wrap)?,
                    None => z[cursor],
                };
                // The value before the start is the start's own, as every
                // other charge's is. A first step at order two reads it, and
                // the image's would pull each period back toward the image.
                for history in [
                    &mut accepted.state_values_prev,
                    &mut accepted.state_values_older,
                ] {
                    if let Some(value) = history.get_mut(slot) {
                        *value = written;
                    }
                }
                if let Some((_, origin)) = accepted
                    .idtmod_origins
                    .iter_mut()
                    .find(|(wrapped, _)| *wrapped == slot)
                {
                    *origin = rspice_veriloga_runtime::arithmetic::IdtModOrigin::ZERO.checkpoint();
                }
                cursor += 1;
            }
            for filter in &model.filters {
                let coordinates = &z[cursor..cursor + filter.weights.len()];
                cursor += coordinates.len();
                if filter.site().kind == rspice_veriloga::vm::PeriodicOperatorKind::Sampled {
                    if let Some(kept) = accepted.zi_filters.get_mut(filter.slot) {
                        filters::write_samples(kept, coordinates);
                    }
                    continue;
                }
                let Some(kept) = accepted.laplace_filters.get_mut(filter.slot) else {
                    continue;
                };
                // As an integrator's, the value before the start is the
                // start's own.
                for history in [&mut kept.state, &mut kept.older_state] {
                    for (x, (weight, z)) in history
                        .iter_mut()
                        .zip(filter.weights.iter().zip(coordinates))
                    {
                        *x = z / weight;
                    }
                }
            }
            for &slot in &model.reals {
                if let Some(value) = accepted.variables.get_mut(slot) {
                    *value = z[cursor];
                }
                cursor += 1;
            }
        }
        let (runtime, mixed) = states.split_at(circuit.veriloga_devices().len());
        circuit
            .restore_runtime_veriloga_checkpoint_states(runtime)
            .map_err(SimulationError::Circuit)?;
        for (host, state) in circuit.mixed_signal_hosts.iter_mut().zip(mixed) {
            host.apply_periodic_state(state)
                .map_err(SimulationError::Circuit)?;
        }
        Ok(())
    }

    #[cfg(not(feature = "veriloga"))]
    fn write_models(
        &self,
        _circuit: &mut CircuitData,
        _z: &[Value],
    ) -> Result<(), SimulationError> {
        Ok(())
    }
}
