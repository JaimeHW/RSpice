//! A runtime Verilog-A instance as a memoryless network of the circuit's
//! unknowns and its operators' outputs.
//!
//! A module's residual is `F(x, y) + dQ(x, y)/dt`, `y` the outputs of the
//! operators with state its frame holds
//! (see [`rspice_veriloga::vm::PeriodicOperatorRecord`]). A solver that
//! carries each `y` as an unknown of its own needs `F`, `Q`, each operator's
//! input `u(x, y)` and all their partials at a given `(x, y)`. The module's
//! own evaluation entry points supply them:
//!
//! * a stamp of a copy whose integration rule is inactive, so every `ddt`
//!   outside the frame evaluates to zero, is `F` and `∂F/∂x`;
//! * a Backward Euler stamp over an interval `h` of a second copy, whose
//!   accepted history was primed once at a reference state, is
//!   `F + (Q − Q_ref)/h` and `∂F/∂x + (∂Q/∂x)/h`;
//! * the frame's record of the first is every `u` and `∂u/∂x`;
//! * a pair of stamps that also seeds one output's tangent differs from them
//!   by the partials with respect to that output, of the equations and of
//!   every input. The derivative programs are linear in their tangents, so
//!   the difference is algebraically exact. The tangent runs along an unknown
//!   the operator's input reads, or, where only noise moves that input, along
//!   the noise.
//!
//! The two are separate copies because a copy whose rule turns active
//! promotes its current candidate into its history, as a transient does when
//! it starts from its operating point. Evaluation only writes candidate
//! state, so the primed history is never disturbed and no evaluation depends
//! on the ones before it.

use super::{VerilogADevice, VerilogADeviceCheckpoint};
use crate::Value;
use rspice_veriloga::vm::{
    IntegrationCoefficients, PeriodicOperatorAxis, PeriodicOperatorKind, PeriodicOperatorRecord,
    PeriodicOperatorSite, VerilogAEvaluationMode,
};
use std::collections::BTreeMap;
use std::fmt::Display;

/// The transient analysis code: `analysis("tran")` reads the same in both
/// copies, so the charge difference never sees an analysis predicate change.
const TRANSIENT_ANALYSIS: u8 = 2;

/// One stamp's residual over the solver's unknowns, `A·x − z` of the
/// companion `A·x_new = z` it linearizes, and its Jacobian entries `A`, each
/// a zero-based row, column and value.
#[derive(Debug, Clone)]
pub(crate) struct Probe {
    pub(crate) residual: Vec<Value>,
    pub(crate) jacobian: Vec<(usize, usize, Value)>,
}

impl Probe {
    /// The Jacobian's entries summed by location.
    pub(crate) fn summed(&self) -> BTreeMap<(usize, usize), Value> {
        let mut sums = BTreeMap::new();
        for &(row, col, value) in &self.jacobian {
            *sums.entry((row, col)).or_insert(0.0) += value;
        }
        sums
    }
}

/// The partial of an operator's input along one model axis, at the solver
/// column the axis maps to.
#[derive(Debug, Clone, Copy)]
pub(crate) struct InputPartial {
    axis: PeriodicOperatorAxis,
    pub(crate) column: usize,
    pub(crate) value: Value,
}

/// The partials with respect to one operator's output.
#[derive(Debug, Clone)]
pub(crate) struct OutputPartials {
    /// Of each row of [`FramedInstance::equation_rows`]: `∂F/∂y`, and
    /// `∂F/∂y + (∂Q/∂y)/h`.
    pub(crate) equations: Vec<(Value, Value)>,
    /// Of each operator's input that reads this output.
    pub(crate) inputs: Vec<(usize, Value)>,
}

