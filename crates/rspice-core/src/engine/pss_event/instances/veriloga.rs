//! One runtime Verilog-A instance of the recurrence.

use super::{Declined, Obstacle, SlotMap, Stamped, StepTolerances};
use crate::device::veriloga::VerilogADevice;
use crate::device::veriloga::framed::{
    FramedError, FramedInstance, OutputPartials, RowTolerances, wrapped,
};
use crate::engine::SimulationError;
use crate::engine::pss_event::basis::{ShootingBasis, retained_slots};
use crate::engine::pss_event::instant;
use crate::engine::pss_event::pac::instance_refusal;
use crate::engine::transient::device_noise::processes::{
    RuntimeOrbitNoise, measure_prepared_runtime_device, prepared_runtime_probe,
};
use crate::engine::transient::state_capture::{AcceptedStep, CapturedTransientState};
use crate::identity::AnalysisKind;
use crate::{CircuitData, Value};
use rspice_veriloga::vm::{
    IntegrationCoefficients, PeriodicOperatorKind, PeriodicOperatorSite, VmAcceptedCheckpoint,
};
use std::collections::BTreeSet;

/// The hidden variable an `idt(x, ic, assert)` keeps its restart in: the
/// integral's value where the assert last held.
const RESTART: &str = "$rspice$idt_start$";

/// An operator with state whose output is an unknown.
struct Site {
    site: PeriodicOperatorSite,
    /// Its output's unknown.
    unknown: usize,
    /// An `idtmod`'s modulus and offset.
    wrap: Option<(Value, Value)>,
}

/// A variable the instance keeps from one accepted point to the next.
struct Kept {
    slot: usize,
    name: String,
    /// Its value, the same at every point of the period.
    value: Value,
    /// Where it is a coordinate of `z`: its unknown, and the instance with
    /// it a step more and a step less.
    moved: Option<Box<Moved>>,
}

struct Moved {
    unknown: usize,
    step: Value,
    raised: FramedInstance,
    lowered: FramedInstance,
}

/// The instance where [`Instance::stamp`] last read it.
struct Latest {
    solution: Vec<Value>,
    outputs: Vec<Value>,
    /// Its equations' charges: row, column, `∂Q/∂x`.
    charges: Vec<(usize, usize, Value)>,
    /// The largest partial of the companion the charges were read from.
    companion: Value,
}

pub(super) struct Instance {
    name: String,
    /// Its place among the circuit's runtime instances.
    device: usize,
    framed: FramedInstance,
    sites: Vec<Site>,
    kept: Vec<Kept>,
    /// Its integrator slots, in `z`'s order.
    slots: Vec<usize>,
    /// Every column of the circuit's its equations may read, sorted.
    columns: Vec<usize>,
    tolerances: RowTolerances,
    latest: Option<Latest>,
}

/// Decline with a sentence that starts with the instance's name.
fn declined(name: &str, reason: impl std::fmt::Display) -> Declined {
    Declined(Some(Obstacle {
        instance: name.to_owned(),
        sentence: format!("Verilog-A instance '{name}' {reason}"),
    }))
}

fn failed(name: &str, error: &FramedError) -> Declined {
    declined(name, format!("cannot be linearized: {error}"))
}

/// Whether an instance integrated `step` on the circuit's own companion:
/// each coefficient it `used`, the step's length in it, against the
/// circuit's. The step's length is the difference of two accepted times, each
/// rounded, so a rate may miss by four roundings and as many of the later
/// time's in the length.
fn same_companion(
    used: (IntegrationCoefficients, IntegrationCoefficients),
    step: &AcceptedStep,
    time: Value,
) -> bool {
    let h = step.step;
    let circuit = &step.coefficients;
    let rate = circuit.coeff_g / h;
    let close = |a: Value, b: Value| {
        (a - b).abs() <= 4.0 * Value::EPSILON * (1.0 + time.abs() / h) * rate.abs()
    };
    [used.0, used.1].iter().all(|used| {
        used.active
            && close(used.derivative_scale, rate)
            && close(used.previous_value_scale, circuit.coeff_v_n / h)
            && close(used.older_value_scale, circuit.coeff_v_n_minus_1 / h)
            && used.previous_derivative_scale == circuit.coeff_i_n
    })
}

