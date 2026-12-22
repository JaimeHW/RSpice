//! Verilog-A instances in the harmonic-balance F/Q sampler.
//!
//! An admitted module's residual is `F(x) + dQ(x)/dt`: the compiler has
//! proved that every contributed `ddt` is the derivative of a charge the
//! module stores (the weighted F/Q split), and the operators with state
//! outside that form are refused before the solver is built. Harmonic
//! balance needs `F`, `Q` and their partials at each collocation sample, and
//! [`FramedInstance`] reads all four off the module's own evaluation entry
//! points, the charge as its difference from the charge at the zero state.
//! The companion it reads the charge through is algebraic, not a
//! discretization: no truncation error enters, and the reference charge is a
//! constant that only the zeroth harmonic sees, where `jkω` multiplies it by
//! zero. Its interval `h = 1/ω₀` keeps `(Q - Q_ref)/h` on the scale of the
//! fundamental's displacement current, so the subtraction loses nothing the
//! residual tolerance can see.
//!
//! # Operators with state
//!
//! An `idt`, `laplace_*` or `absdelay` site keeps state outside `F + dQ/dt`,
//! and so does a `ddt` the compiler could not prove the derivative of a
//! charge the module contributes (one scaled by a quantity that varies with
//! bias, a nested one, one that steers a branch, one a branch-current read
//! sees, or one whose charge it cannot recover). Each becomes two periodic
//! unknowns of its own, its input `u` and its output `y`. The module's
//! residual is sampled with every output held at the solver's `y` (see
//! [`rspice_veriloga::vm::PeriodicOperatorRecord`]), the input row holds
//! `u - x(v, y) = 0` for the input `x` the module computes,
//! and a [`super::ExactPeriodicNetwork::VerilogAOperator`] holds
//! `Y - T(jω) U = 0` at every harmonic: `1/(jω)` for `idt`, whose DC output
//! its initial condition fixes instead, `H(jω)` for a Laplace filter,
//! `e^{-jωτ}` for a delay and `jω` for a `ddt`. The other `ddt` sites keep
//! the charge path above. An `idt` whose initial condition depends on the
//! circuit's unknowns holds its input's mean at zero in the periodic solve,
//! and its output at that condition only at the DC operating point that
//! seeds it, as LRM 2.4 section 4.5.4 has it in DC.
//!
//! An `idtmod` keeps its unwrapped integral `θ` as such a pair: over a period
//! `θ` advances `k` whole moduli, so `θ(t) = k·M·t/T + y(t)` with `y`
//! periodic, and `y` is the output the solver owns. The site's DC row holds
//! its input's mean at `k·M/T`, its harmonics `y = u/(jω)` as an `idt`'s, and
//! each sample hands the module `θ` there, which the site wraps (LRM 2.4
//! section 4.5.5). `k` is fixed from the solve's start, the mean of the input
//! the module computes there; at the DC operating point the output is the
//! initial condition, as an `idt`'s is.
//!
//! A module that reads `$abstime` is evaluated at each sample's own instant.
//! Before solving, both probes' stamps at four instants of the period must
//! equal their stamps one period later, or the module is refused by name.
//!
//! The Jacobian stays exact: the partials with respect to each output are
//! [`FramedInstance::output_partials`].

use super::native_bjt::NativeStamp;
use crate::Value;
use crate::analysis::harmonic_balance::{HbError, HbForcingStep};
use crate::device::MatrixStamper;
use crate::device::veriloga::VerilogADevice;
use crate::device::veriloga::framed::{
    FramedError, FramedInstance, InputPartial, OutputPartials, Probe, RowTolerances, wrapped,
};
use rspice_veriloga::vm::{PeriodicOperatorKind, PeriodicOperatorRecord, PeriodicOperatorSite};

use super::HbOperatorTransfer;

/// One operator site's unknowns and what fixes them.
#[derive(Debug, Clone)]
struct HbOperatorPorts {
    site: PeriodicOperatorSite,
    /// Zero-based augmented row of the input `u`.
    input: usize,
    /// Zero-based augmented row of the output `y`.
    output: usize,
    /// An `idt`'s initial condition, or an `absdelay`'s delay.
    parameter: Option<Value>,
    /// An `idt` whose initial condition depends on the circuit's unknowns:
    /// its DC row holds its input's mean at zero instead.
    mean_free: bool,
    /// An `idtmod`'s wrap and the rate of its whole turns.
    wrap: Option<Wrap>,
    /// The operator as a message names it.
    label: String,
}