/// What an evaluation of a framed instance failed on.
#[derive(Debug, Clone)]
pub(crate) enum FramedError {
    /// Preparing the copies: the phase, and why.
    Setup(&'static str, String),
    /// A digital input.
    Control(String),
    /// A stamp.
    Stamp(String),
    /// Setting the instant, in seconds.
    Time(Value, String),
    /// The frame is gone.
    LostFrame,
}

impl Display for FramedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Setup(phase, error) => write!(f, "{phase} failed: {error}"),
            Self::Control(error) => write!(f, "a digital input failed: {error}"),
            Self::Stamp(error) => write!(f, "{error}"),
            Self::Time(time, error) => write!(f, "at t = {time:e} s: {error}"),
            Self::LostFrame => write!(f, "its operator-state frame is gone"),
        }
    }
}

/// How far a module's equations may move for a solver not to see it:
/// `reltol` of the larger value plus the row's absolute tolerance, the
/// current one on the first `nodes` rows and the voltage one after them.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RowTolerances {
    pub(crate) reltol: Value,
    pub(crate) current: Value,
    pub(crate) voltage: Value,
    pub(crate) nodes: usize,
}

/// See the module notes.
#[derive(Debug, Clone)]
pub(crate) struct FramedInstance {
    /// The copy with an inactive integration rule: `F` and `∂F/∂x`.
    static_probe: VerilogADevice,
    /// The copy integrating by Backward Euler over `interval` from accepted
    /// history that holds `Q_ref`.
    charge_probe: VerilogADevice,
    interval: Value,
    /// The operators the frame holds, `device.periodic_operator_sites()`.
    sites: usize,
    /// Zero-based rows of the module's own equations, sorted.
    equation_rows: Vec<usize>,
}

impl FramedInstance {
    /// Frame every operator with state of `device`, begin a transient
    /// analysis on two copies with the digital inputs `controls`, and accept
    /// one point of the charge copy at the zero state over `unknowns`
    /// unknowns, which becomes the reference charge.
    pub(crate) fn try_new(
        mut device: VerilogADevice,
        interval: Value,
        unknowns: usize,
        controls: &[(usize, Value)],
    ) -> Result<Self, FramedError> {
        let setup = |phase| move |error: &dyn Display| FramedError::Setup(phase, error.to_string());
        let companion = IntegrationCoefficients::backward_euler(interval)
            .map_err(|error| setup("charge-probe setup")(&error))?;
        let sites = device.periodic_operator_sites();
        if !sites.is_empty() {
            device
                .try_install_periodic_operator_frame(&sites)
                .map_err(|error| setup("operator-state setup")(&error))?;
            device.set_periodic_operator_outputs(&vec![0.0; sites.len()], None);
        }
        let mut static_probe = device.clone();
        static_probe
            .try_begin_analysis(TRANSIENT_ANALYSIS)
            .and_then(|()| {
                static_probe.try_set_integration_coefficients(IntegrationCoefficients::inactive())
            })
            .map_err(|error| setup("static-probe setup")(&error))?;
        let mut charge_probe = device;
        charge_probe
            .try_begin_analysis(TRANSIENT_ANALYSIS)
            .and_then(|()| charge_probe.try_set_integration_coefficients(companion))
            .map_err(|error| setup("charge-probe setup")(&error))?;
        let mut framed = Self {
            static_probe,
            charge_probe,
            interval,
            sites: sites.len(),
            equation_rows: Vec::new(),
        };
        framed.set_controls(controls)?;
        let mut rows = Vec::new();
        let mut rhs_rows = Vec::new();
        let charge_probe = &mut framed.charge_probe;
        charge_probe
            .try_stamp_with_mode(
                &vec![0.0; unknowns],
                |row, _, _| rows.push(row),
                |row, _| rhs_rows.push(row),
                VerilogAEvaluationMode::StaticProbe,
            )
            .and_then(|()| charge_probe.try_advance_state())
            .map_err(|error| setup("reference charge")(&error))?;
        rows.extend(rhs_rows);
        rows.extend(
            charge_probe
                .mapped_jacobian_locations()
                .into_iter()
                .flatten()
                .chain(charge_probe.mapped_branch_incidence())
                .filter_map(|(row, _)| row),
        );
        rows.extend(
            charge_probe
                .mapped_rhs_rows()
                .into_iter()
                .flatten()
                .map(|(row, _)| row),
        );
        rows.sort_unstable();
        rows.dedup();
        framed.equation_rows = rows;
        Ok(framed)
    }