impl Instance {
    /// Whether the recurrence states every move of `device`'s state, as far
    /// as its module says.
    pub(super) fn admits(device: &VerilogADevice) -> Result<(), Declined> {
        for operator in device.analog_operator_inventory() {
            let reason = match operator {
                "ddt" | "idt" | "idtmod" => continue,
                "$abstime" => "reads `$abstime`, so its equations move with time itself".to_owned(),
                "cross" | "last_crossing" | "above" | "timer" => format!(
                    "uses `{operator}`, whose event moves with the circuit in a way the \
                     linearized period does not follow yet"
                ),
                _ => format!(
                    "uses `{operator}`, whose state the linearized period does not carry yet"
                ),
            };
            return Err(declined(&device.name, reason));
        }
        Ok(())
    }

    /// Every runtime instance of the circuit `start` holds.
    pub(super) fn all(
        start: &CapturedTransientState,
        basis: &ShootingBasis,
        interval: Value,
        tolerances: StepTolerances,
    ) -> Result<Vec<Self>, Declined> {
        let unknowns = start.solution.len();
        let tolerances = RowTolerances {
            reltol: tolerances.relative,
            current: tolerances.current,
            voltage: tolerances.voltage,
            nodes: start.circuit.num_nodes(),
        };
        let mut next = unknowns;
        basis
            .instance_coordinates()
            .map(|(device, slots, reals)| {
                let Some(live) = start.circuit.veriloga_devices().iter().nth(device) else {
                    return Err(Declined(None));
                };
                let instance = Self::of(
                    live,
                    (device, slots, reals),
                    (unknowns, next),
                    interval,
                    tolerances,
                )?;
                next += instance.unknowns();
                Ok(instance)
            })
            .collect()
    }

    /// The instance `live`, the circuit's `device`th, whose coordinates of
    /// `z` are the integrator slots `slots` and then the variables `reals`;
    /// the circuit has `unknowns` unknowns, and `first` is its own first.
    fn of(
        live: &VerilogADevice,
        (device, slots, reals): (usize, Vec<usize>, &[usize]),
        (unknowns, first): (usize, usize),
        interval: Value,
        tolerances: RowTolerances,
    ) -> Result<Self, Declined> {
        let name = live.name.to_string();
        let accepted = live
            .checkpoint_state()
            .map_err(|error| declined(&name, format!("cannot be linearized: {error}")))?
            .accepted;
        let names: Vec<&str> = live.variables().map(|(name, _)| name).collect();
        let held: Vec<(usize, Value)> = retained_slots(live)
            .into_iter()
            .map(|slot| (slot, accepted.variables.get(slot).copied().unwrap_or(0.0)))
            .collect();
        let framed = |held: &[(usize, Value)]| -> Result<FramedInstance, Declined> {
            let mut framed = FramedInstance::try_new(live.clone(), interval, unknowns, &[])
                .map_err(|error| failed(&name, &error))?;
            if !held.is_empty() {
                framed
                    .hold_variables(held)
                    .map_err(|error| failed(&name, &error))?;
            }
            Ok(framed)
        };
        let wraps = live.idtmod_wraps();
        let mut next = first;
        let mut take = || {
            next += 1;
            next - 1
        };
        let sites: Vec<Site> = live
            .periodic_operator_sites()
            .into_iter()
            .map(|site| Site {
                site,
                unknown: take(),
                wrap: (site.kind == PeriodicOperatorKind::WrappedIntegral)
                    .then(|| wraps.iter().find(|(slot, _)| *slot == site.slot)?.1)
                    .flatten(),
            })
            .collect();
        let main = framed(&held)?;
        // An operator that has not run holds no coordinate of `z`.
        if let Some(idle) = sites.iter().find(|site| !slots.contains(&site.site.slot)) {
            return Err(declined(
                &name,
                format!("has not evaluated its {} yet", main.label(idle.site)),
            ));
        }
        let mut kept = Vec::with_capacity(held.len());
        for (place, &(slot, value)) in held.iter().enumerate() {
            let moved = if reals.contains(&slot) {
                // A share of the value, which alone tells its size: a kept
                // capacitance of 1p moves by far less than a kept gain. A
                // whole number, zero among them, is discrete state and no
                // coordinate; were one zero here, it would move by that share
                // of one.
                let size = if value == 0.0 { 1.0 } else { value.abs() };
                let step = Value::EPSILON.cbrt() * size;
                let at = |value: Value| {
                    let mut held = held.clone();
                    held[place].1 = value;
                    framed(&held)
                };
                Some(Box::new(Moved {
                    unknown: take(),
                    step,
                    raised: at(value + step)?,
                    lowered: at(value - step)?,
                }))
            } else {
                None
            };
            kept.push(Kept {
                slot,
                name: names.get(slot).copied().unwrap_or("?").to_owned(),
                value,
                moved,
            });
        }
        let columns: BTreeSet<usize> = live
            .mapped_jacobian_locations()
            .into_iter()
            .flatten()
            .chain(live.mapped_branch_incidence())
            .filter_map(|(_, col)| col)
            .chain(main.equation_rows().iter().copied())
            .collect();
        Ok(Self {
            name,
            device,
            framed: main,
            sites,
            kept,
            slots,
            columns: columns.into_iter().collect(),
            tolerances,
            latest: None,
        })
    }