/// An `idtmod` site's modulus and offset, fixed by constants and parameters,
/// and `k·M/T`, the mean rate of the `k` whole turns its integral makes in a
/// period.
#[derive(Debug, Clone, Copy)]
struct Wrap {
    modulus: Value,
    offset: Value,
    rate: Value,
}

/// An `idtmod` site as the solver closes it: its rows, its wrap, the rate of
/// its turns, and the instance a message names.
#[derive(Debug, Clone)]
pub(super) struct WrappedPhase {
    pub(super) input: usize,
    pub(super) output: usize,
    pub(super) modulus: Value,
    pub(super) rate: Value,
    pub(super) instance: String,
}

/// One operator site's output over a solved orbit: the zero-based row that
/// holds it, and the rate of an `idtmod`'s whole turns, which the row leaves
/// out, so the output at `t` is `row + turn_rate·t`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RuntimeOrbitOutput {
    pub(crate) site: PeriodicOperatorSite,
    pub(crate) row: usize,
    pub(crate) turn_rate: Value,
}

/// One operator site the solver registers: its unknowns' rows, as a network
/// names them, and its transfer.
pub(super) struct HbOperatorNetwork {
    pub(super) name: String,
    pub(super) input: usize,
    pub(super) output: usize,
    pub(super) transfer: HbOperatorTransfer,
}

#[derive(Debug, Clone)]
pub(super) struct HbVerilogADevice {
    /// Controls and independent currents at each change, empty for ordinary
    /// analog devices. Currents here have already been integrated exactly.
    forcing: Vec<HbForcingStep>,
    fundamental_hz: Value,
    /// The instance as a memoryless network of the unknowns and its
    /// operators' outputs, its charge read over `1/ω₀`.
    framed: FramedInstance,
    /// Zero-based augmented MNA rows the instance stamps.
    rows: Vec<usize>,
    /// Operator sites carried as unknowns of their own, in frame order.
    operators: Vec<HbOperatorPorts>,
    /// Whether the module reads `$abstime`, which each sample then sets to
    /// its own instant.
    reads_time: bool,
    /// Whether the samples are the DC operating point that seeds the
    /// periodic solve, where a mean-free `idt`'s output is its initial
    /// condition (see [`Self::set_operating_point`]).
    operating_point: bool,
}

/// `error` of evaluating the Verilog-A device `name`.
fn framed_error(name: &str, error: FramedError) -> HbError {
    HbError::InvalidCircuit(match error {
        FramedError::Setup(phase, error) => {
            format!("Verilog-A device '{name}' HB {phase} failed: {error}")
        }
        FramedError::Control(error) => {
            format!("Verilog-A device '{name}' HB digital input failed: {error}")
        }
        FramedError::Stamp(error) => {
            format!("Verilog-A device '{name}' HB sample failed: {error}")
        }
        FramedError::Time(time, error) => {
            format!("Verilog-A device '{name}' cannot be evaluated at t = {time:e} s: {error}")
        }
        FramedError::LostFrame => {
            format!("Verilog-A device '{name}' lost its operator-state frame")
        }
    })
}