    /// The instance, as its last stamp of `F` left it.
    pub(crate) fn device(&self) -> &VerilogADevice {
        &self.static_probe
    }

    /// `h`, the interval the charge is read over.
    pub(crate) fn interval(&self) -> Value {
        self.interval
    }

    /// Zero-based rows of the module's own equations, sorted.
    pub(crate) fn equation_rows(&self) -> &[usize] {
        &self.equation_rows
    }

    /// `site`'s operator as the module wrote it, and where.
    pub(crate) fn label(&self, site: PeriodicOperatorSite) -> String {
        let family = operator_family(site.kind);
        match self.device().analog_operator_origin(family, site.slot) {
            Some(origin) => match origin.location() {
                Some(location) => format!("`{}` at {location}", origin.operator),
                None => format!("`{}`", origin.operator),
            },
            None if site.kind == PeriodicOperatorKind::Laplace => "`laplace_*`".to_owned(),
            None if site.kind == PeriodicOperatorKind::Sampled => "`zi_*`".to_owned(),
            None => format!("`{family}`"),
        }
    }

    /// Hold each digital input `(slot, value)`.
    pub(crate) fn set_controls(&mut self, controls: &[(usize, Value)]) -> Result<(), FramedError> {
        for probe in [&mut self.static_probe, &mut self.charge_probe] {
            for &(slot, value) in controls {
                probe
                    .sample_discrete_state(slot, value)
                    .map_err(|error| FramedError::Control(error.to_string()))?;
            }
        }
        Ok(())
    }

    /// Hold each variable `(slot, value)` that the module keeps from one
    /// accepted point to the next.
    pub(crate) fn hold_variables(&mut self, held: &[(usize, Value)]) -> Result<(), FramedError> {
        let hold = |checkpoint: &mut VerilogADeviceCheckpoint| {
            for &(slot, value) in held {
                if let Some(variable) = checkpoint.accepted.variables.get_mut(slot) {
                    *variable = value;
                }
            }
        };
        Self::edit_accepted(
            &mut self.static_probe,
            IntegrationCoefficients::inactive(),
            hold,
        )?;
        let companion = self.charge_probe.integration_coefficients().0;
        Self::edit_accepted(&mut self.charge_probe, companion, hold)
    }

    /// Change what `probe` holds accepted, on the same companion `rule`: a
    /// restore leaves an instance on none.
    fn edit_accepted(
        probe: &mut VerilogADevice,
        rule: IntegrationCoefficients,
        edit: impl Fn(&mut VerilogADeviceCheckpoint),
    ) -> Result<(), FramedError> {
        let failed = |error: &dyn Display| FramedError::Setup("state setup", error.to_string());
        let mut checkpoint = probe.checkpoint_state().map_err(|error| failed(&error))?;
        edit(&mut checkpoint);
        probe
            .validate_checkpoint_state(&checkpoint)
            .map_err(|error| failed(&error))?;
        probe.apply_validated_checkpoint_state(&checkpoint);
        probe
            .try_set_integration_coefficients(rule)
            .map_err(|error| failed(&error))
    }