    /// How many unknowns it adds: its operators' outputs and the variables
    /// it keeps that are coordinates of `z`.
    pub(super) fn unknowns(&self) -> usize {
        self.own_unknowns().count()
    }

    fn own_unknowns(&self) -> impl Iterator<Item = usize> + '_ {
        let sites = self.sites.iter().map(|site| site.unknown);
        sites.chain(self.constants())
    }

    /// The `ddt` outputs that are unknowns.
    pub(super) fn rates(&self) -> impl Iterator<Item = usize> + '_ {
        self.sites
            .iter()
            .filter(|site| site.site.kind == PeriodicOperatorKind::Derivative)
            .map(|site| site.unknown)
    }

    /// The variables it keeps that are unknowns.
    pub(super) fn constants(&self) -> impl Iterator<Item = usize> + '_ {
        self.kept
            .iter()
            .filter_map(|kept| kept.moved.as_ref().map(|moved| moved.unknown))
    }

    /// Every entry its operators may fill.
    pub(super) fn positions(&self, add: &mut dyn FnMut(usize, usize)) {
        for &row in self.framed.equation_rows() {
            for col in self.columns.iter().copied().chain(self.own_unknowns()) {
                add(row, col);
            }
        }
        for row in self.own_unknowns() {
            for col in self.columns.iter().copied().chain(self.own_unknowns()) {
                add(row, col);
            }
        }
    }

    /// Add its operators at the point accepted at `time`, which `step`
    /// reached, to `stamped`.
    pub(super) fn stamp(
        &mut self,
        time: Value,
        circuit: &CircuitData,
        solution: &[Value],
        step: Option<&AcceptedStep>,
        stamped: &mut Stamped,
    ) -> Result<(), Declined> {
        let Some(live) = circuit.veriloga_devices().iter().nth(self.device) else {
            return Err(Declined(None));
        };
        if let Some(step) = step
            && !same_companion(live.integration_coefficients(), step, time)
        {
            return Err(declined(
                &self.name,
                format!(
                    "integrated the step to t = {} on other coefficients than the circuit's own \
                     capacitors",
                    instant(time)
                ),
            ));
        }
        if step.is_some() && live.has_ddt_on_gear() {
            return Err(declined(
                &self.name,
                format!(
                    "has a nested ddt() that takes the step to t = {} by Gear's rule while the \
                     circuit takes it by the trapezoidal one. Under the Gear method every ddt() \
                     takes the same rule",
                    instant(time)
                ),
            ));
        }
        if step.is_some()
            && let Some(slot) = live
                .ringing_ddt_slots()
                .find(|slot| self.slots.contains(slot))
        {
            let site = PeriodicOperatorSite {
                kind: PeriodicOperatorKind::Derivative,
                slot,
            };
            return Err(declined(
                &self.name,
                format!(
                    "has the rate of its {} alternate at t = {} under the trapezoidal method, \
                     which takes the two steps after it by other rules. Under the Gear method \
                     no rate alternates",
                    self.framed.label(site),
                    instant(time)
                ),
            ));
        }
        let accepted = live
            .checkpoint_state()
            .map_err(|error| declined(&self.name, format!("cannot be linearized: {error}")))?
            .accepted;
        let outputs = self.outputs(live, &accepted)?;
        self.hold(time, solution, &outputs, &accepted)?;
        self.pass_wraps(time, solution, &outputs)?;
        let name = &self.name;
        let failed = |error: FramedError| failed(name, &error);
        let framed = &mut self.framed;
        framed.set_outputs(&outputs, None);
        let current = framed.current(solution).map_err(failed)?;
        let companion = framed.companion(solution).map_err(failed)?;
        let record = framed.record().map_err(failed)?;
        let inputs = framed.input_partials(&record);
        let partials = framed
            .output_partials(solution, &outputs, (&current, &companion), &inputs)
            .map_err(failed)?;
        let h = framed.interval();
        let mut charges = Vec::new();
        for &(row, col, value) in &current.jacobian {
            stamped.g.push((row, col, value));
            charges.push((row, col, -h * value));
        }
        for &(row, col, value) in &companion.jacobian {
            charges.push((row, col, h * value));
        }
        // Each operator's own row: its input moves an integral's rate, and is
        // the charge a derivative differentiates.
        let mut input = |site: &Site, col: usize, partial: Value| match site.site.kind {
            PeriodicOperatorKind::Derivative => charges.push((site.unknown, col, partial)),
            _ => stamped.g.push((site.unknown, col, -partial)),
        };
        for (site, inputs) in self.sites.iter().zip(&inputs) {
            for partial in inputs {
                input(site, partial.column, partial.value);
            }
        }
        for (site, partials) in self.sites.iter().zip(&partials) {
            let Some(OutputPartials { inputs, .. }) = partials else {
                return Err(declined(
                    name,
                    format!(
                        "has {} with an input that reads none of the circuit's unknowns",
                        self.framed.label(site.site)
                    ),
                ));
            };
            for &(reader, partial) in inputs {
                input(&self.sites[reader], site.unknown, partial);
            }
        }
        for (site, partials) in self.sites.iter().zip(partials) {
            match site.site.kind {
                PeriodicOperatorKind::Derivative => {
                    stamped.g.push((site.unknown, site.unknown, -1.0));
                }
                _ => stamped.integrals.push((site.unknown, site.unknown, 1.0)),
            }
            let equations = partials.map_or_else(Vec::new, |partials| partials.equations);
            for (&row, (conduction, companion)) in self.framed.equation_rows().iter().zip(equations)
            {
                stamped.g.push((row, site.unknown, conduction));
                charges.push((row, site.unknown, h * (companion - conduction)));
            }
        }
        for kept in &mut self.kept {
            if let Some(moved) = &mut kept.moved {
                let derivative = moved
                    .derivative(solution, &outputs)
                    .map_err(|error| super::veriloga::failed(name, &error))?;
                stamped.integrals.push((moved.unknown, moved.unknown, 1.0));
                for &row in self.framed.equation_rows() {
                    stamped
                        .g
                        .push((row, moved.unknown, derivative.current[row]));
                    charges.push((
                        row,
                        moved.unknown,
                        h * (derivative.companion[row] - derivative.current[row]),
                    ));
                }
                for (site, partial) in self.sites.iter().zip(derivative.inputs) {
                    match site.site.kind {
                        PeriodicOperatorKind::Derivative => {
                            charges.push((site.unknown, moved.unknown, partial));
                        }
                        _ => stamped.g.push((site.unknown, moved.unknown, -partial)),
                    }
                }
            }
        }
        stamped.unknowns.extend(&outputs);
        stamped.unknowns.extend(
            self.kept
                .iter()
                .filter(|kept| kept.moved.is_some())
                .map(|kept| kept.value),
        );
        stamped.charges.extend_from_slice(&charges);
        let largest = |entries: &[(usize, usize, Value)]| {
            entries
                .iter()
                .fold(0.0, |most: Value, entry| most.max(entry.2.abs()))
        };
        self.latest = Some(Latest {
            solution: solution.to_vec(),
            outputs,
            charges,
            companion: largest(&current.jacobian).max(largest(&companion.jacobian)),
        });
        Ok(())
    }

    /// Measure the module's noise where [`Self::stamp`] last read it, into its
    /// device's place in `measured`: every operator it reads at the output the
    /// point accepted, and what a process adds to an operator's input at the
    /// row of the operator's output.
    pub(super) fn noise(
        &self,
        circuit: &CircuitData,
        solution: &[Value],
        measured: &mut [Option<RuntimeOrbitNoise>],
    ) -> Result<(), SimulationError> {
        let refused = |reason: String| match declined(&self.name, reason) {
            Declined(Some(obstacle)) => instance_refusal(AnalysisKind::PNoise, &obstacle),
            Declined(None) => SimulationError::Circuit("PNOISE cannot read this noise".into()),
        };
        let live = circuit.veriloga_devices().iter().nth(self.device);
        let (Some(live), Some(latest)) = (live, &self.latest) else {
            return Err(refused("was not read at this point".to_owned()));
        };
        if !live.has_grouped_noise_processes() {
            return Ok(());
        }
        let solved: Vec<PeriodicOperatorSite> = self.sites.iter().map(|site| site.site).collect();
        let mut outputs = latest.outputs.clone();
        let mut supplied = Vec::new();
        for read in live.noise_operators() {
            let site = read.periodic_site();
            if !(read.power || read.gain) || site.is_some_and(|site| solved.contains(&site)) {
                continue;
            }
            // A `ddt` whose charge the equations store is no unknown; the
            // transient holds its rate.
            let rate = site
                .filter(|site| site.kind == PeriodicOperatorKind::Derivative)
                .filter(|site| self.slots.contains(&site.slot))
                .and_then(|site| {
                    let accepted = live.checkpoint_state().ok()?.accepted;
                    Some((site, *accepted.state_derivatives_prev.get(site.slot)?))
                });
            let Some((site, rate)) = rate else {
                return Err(refused(format!(
                    "has noise that reads its `{}`, which none of its equations reads",
                    read.operator
                )));
            };
            supplied.push(site);
            outputs.push(rate);
        }
        let mut probe = prepared_runtime_probe(live, &self.name)?;
        if !live.noise_operators().is_empty() {
            probe
                .try_install_periodic_noise_frame(&solved, &supplied)
                .map_err(|error| refused(format!("cannot give its noise: {error}")))?;
            probe.set_periodic_operator_outputs(&outputs, None);
        }
        measured[self.device] = Some(RuntimeOrbitNoise {
            noise: measure_prepared_runtime_device(&mut probe, &self.name, solution, 1.0)?,
            operator_rows: self.sites.iter().map(|site| site.unknown + 1).collect(),
        });
        Ok(())
    }

    /// Each operator's output as `live` accepted it: an integral, an
    /// `idtmod`'s unwrapped, or a derivative.
    fn outputs(
        &self,
        live: &VerilogADevice,
        accepted: &VmAcceptedCheckpoint,
    ) -> Result<Vec<Value>, Declined> {
        self.sites
            .iter()
            .map(|site| {
                let slot = site.site.slot;
                match site.site.kind {
                    PeriodicOperatorKind::Integral => accepted.state_values_prev.get(slot).copied(),
                    PeriodicOperatorKind::WrappedIntegral => live.idtmod_unwrapped(slot, 0.0),
                    PeriodicOperatorKind::Derivative => {
                        accepted.state_derivatives_prev.get(slot).copied()
                    }
                    PeriodicOperatorKind::Laplace | PeriodicOperatorKind::Delay => None,
                }
                .ok_or(Declined(None))
            })
            .collect()
    }

    /// Hold every variable the module keeps to the value it started the
    /// period with, and every resettable `idt` to run on.
    fn hold(
        &mut self,
        time: Value,
        solution: &[Value],
        outputs: &[Value],
        accepted: &VmAcceptedCheckpoint,
    ) -> Result<(), Declined> {
        let restarts = |name: &str| name.starts_with(RESTART);
        for kept in &self.kept {
            let now = accepted
                .variables
                .get(kept.slot)
                .copied()
                .unwrap_or(Value::NAN);
            if now.to_bits() != kept.value.to_bits() {
                return Err(declined(
                    &self.name,
                    if restarts(&kept.name) {
                        restarted(time)
                    } else {
                        format!(
                            "changes `{}`, which it keeps between time points, at t = {}",
                            kept.name,
                            instant(time)
                        )
                    },
                ));
            }
        }
        // While its assert holds, a resettable `idt` writes its integral less
        // its initial value to the variable it restarts from. The integral
        // may equal what is there already, so ask with the integral moved.
        if !self.kept.iter().any(|kept| restarts(&kept.name)) {
            return Ok(());
        }
        let moved: Vec<Value> = outputs
            .iter()
            .map(|output| output + 1.0e-3 * output.abs().max(1.0))
            .collect();
        for outputs in [outputs, &moved] {
            self.framed.set_outputs(outputs, None);
            self.framed
                .current(solution)
                .map_err(|error| failed(&self.name, &error))?;
            let variables: Vec<Value> = self
                .framed
                .device()
                .variables()
                .map(|(_, value)| value)
                .collect();
            if self.kept.iter().any(|kept| {
                restarts(&kept.name)
                    && variables
                        .get(kept.slot)
                        .is_none_or(|value| value.to_bits() != kept.value.to_bits())
            }) {
                return Err(declined(&self.name, restarted(time)));
            }
        }
        Ok(())
    }

    /// Refuse a step to `time`, `solution` and `outputs` over which an
    /// `idtmod` wraps and the module's equations see it.
    fn pass_wraps(
        &mut self,
        time: Value,
        solution: &[Value],
        outputs: &[Value],
    ) -> Result<(), Declined> {
        let Some(latest) = &self.latest else {
            return Ok(());
        };
        for (index, site) in self.sites.iter().enumerate() {
            let Some((modulus, offset)) = site.wrap else {
                continue;
            };
            let (from, to) = (latest.outputs[index], outputs[index]);
            let turn = |phase: Value| ((phase - offset) / modulus).floor();
            let (first, last) = (turn(from), turn(to));
            if first == last {
                continue;
            }
            // One wrap says it for the step's others: the equations see the
            // phase's wrapped value alone.
            let level = first.max(last).mul_add(modulus, offset);
            let share = ((level - from) / (to - from)).clamp(0.0, 1.0);
            let between = |a: &[Value], b: &[Value]| -> Vec<Value> {
                a.iter().zip(b).map(|(a, b)| a + share * (b - a)).collect()
            };
            let at = between(&latest.solution, solution);
            let mut below = between(&latest.outputs, outputs);
            for (other, output) in self.sites.iter().zip(&mut below) {
                if let Some(wrap) = other.wrap {
                    *output = wrapped(*output, wrap)
                        .map_err(|error| declined(&self.name, format!("has a phase: {error}")))?;
                }
            }
            let mut above = below.clone();
            below[index] = offset;
            above[index] = offset + modulus;
            if self
                .framed
                .tells_apart(&at, (&below, &above), self.tolerances)
                .map_err(|error| failed(&self.name, &error))?
            {
                return Err(declined(
                    &self.name,
                    format!(
                        "has equations that jump where the phase of its {} wraps, before t = {}. \
                         Feed the phase through a function that is continuous across the wrap, \
                         such as sin(2*pi*phase)",
                        self.framed.label(site.site),
                        instant(time)
                    ),
                ));
            }
        }
        Ok(())
    }

    /// How each of its coordinates of `z` meets the recurrence.
    pub(super) fn slots(&self) -> Result<Vec<SlotMap>, Declined> {
        let Some(latest) = &self.latest else {
            return Err(Declined(None));
        };
        let site = |slot: usize| self.sites.iter().find(|site| site.site.slot == slot);
        let plain: Vec<usize> = self
            .slots
            .iter()
            .copied()
            .filter(|&slot| site(slot).is_none())
            .collect();
        let mut charges = self.charge_slots(&plain, latest)?.into_iter();
        let mut slots = Vec::with_capacity(self.slots.len());
        for &slot in &self.slots {
            slots.push(match site(slot) {
                Some(Site { site, unknown, .. })
                    if site.kind == PeriodicOperatorKind::Derivative =>
                {
                    SlotMap::Charge {
                        enters: vec![(*unknown, 1.0)],
                        reads: latest
                            .charges
                            .iter()
                            .filter(|&&(row, ..)| row == *unknown)
                            .map(|&(_, col, value)| (col, value))
                            .collect(),
                    }
                }
                Some(site) => SlotMap::Unknown(site.unknown),
                None => charges.next().ok_or(Declined(None))?,
            });
        }
        slots.extend(
            self.kept
                .iter()
                .filter_map(|kept| Some(SlotMap::Unknown(kept.moved.as_ref()?.unknown))),
        );
        Ok(slots)
    }

    /// The unknowns a charge of the module may follow.
    fn charge_columns(&self) -> Vec<usize> {
        self.columns
            .iter()
            .copied()
            .chain(self.own_unknowns())
            .collect()
    }

    /// The partials of each charge of `plain` along [`Self::charge_columns`]
    /// where the instance was last read, by central differences.
    fn measured_charges(
        &self,
        plain: &[usize],
        latest: &Latest,
    ) -> Result<Vec<Vec<Value>>, Declined> {
        let failed = |error: FramedError| failed(&self.name, &error);
        let columns = self.charge_columns();
        let mut reads = vec![vec![0.0; columns.len()]; plain.len()];
        let mut read = |column: usize, (raised, lowered): (Vec<Value>, Vec<Value>), step: Value| {
            for (reads, &slot) in reads.iter_mut().zip(plain) {
                reads[column] = (raised[slot] - lowered[slot]) / (2.0 * step);
            }
        };
        let relative = Value::EPSILON.cbrt();
        for (place, &column) in columns.iter().enumerate() {
            if let Some(Moved {
                step,
                raised,
                lowered,
                ..
            }) = self
                .kept
                .iter()
                .filter_map(|kept| kept.moved.as_deref())
                .find(|moved| moved.unknown == column)
            {
                let at = |framed: &FramedInstance| {
                    framed
                        .slot_values(&latest.solution, &latest.outputs)
                        .map_err(failed)
                };
                read(place, (at(raised)?, at(lowered)?), *step);
                continue;
            }
            let (mut solution, mut outputs) = (latest.solution.clone(), latest.outputs.clone());
            let site = self.sites.iter().position(|site| site.unknown == column);
            let centre = site.map_or_else(|| solution[column], |site| outputs[site]);
            let step = relative * centre.abs().max(1.0);
            let mut at = |value: Value| {
                match site {
                    Some(site) => outputs[site] = value,
                    None => solution[column] = value,
                }
                self.framed.slot_values(&solution, &outputs).map_err(failed)
            };
            read(place, (at(centre + step)?, at(centre - step)?), step);
        }
        Ok(reads)
    }

    /// The charges the module's equations store, slot by slot of `plain`:
    /// what each puts on their rows, `W`, and its partials `D` where the
    /// period ends. `D` is measured by central differences and then moved by
    /// the least that makes `W·D` the exact `∂Q/∂x`, so the differences only
    /// tell apart slots whose charges the rows see summed.
    fn charge_slots(&self, plain: &[usize], latest: &Latest) -> Result<Vec<SlotMap>, Declined> {
        if plain.is_empty() {
            return Ok(Vec::new());
        }
        let failed = |error: FramedError| failed(&self.name, &error);
        let rows = self.framed.equation_rows();
        let weights = self
            .framed
            .charge_weights(plain, &latest.solution, &latest.outputs)
            .map_err(failed)?;
        let columns = self.charge_columns();
        let mut reads = self.measured_charges(plain, latest)?;
        let mut stored = vec![vec![0.0; columns.len()]; rows.len()];
        for &(row, col, value) in &latest.charges {
            let Ok(row) = rows.binary_search(&row) else {
                continue;
            };
            let Some(place) = columns.iter().position(|&column| column == col) else {
                return Err(Declined(None));
            };
            stored[row][place] += value;
        }
        // Each stored entry is `h` times the difference of two sums of
        // partials no larger than `companion`; a projection adds as many
        // roundings again as it has terms.
        let terms = (rows.len() + columns.len() + plain.len()) as Value;
        let rounding = 16.0 * terms * Value::EPSILON * self.framed.interval() * latest.companion;
        if !complete(&weights, &mut reads, &stored, rounding) {
            return Err(declined(
                &self.name,
                "stores a charge that none of its `ddt` states holds",
            ));
        }
        let entries = |places: &[usize], values: Vec<Value>| -> Vec<(usize, Value)> {
            places
                .iter()
                .copied()
                .zip(values)
                .filter(|(_, value)| *value != 0.0)
                .collect()
        };
        Ok(weights
            .into_iter()
            .zip(reads)
            .map(|(weights, reads)| SlotMap::Charge {
                enters: entries(rows, weights),
                reads: entries(&columns, reads),
            })
            .collect())
    }
}