impl HbVerilogADevice {
    /// Take an instance into the sampler (see [`FramedInstance::try_new`]).
    /// `ports` gives each of `device.periodic_operator_sites()`, in order, the
    /// zero-based rows of its input and output unknowns. Returns the device
    /// and the network each site needs.
    pub(super) fn try_new(
        device: VerilogADevice,
        fundamental_hz: Value,
        unknowns: usize,
        ports: &[(usize, usize)],
        mut forcing: Vec<HbForcingStep>,
    ) -> Result<(Self, Vec<HbOperatorNetwork>), HbError> {
        let interval = (std::f64::consts::TAU * fundamental_hz).recip();
        let name = device.name.to_string();
        let failed = |error| framed_error(&name, error);
        let sites = device.periodic_operator_sites();
        let reads_time = device.analog_operator_inventory().contains(&"$abstime");
        if sites.len() != ports.len() {
            return Err(HbError::InvalidCircuit(format!(
                "Verilog-A device '{name}' has {} operator sites and {} periodic port pairs",
                sites.len(),
                ports.len()
            )));
        }
        let controls = forcing
            .first()
            .map_or(&[][..], |first| first.controls.as_slice());
        let mut framed =
            FramedInstance::try_new(device, interval, unknowns, controls).map_err(failed)?;
        let reference = vec![0.0; unknowns];
        // Separate the independent parts F(0, u) and Q(0, u) for exact
        // Fourier integration. All charge samples use the same accepted
        // reference above. Its constant offset vanishes under d/dt.
        // Finish on the phase-zero controls for operator setup.
        for step in forcing.iter_mut().rev() {
            framed.set_controls(&step.controls).map_err(failed)?;
            let offset = framed.current(&reference).map_err(failed)?.residual;
            let companion = framed.companion(&reference).map_err(failed)?.residual;
            for (row, (current, combined)) in offset.into_iter().zip(companion).enumerate() {
                let charge = interval * (combined - current);
                if current != 0.0 || charge != 0.0 {
                    step.rhs.push((row, -current, -charge));
                }
            }
        }
        let mut rows = framed.equation_rows().to_vec();
        rows.extend(ports.iter().flat_map(|&(input, output)| [input, output]));
        rows.sort_unstable();
        rows.dedup();
        if let Some(&row) = rows.last()
            && row >= unknowns
        {
            return Err(HbError::InvalidCircuit(format!(
                "Verilog-A device '{name}' stamps MNA row {row}, outside the {unknowns}-unknown periodic state"
            )));
        }
        let mut device = Self {
            forcing,
            fundamental_hz,
            framed,
            rows,
            operators: Vec::new(),
            reads_time,
            operating_point: false,
        };
        let networks = device.try_bind_operators(&sites, ports, unknowns)?;
        if reads_time {
            device.check_periodic_time(unknowns, fundamental_hz.recip())?;
        }
        Ok((device, networks))
    }

    pub(super) fn forcing(&self) -> &[HbForcingStep] {
        &self.forcing
    }

    /// `result`, its error as harmonic balance reports it.
    fn sampled<T>(&self, result: Result<T, FramedError>) -> Result<T, HbError> {
        result.map_err(|error| framed_error(self.name(), error))
    }