    /// For each `ddt` state slot of `slots`, the charge that a unit of it
    /// puts on each of [`Self::equation_rows`]: the companion's current falls
    /// by that charge over `h` for a unit more of the slot's accepted value,
    /// read at `solution` with the operators at `outputs`.
    pub(crate) fn charge_weights(
        &self,
        slots: &[usize],
        solution: &[Value],
        outputs: &[Value],
    ) -> Result<Vec<Vec<Value>>, FramedError> {
        let companion = self.charge_probe.integration_coefficients().0;
        let accepted = self.accepted_at(solution, outputs)?;
        let residual = |raised: Option<usize>| -> Result<Vec<Value>, FramedError> {
            let mut probe = accepted.clone();
            Self::edit_accepted(&mut probe, companion, |checkpoint| {
                if let Some(value) =
                    raised.and_then(|slot| checkpoint.accepted.state_values_prev.get_mut(slot))
                {
                    *value += 1.0;
                }
            })?;
            Ok(Self::probe(&mut probe, solution)?.residual)
        };
        let rest = residual(None)?;
        slots
            .iter()
            .map(|&slot| {
                let raised = residual(Some(slot))?;
                Ok(self
                    .equation_rows
                    .iter()
                    .map(|&row| self.interval * (rest[row] - raised[row]))
                    .collect())
            })
            .collect()
    }

    /// Every state slot's value at `solution` with the operators at
    /// `outputs`: a `ddt`'s is its own charge there.
    pub(crate) fn slot_values(
        &self,
        solution: &[Value],
        outputs: &[Value],
    ) -> Result<Vec<Value>, FramedError> {
        self.accepted_at(solution, outputs)?
            .checkpoint_state()
            .map(|checkpoint| checkpoint.accepted.state_values_prev)
            .map_err(|error| FramedError::Stamp(error.to_string()))
    }

    /// The charge copy with `solution` and the operators' `outputs` accepted.
    fn accepted_at(
        &self,
        solution: &[Value],
        outputs: &[Value],
    ) -> Result<VerilogADevice, FramedError> {
        let mut probe = self.charge_probe.clone();
        probe.set_periodic_operator_outputs(outputs, None);
        Self::probe(&mut probe, solution)?;
        probe
            .try_advance_state()
            .map_err(|error| FramedError::Stamp(error.to_string()))?;
        Ok(probe)
    }

    /// Evaluate at `time` from now on.
    pub(crate) fn set_time(&mut self, time: Value) -> Result<(), FramedError> {
        for probe in [&mut self.static_probe, &mut self.charge_probe] {
            probe
                .try_set_time(time)
                .map_err(|error| FramedError::Time(time, error.to_string()))?;
        }
        Ok(())
    }

    /// Hold every operator at `outputs`, with the tangent of the one `seeded`
    /// names along the axes its input runs along.
    pub(crate) fn set_outputs(&mut self, outputs: &[Value], seeded: Option<usize>) {
        for probe in [&mut self.static_probe, &mut self.charge_probe] {
            probe.set_periodic_operator_outputs(outputs, seeded);
        }
    }

    /// `F` and `∂F/∂x` at `solution`.
    pub(crate) fn current(&mut self, solution: &[Value]) -> Result<Probe, FramedError> {
        Self::probe(&mut self.static_probe, solution)
    }

    /// `F + (Q − Q_ref)/h` and `∂F/∂x + (∂Q/∂x)/h` at `solution`.
    pub(crate) fn companion(&mut self, solution: &[Value]) -> Result<Probe, FramedError> {
        Self::probe(&mut self.charge_probe, solution)
    }

    fn probe(device: &mut VerilogADevice, solution: &[Value]) -> Result<Probe, FramedError> {
        let mut jacobian = Vec::new();
        let mut rhs = Vec::new();
        device
            .try_stamp_with_mode(
                solution,
                |row, col, value| jacobian.push((row, col, value)),
                |row, value| rhs.push((row, value)),
                VerilogAEvaluationMode::StaticProbe,
            )
            .map_err(|error| FramedError::Stamp(error.to_string()))?;
        let mut residual = vec![0.0; solution.len()];
        for &(row, col, value) in &jacobian {
            residual[row] += value * solution[col];
        }
        for &(row, value) in &rhs {
            residual[row] -= value;
        }
        Ok(Probe { residual, jacobian })
    }