/// What a resettable `idt` whose assert holds at `time` is refused for.
fn restarted(time: Value) -> String {
    format!(
        "restarts an `idt`: its assert is nonzero at t = {}, and the linearized period does not \
         carry a restart",
        instant(time)
    )
}

/// The partials in one kept variable.
struct KeptPartials {
    /// Of every row's residual, and of its companion's.
    current: Vec<Value>,
    companion: Vec<Value>,
    /// Of every operator's input.
    inputs: Vec<Value>,
}

impl Moved {
    /// The partials in the variable at `solution` and `outputs`, by central
    /// differences.
    fn derivative(
        &mut self,
        solution: &[Value],
        outputs: &[Value],
    ) -> Result<KeptPartials, FramedError> {
        let step = self.step;
        let read = |framed: &mut FramedInstance| {
            framed.set_outputs(outputs, None);
            let current = framed.current(solution)?.residual;
            let inputs: Vec<Value> = framed
                .record()?
                .inputs
                .into_iter()
                .map(|input| input.unwrap_or(0.0))
                .collect();
            Ok::<_, FramedError>((current, framed.companion(solution)?.residual, inputs))
        };
        let (raised, lowered) = (read(&mut self.raised)?, read(&mut self.lowered)?);
        let slope = |raised: Vec<Value>, lowered: Vec<Value>| -> Vec<Value> {
            raised
                .into_iter()
                .zip(lowered)
                .map(|(raised, lowered)| (raised - lowered) / (2.0 * step))
                .collect()
        };
        Ok(KeptPartials {
            current: slope(raised.0, lowered.0),
            companion: slope(raised.1, lowered.1),
            inputs: slope(raised.2, lowered.2),
        })
    }
}