    /// Read each operator site's parameters off one evaluation at the zero
    /// state, and build its ports and network.
    fn try_bind_operators(
        &mut self,
        sites: &[PeriodicOperatorSite],
        ports: &[(usize, usize)],
        unknowns: usize,
    ) -> Result<Vec<HbOperatorNetwork>, HbError> {
        if sites.is_empty() {
            return Ok(Vec::new());
        }
        let name = self.name().to_owned();
        let zero = self.framed.current(&vec![0.0; unknowns]);
        self.sampled(zero)?;
        let record = self.sampled(self.framed.record())?;
        let wraps = if sites
            .iter()
            .any(|site| site.kind == PeriodicOperatorKind::WrappedIntegral)
        {
            self.framed.device().idtmod_wraps()
        } else {
            Vec::new()
        };
        let mut networks = Vec::with_capacity(sites.len());
        for (index, (&site, &(input, output))) in sites.iter().zip(ports).enumerate() {
            let (family, written) = match site.kind {
                PeriodicOperatorKind::Integral => ("idt", "idt"),
                PeriodicOperatorKind::Laplace => ("laplace", "laplace_*"),
                PeriodicOperatorKind::Delay => ("absdelay", "absdelay"),
                PeriodicOperatorKind::Derivative => ("ddt", "ddt"),
                PeriodicOperatorKind::WrappedIntegral => ("idtmod", "idtmod"),
            };
            let origin = self
                .framed
                .device()
                .analog_operator_origin(family, site.slot);
            let label = match origin {
                Some(origin) => match origin.location() {
                    Some(location) => format!("`{}` at {location}", origin.operator),
                    None => format!("`{}`", origin.operator),
                },
                None => format!("`{written}`"),
            };
            let refuse = |reason: &str| {
                HbError::InvalidCircuit(format!(
                    "harmonic balance cannot carry {label} of Verilog-A device '{name}': {reason}"
                ))
            };
            // An `idt` whose initial condition depends on the unknowns
            // takes the periodic reading the generated route takes: its DC
            // row holds its input's mean at zero.
            let mean_free =
                site.kind == PeriodicOperatorKind::Integral && record.dependent_parameters[index];
            if record.dependent_parameters[index] && !mean_free {
                return Err(refuse(match site.kind {
                    PeriodicOperatorKind::Delay => {
                        "its delay depends on the circuit's unknowns, so no fixed e^(-jwt) carries it"
                    }
                    PeriodicOperatorKind::WrappedIntegral => {
                        "its modulus depends on the circuit's unknowns, so its phase has no fixed \
                         number of turns per period"
                    }
                    _ => {
                        "its initial condition depends on the circuit's unknowns, so it fixes no DC value"
                    }
                }));
            }
            let mut wrap = None;
            let (parameter, transfer) = match site.kind {
                // The DC row holds the input's mean, at the rate of the
                // turns the solve fixes.
                PeriodicOperatorKind::WrappedIntegral => {
                    let (modulus, offset) = wraps
                        .iter()
                        .find(|(slot, _)| *slot == site.slot)
                        .and_then(|(_, wrap)| *wrap)
                        .filter(|(modulus, _)| *modulus > 0.0)
                        .ok_or_else(|| {
                            refuse(
                                "its modulus or offset reads more than constants and \
                                 parameters, or its modulus is not positive, so its phase has \
                                 no fixed number of turns per period",
                            )
                        })?;
                    wrap = Some(Wrap {
                        modulus,
                        offset,
                        rate: 0.0,
                    });
                    (None, HbOperatorTransfer::MeanFreeIntegral)
                }
                PeriodicOperatorKind::Integral if mean_free => {
                    (None, HbOperatorTransfer::MeanFreeIntegral)
                }
                PeriodicOperatorKind::Integral => {
                    let ic = record.initial_conditions[index]
                        .filter(|ic| ic.is_finite())
                        .ok_or_else(|| refuse("its initial condition was not evaluated"))?;
                    (Some(ic), HbOperatorTransfer::Integral)
                }
                PeriodicOperatorKind::Laplace => {
                    let filter = self
                        .framed
                        .device()
                        .laplace_filter(site.slot)
                        .cloned()
                        .ok_or_else(|| refuse("its filter is missing"))?;
                    filter.transfer_at(0.0).map_err(|_| {
                        refuse(
                            "its transfer has a pole at the origin, so its DC output is undefined",
                        )
                    })?;
                    (None, HbOperatorTransfer::Laplace(Box::new(filter)))
                }
                PeriodicOperatorKind::Delay => {
                    let delay = record.delays[index]
                        .filter(|delay| delay.is_finite() && *delay >= 0.0)
                        .ok_or_else(|| refuse("its delay is not a finite nonnegative time"))?;
                    (Some(delay), HbOperatorTransfer::Delay(delay))
                }
                PeriodicOperatorKind::Derivative => (None, HbOperatorTransfer::Derivative),
            };
            networks.push(HbOperatorNetwork {
                name: format!("{name}:{family}{}", site.slot),
                input,
                output,
                transfer,
            });
            self.operators.push(HbOperatorPorts {
                site,
                input,
                output,
                parameter,
                mean_free,
                wrap,
                label,
            });
        }
        Ok(networks)
    }

    /// Whether the instance has an `idtmod` site.
    pub(super) fn has_wrapped_phases(&self) -> bool {
        self.operators.iter().any(|ports| ports.wrap.is_some())
    }