    /// What the operators saw in the last [`Self::current`]; nothing for an
    /// instance that has none.
    pub(crate) fn record(&self) -> Result<PeriodicOperatorRecord, FramedError> {
        if self.sites == 0 {
            return Ok(PeriodicOperatorRecord::default());
        }
        self.static_probe
            .periodic_operator_record()
            .cloned()
            .ok_or(FramedError::LostFrame)
    }

    /// The solver column a model axis maps to.
    pub(crate) fn column(&self, axis: PeriodicOperatorAxis) -> Option<usize> {
        self.static_probe.periodic_operator_axis_index(axis)
    }

    /// Each operator's input partials along the solver's columns.
    pub(crate) fn input_partials(&self, record: &PeriodicOperatorRecord) -> Vec<Vec<InputPartial>> {
        let mut partials = vec![Vec::new(); self.sites];
        for (&(site, axis), &value) in &record.input_partials {
            if let Some(column) = self.column(axis) {
                partials[site].push(InputPartial {
                    axis,
                    column,
                    value,
                });
            }
        }
        partials
    }

    /// The partials with respect to every operator's output at `solution` and
    /// `outputs`, where `held` is [`Self::current`] and [`Self::companion`]
    /// there and `inputs` their [`Self::input_partials`]. `None` for an
    /// operator whose input neither runs along a column of the solver's nor
    /// moves with noise, which leaves nothing to read a seeded tangent back
    /// along.
    pub(crate) fn output_partials(
        &mut self,
        solution: &[Value],
        outputs: &[Value],
        held: (&Probe, &Probe),
        inputs: &[Vec<InputPartial>],
    ) -> Result<Vec<Option<OutputPartials>>, FramedError> {
        let (current, companion) = (held.0.summed(), held.1.summed());
        let mut partials = Vec::with_capacity(self.sites);
        for seeded in 0..self.sites {
            let Some(&InputPartial { column, .. }) = inputs[seeded].first() else {
                partials.push(self.partials_along_noise(solution, outputs, seeded));
                continue;
            };
            // Every model axis the seeded operator's derivative ran along
            // adds its tangent to the solver column it maps to.
            let multiplicity = inputs[seeded]
                .iter()
                .filter(|other| other.column == column)
                .count() as Value;
            self.set_outputs(outputs, Some(seeded));
            let seeded_current = self.current(solution)?.summed();
            let seeded_companion = self.companion(solution)?.summed();
            let record = self.record()?;
            let difference = |seeded: &BTreeMap<(usize, usize), Value>,
                              held: &BTreeMap<(usize, usize), Value>,
                              row: usize| {
                (seeded.get(&(row, column)).copied().unwrap_or(0.0)
                    - held.get(&(row, column)).copied().unwrap_or(0.0))
                    / multiplicity
            };
            let equations = self
                .equation_rows
                .iter()
                .map(|&row| {
                    (
                        difference(&seeded_current, &current, row),
                        difference(&seeded_companion, &companion, row),
                    )
                })
                .collect();
            // An operator's input reads this output along a model axis both
            // inputs' derivatives ran along.
            let inputs = inputs
                .iter()
                .enumerate()
                .filter_map(|(site, partials)| {
                    let along = partials.iter().find(|partial| {
                        inputs[seeded].iter().any(|run| run.axis == partial.axis)
                    })?;
                    let value = record.input_partials.get(&(site, along.axis))?;
                    Some((site, value - along.value))
                })
                .collect();
            partials.push(Some(OutputPartials { equations, inputs }));
        }
        self.set_outputs(outputs, None);
        Ok(partials)
    }