/// Move `reads`, the partials of each slot along each column, by the least
/// combination of independent slots that makes the slots' `weights` on each
/// row carry them to `stored`, the rows' own partials. `false` where no
/// combination does, to within `rounding`.
fn complete(
    weights: &[Vec<Value>],
    reads: &mut [Vec<Value>],
    stored: &[Vec<Value>],
    rounding: Value,
) -> bool {
    let dot = |a: &[Value], b: &[Value]| -> Value { a.iter().zip(b).map(|(a, b)| a * b).sum() };
    // The weights' independent columns as `w_j = Σ_i t_ij·u_i`, `u`
    // orthonormal.
    let mut basis: Vec<(usize, Vec<Value>, Vec<Value>)> = Vec::new();
    for (slot, weight) in weights.iter().enumerate() {
        let length = dot(weight, weight).sqrt();
        let mut left = weight.clone();
        let mut shares = vec![0.0; basis.len()];
        // A second pass removes what rounding left of the first.
        for _ in 0..2 {
            for ((_, unit, _), share) in basis.iter().zip(&mut shares) {
                let along = dot(unit, &left);
                *share += along;
                for (left, unit) in left.iter_mut().zip(unit) {
                    *left -= along * unit;
                }
            }
        }
        let remaining = dot(&left, &left).sqrt();
        // The weights are sums of the module's own signs and scales, so one
        // that depends on the others leaves rounding alone.
        if remaining <= 1.0e-9 * length || length == 0.0 {
            continue;
        }
        left.iter_mut().for_each(|value| *value /= remaining);
        shares.push(remaining);
        basis.push((slot, left, shares));
    }
    let columns = stored.first().map_or(0, Vec::len);
    for column in 0..columns {
        let mut missing: Vec<Value> = stored
            .iter()
            .enumerate()
            .map(|(row, stored)| {
                let carried: Value = weights
                    .iter()
                    .zip(reads.iter())
                    .map(|(weight, reads)| weight[row] * reads[column])
                    .sum();
                stored[column] - carried
            })
            .collect();
        let mut along: Vec<Value> = basis
            .iter()
            .map(|(_, unit, _)| dot(unit, &missing))
            .collect();
        for ((_, unit, _), along) in basis.iter().zip(&along) {
            for (missing, unit) in missing.iter_mut().zip(unit) {
                *missing -= along * unit;
            }
        }
        if missing
            .iter()
            .any(|left| left.is_nan() || left.abs() > rounding)
        {
            return false;
        }
        for last in (0..basis.len()).rev() {
            let (slot, _, shares) = &basis[last];
            let part = along[last] / shares[last];
            reads[*slot][column] += part;
            for (along, share) in along.iter_mut().zip(shares).take(last) {
                *along -= part * share;
            }
        }
    }
    true
}

#[cfg(test)]
mod tests;