    /// Each `idtmod` site, with the rate of its turns.
    pub(super) fn wrapped_phases(&self) -> impl Iterator<Item = WrappedPhase> + '_ {
        self.operators.iter().filter_map(|ports| {
            ports.wrap.map(|wrap| WrappedPhase {
                input: ports.input,
                output: ports.output,
                modulus: wrap.modulus,
                rate: wrap.rate,
                instance: self.name().to_owned(),
            })
        })
    }

    /// Where the solved orbit holds each operator site's output.
    pub(super) fn orbit_outputs(&self) -> impl Iterator<Item = RuntimeOrbitOutput> + '_ {
        self.operators.iter().map(|ports| RuntimeOrbitOutput {
            site: ports.site,
            row: ports.output,
            turn_rate: ports.wrap.map_or(0.0, |wrap| wrap.rate),
        })
    }

    /// The integral each operator site is handed at a sample at `time`: its
    /// output, plus an `idtmod`'s turns in the periodic solve.
    fn sample_outputs(&self, solution: &[Value], time: Value) -> Vec<Value> {
        self.operators
            .iter()
            .map(|ports| match ports.wrap {
                Some(wrap) if !self.operating_point => {
                    wrap.rate.mul_add(time, solution[ports.output])
                }
                _ => solution[ports.output],
            })
            .collect()
    }

    /// Evaluate at the sample at `time` from now on: the digital inputs it
    /// holds and, when the module reads it, its instant. Returns the forcing
    /// step whose inputs it holds.
    fn set_sample(&mut self, time: Value) -> Result<Option<usize>, HbError> {
        let mut held = None;
        if !self.forcing.is_empty() {
            let phase = (time * self.fundamental_hz).rem_euclid(1.0);
            let index = self
                .forcing
                .partition_point(|step| step.phase <= phase)
                .saturating_sub(1);
            let set = self.framed.set_controls(&self.forcing[index].controls);
            self.sampled(set)?;
            held = Some(index);
        }
        if self.reads_time {
            let set = self.framed.set_time(time);
            self.sampled(set)?;
        }
        Ok(held)
    }

    /// Fix each `idtmod` site's whole turns per period, `k`, from `waves`,
    /// every unknown's samples over `period` where the solve starts: the mean
    /// of the input the module computes at the samples, with each integral
    /// handed its output alone, times the period over the modulus, to the
    /// nearest whole turn. From the DC operating point that is the
    /// operating point's integrand; from a transient, the turns of its
    /// period.
    pub(super) fn fix_turns(&mut self, waves: &[Vec<Value>], period: Value) -> Result<(), HbError> {
        if !self.has_wrapped_phases() {
            return Ok(());
        }
        for ports in &mut self.operators {
            if let Some(wrap) = &mut ports.wrap {
                wrap.rate = 0.0;
            }
        }
        let count = waves.first().map_or(0, Vec::len);
        let mut sums = vec![0.0; self.operators.len()];
        let mut solution = vec![0.0; waves.len()];
        for sample in 0..count {
            for (value, wave) in solution.iter_mut().zip(waves) {
                *value = wave[sample];
            }
            let time = period * sample as Value / count as Value;
            self.set_sample(time)?;
            let outputs = self.sample_outputs(&solution, time);
            self.framed.set_outputs(&outputs, None);
            let sample = self.framed.current(&solution);
            self.sampled(sample)?;
            let record = self.sampled(self.framed.record())?;
            for (index, ports) in self.operators.iter().enumerate() {
                if ports.wrap.is_some() {
                    sums[index] += record.inputs[index].ok_or_else(|| {
                        HbError::InvalidCircuit(format!(
                            "harmonic balance cannot carry {} of Verilog-A device '{}': its \
                             input was not evaluated",
                            ports.label,
                            self.name()
                        ))
                    })?;
                }
            }
        }
        for (ports, sum) in self.operators.iter_mut().zip(sums) {
            if let Some(wrap) = &mut ports.wrap {
                let turns = (sum / count.max(1) as Value * period / wrap.modulus).round();
                wrap.rate = turns * wrap.modulus / period;
            }
        }
        Ok(())
    }

    /// Take each `idtmod` site's whole turns per period from a solved orbit
    /// an analysis linearizes about: its input's mean, the DC coefficient
    /// `input_mean` reads at the input's row, which the orbit's DC row holds
    /// at the rate of the turns.
    pub(super) fn adopt_turns(
        &mut self,
        input_mean: impl Fn(usize) -> Option<Value>,
        period: Value,
    ) -> Result<(), HbError> {
        let name = self.name().to_owned();
        for ports in &mut self.operators {
            if let Some(wrap) = &mut ports.wrap {
                let mean = input_mean(ports.input).ok_or_else(|| {
                    HbError::InvalidCircuit(format!(
                        "harmonic balance cannot carry {} of Verilog-A device '{name}': the \
                         orbit holds no value for its input",
                        ports.label
                    ))
                })?;
                let turns = (mean * period / wrap.modulus).round();
                wrap.rate = turns * wrap.modulus / period;
            }
        }
        Ok(())
    }

    /// Refuse an `idtmod` that drives the module's equations through a jump
    /// at its wrap. At each instant of the orbit where an integral crosses a
    /// whole number of moduli past its offset, the module's residual and
    /// charge with the wrapped value at its offset and at offset + modulus
    /// must agree within each row's own convergence test: `reltol` of the
    /// larger, plus the row's absolute tolerance, current on a node row and
    /// voltage on a branch row, and for a charge the charge whose
    /// displacement current at the fundamental is that tolerance. `at` gives
    /// every unknown at an instant of the period.
    pub(super) fn check_wrap_jumps(
        &mut self,
        at: &dyn Fn(Value) -> Vec<Value>,
        (period, samples): (Value, usize),
        (reltol, current_abstol, voltage_abstol): (Value, Value, Value),
        nodes: usize,
    ) -> Result<(), HbError> {
        if !self.has_wrapped_phases() {
            return Ok(());
        }
        let integral = |solution: &[Value], wrap: &Wrap, ports: &HbOperatorPorts, time: Value| {
            wrap.rate.mul_add(time, solution[ports.output])
        };
        let mut instants = Vec::new();
        for (index, ports) in self.operators.iter().enumerate() {
            let Some(wrap) = ports.wrap else {
                continue;
            };
            let turn = |time: Value| {
                ((integral(&at(time), &wrap, ports, time) - wrap.offset) / wrap.modulus).floor()
            };
            for sample in 0..samples {
                let (start, end) = (
                    period * sample as Value / samples as Value,
                    period * (sample + 1) as Value / samples as Value,
                );
                let (first, last) = (turn(start), turn(end));
                let (low, high) = (first.min(last), first.max(last));
                let mut level = low + 1.0;
                while level <= high {
                    let target = level.mul_add(wrap.modulus, wrap.offset);
                    let below = |time: Value| {
                        (integral(&at(time), &wrap, ports, time) < target) == (first < last)
                    };
                    let (mut lo, mut hi) = (start, end);
                    while hi - lo > Value::EPSILON * period {
                        let mid = 0.5 * (lo + hi);
                        if below(mid) {
                            lo = mid;
                        } else {
                            hi = mid;
                        }
                    }
                    instants.push((index, 0.5 * (lo + hi)));
                    level += 1.0;
                }
            }
        }
        let tolerances = RowTolerances {
            reltol,
            current: current_abstol,
            voltage: voltage_abstol,
            nodes,
        };
        for &(site, time) in &instants {
            let solution = at(time);
            self.set_sample(time)?;
            // Every other `idtmod` is handed its wrapped value, since the
            // instance reads what it is handed here.
            let mut outputs = self.sample_outputs(&solution, time);
            for (ports, output) in self.operators.iter().zip(&mut outputs) {
                if let Some(wrap) = ports.wrap {
                    *output = wrapped(*output, (wrap.modulus, wrap.offset)).map_err(|error| {
                        HbError::NonFiniteSample(format!(
                            "{} of Verilog-A device '{}': {error}",
                            ports.label,
                            self.name()
                        ))
                    })?;
                }
            }
            let Some(wrap) = self.operators[site].wrap else {
                continue;
            };
            outputs[site] = wrap.offset;
            let below = outputs.clone();
            outputs[site] = wrap.offset + wrap.modulus;
            let jumps = self
                .framed
                .tells_apart(&solution, (&below, &outputs), tolerances);
            if self.sampled(jumps)? {
                return Err(HbError::InvalidCircuit(format!(
                    "harmonic balance cannot carry {} of Verilog-A device '{}': the module's \
                     equations jump where its phase wraps, a sawtooth no spectrum holds. Feed \
                     its phase through a function that is continuous across the wrap, such as \
                     sin(2*pi*phase).",
                    self.operators[site].label,
                    self.name()
                )));
            }
        }
        Ok(())
    }

    /// An elapsed-time observation does not have a unique value on a
    /// lattice of independent phases.
    pub(super) fn requires_single_period(&self) -> bool {
        self.reads_time || !self.forcing.is_empty()
    }

    pub(super) fn integral_inputs(&self) -> impl Iterator<Item = (usize, &str)> {
        self.operators
            .iter()
            .filter(|ports| ports.site.kind == PeriodicOperatorKind::Integral)
            .map(|ports| (ports.input, ports.label.as_str()))
    }

    pub(super) fn name(&self) -> &str {
        &self.framed.device().name
    }

    /// Stamp the DC operating point that seeds the periodic solve, or the
    /// periodic solve itself. At the operating point a mean-free `idt`'s
    /// output row holds its output at its initial condition, with the
    /// condition's partials, the meaning LRM 2.4 section 4.5.4 gives the
    /// condition in DC; the solver's operating-point network stamps that
    /// row's output term.
    pub(super) fn set_operating_point(&mut self, operating_point: bool) {
        self.operating_point = operating_point;
    }

    /// Zero-based augmented MNA rows the instance stamps.
    pub(super) fn rows(&self) -> &[usize] {
        &self.rows
    }

    /// Refuse a module whose equations read `$abstime` other than
    /// periodically over `period`: at each quarter of the period, both
    /// probes' stamps at the zero state must be the same one period later.
    /// A ramp in time differs; a tone of the analysis's frequency does not.
    fn check_periodic_time(&mut self, unknowns: usize, period: Value) -> Result<(), HbError> {
        let zero = vec![0.0; unknowns];
        let mut stamps = |time: Value| -> Result<Vec<Value>, HbError> {
            let mut values = Vec::new();
            let set = self.framed.set_time(time);
            self.sampled(set)?;
            for probe in [self.framed.current(&zero), self.framed.companion(&zero)] {
                let probe = self.sampled(probe)?;
                values.extend(&probe.residual);
                values.extend(probe.summed().into_values());
            }
            Ok(values)
        };
        // One scale over every instant: at an instant where every entry
        // vanishes, what is left is rounding, not the module's equations.
        let mut pairs = Vec::with_capacity(4);
        for quarter in 0..4 {
            let time = Value::from(quarter) * period / 4.0;
            pairs.push((time, stamps(time)?, stamps(time + period)?));
        }
        let scale = pairs
            .iter()
            .flat_map(|(_, now, later)| now.iter().chain(later))
            .map(|value| value.abs())
            .fold(0.0, Value::max);
        for (time, now, later) in &pairs {
            let differs = now.len() != later.len()
                || now
                    .iter()
                    .zip(later)
                    .any(|(a, b)| (a - b).abs() > 1.0e-9 * scale + Value::MIN_POSITIVE);
            if differs {
                return Err(HbError::InvalidCircuit(format!(
                    "harmonic balance cannot sample Verilog-A device '{}' (module '{}'): it \
                     reads `$abstime`, and its equations at t = {time:e} s and one period of \
                     the analysis later differ, so they are not periodic over the analysis \
                     period",
                    self.name(),
                    self.framed.device().model_name()
                )));
            }
        }
        Ok(())
    }

    /// Stamp `F` and `Q - Q_ref` at one collocation sample at `time`, with
    /// their Jacobians, in the sampler's `-F` residual convention.
    pub(super) fn stamp_periodic_fq(
        &mut self,
        solution: &[Value],
        time: Value,
        f: &mut NativeStamp,
        q: &mut NativeStamp,
    ) -> Result<(), HbError> {
        let held = self.set_sample(time)?;
        let outputs = self.sample_outputs(solution, time);
        self.framed.set_outputs(&outputs, None);
        let current = self.framed.current(solution);
        let current = self.sampled(current)?;
        let companion = self.framed.companion(solution);
        let companion = self.sampled(companion)?;
        let correction = held.map_or(&[][..], |index| self.forcing[index].rhs.as_slice());
        let h = self.framed.interval();
        for &row in &self.rows {
            let charge = h * (companion.residual[row] - current.residual[row]);
            // Apply the independent correction to this same physical
            // term. Adding a separate term only when its value is nonzero
            // would change the sampler's term layout across digital edges.
            let (source, held_charge) = correction
                .binary_search_by_key(&row, |&(node, ..)| node)
                .map_or((0.0, 0.0), |index| {
                    let (_, current, charge) = correction[index];
                    (current, charge)
                });
            f.stamp_rhs(row + 1, -current.residual[row] - source);
            q.stamp_rhs(row + 1, -charge - held_charge);
        }
        for &(row, col, value) in &current.jacobian {
            f.stamp(row + 1, col + 1, value);
            q.stamp(row + 1, col + 1, -h * value);
        }
        for &(row, col, value) in &companion.jacobian {
            q.stamp(row + 1, col + 1, h * value);
        }
        if self.operators.is_empty() {
            return Ok(());
        }
        let record = self.sampled(self.framed.record())?;
        self.stamp_operator_rows(solution, &outputs, &record, (&current, &companion), f, q)
    }

    /// Stamp each operator's input row `u - x(v, y)`, an `idt`'s output row's
    /// initial condition, and the partials of the module's equations and of
    /// every input with respect to each output.
    fn stamp_operator_rows(
        &mut self,
        solution: &[Value],
        outputs: &[Value],
        record: &PeriodicOperatorRecord,
        held: (&Probe, &Probe),
        f: &mut NativeStamp,
        q: &mut NativeStamp,
    ) -> Result<(), HbError> {
        let name = self.name().to_owned();
        let h = self.framed.interval();
        let fail = |label: &str, reason: &str| {
            HbError::InvalidCircuit(format!(
                "harmonic balance cannot carry {label} of Verilog-A device '{name}': {reason}"
            ))
        };
        let inputs = self.framed.input_partials(record);
        for (index, ports) in self.operators.iter().enumerate() {
            if record.dependent_parameters[index] && !ports.mean_free {
                return Err(fail(
                    &ports.label,
                    if ports.wrap.is_some() {
                        "its modulus changes over the period"
                    } else {
                        "its initial condition or delay changes over the period"
                    },
                ));
            }
            let input = record.inputs[index]
                .ok_or_else(|| fail(&ports.label, "its input was not evaluated"))?;
            match ports.site.kind {
                PeriodicOperatorKind::Integral if ports.mean_free => {
                    if self.operating_point {
                        let ic = record.initial_conditions[index]
                            .filter(|ic| ic.is_finite())
                            .ok_or_else(|| {
                                fail(&ports.label, "its initial condition was not evaluated")
                            })?;
                        f.stamp_rhs(ports.output + 1, ic);
                        for (&(site, axis), &value) in &record.initial_condition_partials {
                            if site == index
                                && let Some(column) = self.framed.column(axis)
                            {
                                f.stamp(ports.output + 1, column + 1, -value);
                            }
                        }
                    }
                }
                PeriodicOperatorKind::Integral => {
                    let ic = record.initial_conditions[index];
                    if ic != ports.parameter {
                        return Err(fail(
                            &ports.label,
                            "its initial condition changes over the period",
                        ));
                    }
                    f.stamp_rhs(ports.output + 1, ports.parameter.unwrap_or(0.0));
                }
                PeriodicOperatorKind::Delay => {
                    if record.delays[index] != ports.parameter {
                        return Err(fail(&ports.label, "its delay changes over the period"));
                    }
                }
                // At the operating point the output is the initial
                // condition, as LRM 2.4 section 4.5.5 has it in DC; in the
                // periodic solve the input's mean is the rate of the turns.
                PeriodicOperatorKind::WrappedIntegral => {
                    let wrap = ports
                        .wrap
                        .ok_or_else(|| fail(&ports.label, "its wrap was not bound"))?;
                    if self.operating_point {
                        let ic = record.initial_conditions[index]
                            .filter(|ic| ic.is_finite())
                            .ok_or_else(|| {
                                fail(&ports.label, "its initial condition was not evaluated")
                            })?;
                        f.stamp_rhs(ports.output + 1, ic);
                    } else {
                        f.stamp_rhs(ports.output + 1, wrap.rate);
                    }
                }
                PeriodicOperatorKind::Laplace | PeriodicOperatorKind::Derivative => {}
            }
            f.stamp_rhs(ports.input + 1, input - solution[ports.input]);
            f.stamp(ports.input + 1, ports.input + 1, 1.0);
            for &InputPartial { column, value, .. } in &inputs[index] {
                f.stamp(ports.input + 1, column + 1, -value);
            }
        }
        let partials = self
            .framed
            .output_partials(solution, outputs, held, &inputs);
        let partials = self.sampled(partials)?;
        for (seed, partials) in partials.into_iter().enumerate() {
            let Some(OutputPartials { equations, inputs }) = partials else {
                // An `idtmod` whose input the model differentiates along no
                // axis at all reads no unknown: its own rows alone fix its
                // output, which no step moves after the first, and no
                // small-signal input moves at any frequency off DC. The
                // module's partials in that output enter no converged step,
                // so there are none to read back. Only the solve can then
                // tell whether its turns close and whether the circuit sees
                // its wrap, and those refusals name the cause.
                if self.operators[seed].wrap.is_some()
                    && !record.input_partials.keys().any(|&(site, _)| site == seed)
                {
                    continue;
                }
                let site = Some(self.operators[seed].site);
                let only_noise_reads_it = self
                    .framed
                    .device()
                    .noise_operators()
                    .iter()
                    .any(|operator| operator.periodic_site() == site && !operator.equations);
                return Err(fail(
                    &self.operators[seed].label,
                    if only_noise_reads_it {
                        "only the module's noise reads it, and harmonic balance carries an \
                         integral only where the module's equations read it"
                    } else {
                        "its input does not depend on any of the circuit's unknowns"
                    },
                ));
            };
            let output = self.operators[seed].output;
            for (&row, (conduction, companion)) in self.framed.equation_rows().iter().zip(equations)
            {
                f.stamp(row + 1, output + 1, conduction);
                q.stamp(row + 1, output + 1, h * (companion - conduction));
            }
            for (site, partial) in inputs {
                f.stamp(self.operators[site].input + 1, output + 1, -partial);
            }
        }
        Ok(())
    }
}