    /// The partials with respect to the output of `seeded`, whose input runs
    /// along no unknown, read along noise that moves it.
    ///
    /// `None` also where the noise cannot be read: no unknown moves the
    /// output, so only the instance's noise needs the partials, and measuring
    /// that runs the same gains and reports the failure.
    fn partials_along_noise(
        &self,
        solution: &[Value],
        outputs: &[Value],
        seeded: usize,
    ) -> Option<OutputPartials> {
        if !self.static_probe.has_grouped_noise_processes() {
            return None;
        }
        // The measurement leaves a noise analysis's state behind.
        let mut probe = self.static_probe.clone();
        let moved = probe
            .try_periodic_output_partials(solution, outputs, seeded)
            .ok()??;
        let mut equations = vec![(0.0, 0.0); self.equation_rows.len()];
        for (row, conduction, charge) in moved.equations {
            let place = self.equation_rows.binary_search(&row).ok()?;
            equations[place].0 += conduction;
            equations[place].1 += conduction + charge / self.interval;
        }
        Some(OutputPartials {
            equations,
            inputs: moved.inputs,
        })
    }

    /// Whether the module's equations tell the outputs `one` from `other` at
    /// `solution`: a residual or a charge that moves by more than its row's
    /// tolerance, a charge's being the charge that carries the residual's
    /// over the interval. Every output is read as given, an `idtmod`'s
    /// already wrapped.
    pub(crate) fn tells_apart(
        &mut self,
        solution: &[Value],
        (one, other): (&[Value], &[Value]),
        tolerances: RowTolerances,
    ) -> Result<bool, FramedError> {
        self.set_wrapping(false);
        let sides = self
            .residual_and_charge(solution, one)
            .and_then(|one| Ok((one, self.residual_and_charge(solution, other)?)));
        self.set_wrapping(true);
        let ((current_a, charge_a), (current_b, charge_b)) = sides?;
        let h = self.interval;
        Ok(self.equation_rows.iter().any(|&row| {
            let abstol = if row < tolerances.nodes {
                tolerances.current
            } else {
                tolerances.voltage
            };
            let apart = |a: Value, b: Value, floor: Value| {
                (a - b).abs() > tolerances.reltol * a.abs().max(b.abs()) + floor
            };
            apart(current_a[row], current_b[row], abstol)
                || apart(charge_a[row], charge_b[row], h * abstol)
        }))
    }

    /// Whether an `idtmod` wraps the integral it is handed.
    fn set_wrapping(&mut self, wrapping: bool) {
        for probe in [&mut self.static_probe, &mut self.charge_probe] {
            probe.set_periodic_operator_wrapping(wrapping);
        }
    }

    /// `F` and `Q − Q_ref` at `solution` and `outputs`.
    fn residual_and_charge(
        &mut self,
        solution: &[Value],
        outputs: &[Value],
    ) -> Result<(Vec<Value>, Vec<Value>), FramedError> {
        self.set_outputs(outputs, None);
        let residual = self.current(solution)?.residual;
        let companion = self.companion(solution)?.residual;
        let charge = companion
            .iter()
            .zip(&residual)
            .map(|(combined, current)| self.interval * (combined - current))
            .collect();
        Ok((residual, charge))
    }
}

/// The canonical name of the family `kind`'s state is numbered in.
pub(crate) fn operator_family(kind: PeriodicOperatorKind) -> &'static str {
    match kind {
        PeriodicOperatorKind::Integral => "idt",
        PeriodicOperatorKind::Laplace => "laplace",
        PeriodicOperatorKind::Delay => "absdelay",
        PeriodicOperatorKind::Derivative => "ddt",
        PeriodicOperatorKind::WrappedIntegral => "idtmod",
        PeriodicOperatorKind::Sampled => "zi",
    }
}

/// `value` wrapped into the modulus past `offset`, as an `idtmod` returns it.
pub(crate) fn wrapped(value: Value, (modulus, offset): (Value, Value)) -> Result<Value, String> {
    rspice_veriloga_runtime::arithmetic::IdtModOrigin::ZERO
        .wrapped_value(value, modulus, offset)
        .map_err(|error| error.to_string())
}
