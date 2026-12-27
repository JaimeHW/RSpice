use super::*;
use crate::device::MatrixStamper;

fn branch(stamp: &mut EventStamp, state: &[Value], p: usize, n: usize, coefficient: Value) {
    let current = sum([
        (voltage(state, p), coefficient),
        (voltage(state, n), -coefficient),
    ]
    .into_iter())
    .unwrap_or(Value::NAN);
    for (row, sign) in [(p, 1.0), (n, -1.0)] {
        stamp.stamp_rhs(row, -sign * current);
        stamp.stamp(row, p, sign * coefficient);
        stamp.stamp(row, n, -sign * coefficient);
    }
}

fn current_port(stamp: &mut EventStamp, state: &[Value], p: usize, n: usize, column: usize) {
    for (row, sign) in [(p, 1.0), (n, -1.0)] {
        stamp.stamp_rhs(row, -sign * state[column]);
        stamp.stamp(row, column + 1, sign);
    }
}

impl PreparedEventCircuit<'_> {
    pub(in crate::engine::transient) fn sample(
        &mut self,
        time: Value,
        source_side: SourceTimeSide,
        state: &[Value],
        delayed: &[Option<DelayedCurrent>],
        options: &EventOptions,
        abort: &dyn AbortSignal,
    ) -> Result<EventSample> {
        let retained = self.retained_structure_values();
        with_retained_values(options, retained, |bounded| {
            self.sample_inner(time, source_side, state, delayed, bounded, abort)
        })
    }

    fn sample_inner(
        &mut self,
        time: Value,
        source_side: SourceTimeSide,
        state: &[Value],
        delayed: &[Option<DelayedCurrent>],
        options: &EventOptions,
        abort: &dyn AbortSignal,
    ) -> Result<EventSample> {
        check_abort(abort)?;
        options.validate()?;
        ResourceLimitError::ensure(
            ResourceKind::MatrixUnknowns,
            state.len(),
            options.limits.max_matrix_unknowns,
        )?;
        require_event_side(source_side)?;
        self.validate_state(state)?;
        if !time.is_finite() || time < 0.0 || delayed.len() != self.models.len() {
            return Err(error("invalid event time or GP history population"));
        }
        let mut sample = EventSample::new(state.len(), options)?;
        let nodes = self.circuit.num_nodes();
        // Match ordinary transient F exactly: authored RSHUNT and the
        // solver's conditioning floor are distinct retained owners.
        for index in 0..nodes {
            if index.is_multiple_of(64) {
                check_abort(abort)?;
            }
            if !self.circuit.is_non_electrical_state_matrix_index(index) {
                let physical = if self.circuit.has_global_shunt_at(index) {
                    self.circuit.global_shunt_conductance()
                } else {
                    0.0
                };
                let floor = if self.circuit.receives_nodal_gmin(index) {
                    options.nodal_gmin
                } else {
                    0.0
                };
                let shunt = sum([(physical, 1.0), (floor, 1.0)].into_iter())?;
                if shunt != 0.0 {
                    branch(&mut sample.f, state, index + 1, 0, shunt);
                }
            }
        }
        // At zero nodal floor the ordinary transient still retains a
        // reference on each free component. Its event equations need
        // that same reference for the common mode.
        if options.nodal_gmin == 0. && self.circuit.settled_node_gmin != 0. {
            for &row in &self.circuit.dc_floor_held_nodes {
                check_abort(abort)?;
                branch(
                    &mut sample.f,
                    state,
                    row + 1,
                    0,
                    self.circuit.settled_node_gmin,
                );
            }
        }
        for (index, stamp) in self.circuit.resistors.stamps.iter().enumerate() {
            if index % 64 == 0 {
                check_abort(abort)?;
            }
            branch(
                &mut sample.f,
                state,
                stamp.pp.row,
                stamp.nn.row,
                self.circuit.resistors.conductances[index],
            );
        }
        for index in 0..self.circuit.vccs.len() {
            if index.is_multiple_of(64) {
                check_abort(abort)?;
            }
            let source = &self.circuit.vccs;
            source
                .stamp_physical_current(
                    index,
                    voltage(state, source.ctrl_pos[index]),
                    voltage(state, source.ctrl_neg[index]),
                    &mut sample.f,
                )
                .map_err(|failure| error(format!("VCCS '{}': {failure:?}", source.names[index])))?;
        }
        for index in 0..self.circuit.cccs.len() {
            check_abort(abort)?;
            let source = &self.circuit.cccs;
            let column = nodes + source.ctrl_branch[index] - 1;
            // Ideal-source currents have independent impulse and finite
            // coefficients in the prepared incidence. Other controlling MNA
            // currents remain ordinary constitutive coordinates here.
            if !self
                .current_structure
                .as_ref()
                .is_some_and(|basis| basis.source_columns[column])
            {
                source
                    .stamp_physical_current(index, state[column], nodes, &mut sample.f)
                    .map_err(|failure| {
                        error(format!("CCCS '{}': {failure:?}", source.names[index]))
                    })?;
            }
        }
        let line_side = match source_side {
            SourceTimeSide::LeftLimit => crate::device::TransmissionLineTimeSide::Incoming,
            SourceTimeSide::RightLimit => crate::device::TransmissionLineTimeSide::Outgoing,
            SourceTimeSide::Published => unreachable!("validated physical event side"),
        };
        for line in &self.circuit.tlines {
            check_abort(abort)?;
            if !line.history_reaches(time) {
                return Err(error(format!(
                    "transmission line '{}': physical event exceeds its accepted delay history",
                    line.name
                )));
            }
            for (p, n, forward) in [
                (line.node1_pos, line.node1_neg, false),
                (line.node2_pos, line.node2_neg, true),
            ] {
                let conductance = line.conductance();
                branch(&mut sample.f, state, p, n, conductance);
                let forcing = conductance * line.lossless_wave_on_side(time, forward, line_side);
                let forcing_rate = conductance
                    * line
                        .lossless_wave_slope_on_side(time, forward, line_side)
                        .map_err(error)?;
                for (row, sign) in [(p, 1.0), (n, -1.0)] {
                    sample.f.stamp_rhs(row, sign * forcing);
                    if row != 0 {
                        sample.f_time[row - 1] = sample.f.add_time_partial(
                            row - 1,
                            sample.f_time[row - 1],
                            -sign * forcing_rate,
                        )?;
                    }
                }
            }
        }
        for (index, stamp) in self.circuit.capacitors.stamps.iter().enumerate() {
            if index % 64 == 0 {
                check_abort(abort)?;
            }
            let p = stamp.pp.row;
            let n = stamp.nn.row;
            let [c, dc_dt] = self.capacitor_values(index, time, options, abort)?;
            let q_time =
                sum([(voltage(state, p), dc_dt), (voltage(state, n), -dc_dt)].into_iter())?;
            if let Some(ordinal) = self.circuit.capacitors.ic_branch_indices[index] {
                let row = nodes + ordinal;
                if self.equations[ordinal - 1].is_none() {
                    // The linear descriptor retains the complete F matrix.
                    // The nonlinear event topology instead owns this current
                    // as an independent impulse/finite-current coordinate.
                    current_port(&mut sample.f, state, p, n, row - 1);
                    sample.f.stamp(row, row, 1.0);
                    sample.f.stamp_rhs(row, -state[row - 1]);
                }
                sample.q_time[row - 1] =
                    sample
                        .q
                        .add_time_partial(row - 1, sample.q_time[row - 1], -q_time)?;
                sample.q.stamp(row, p, -c);
                sample.q.stamp(row, n, c);
                sample.q.stamp_rhs(
                    row,
                    sum([(voltage(state, p), c), (voltage(state, n), -c)].into_iter())?,
                );
            } else {
                branch(&mut sample.q, state, p, n, c);
                for (row, sign) in [(p, 1.0), (n, -1.0)] {
                    if row != 0 {
                        sample.q_time[row - 1] = sample.q.add_time_partial(
                            row - 1,
                            sample.q_time[row - 1],
                            sign * q_time,
                        )?;
                    }
                }
            }
        }
        let rb = &self.circuit.resistor_branches;
        let l = &self.circuit.inductors;
        for (magnetic, count) in [(false, rb.len()), (true, l.len())] {
            for index in 0..count {
                if index % 64 == 0 {
                    check_abort(abort)?;
                }
                let (p, n, column, value) = if magnetic {
                    (
                        l.node_pos[index],
                        l.node_neg[index],
                        nodes + l.branch_indices[index] - 1,
                        l.inductances[index],
                    )
                } else {
                    (
                        rb.node_pos[index],
                        rb.node_neg[index],
                        nodes + rb.branch_indices[index] - 1,
                        rb.resistances[index],
                    )
                };
                if value == 0.0 {
                    continue;
                } // Owned as an ideal zero-voltage branch.
                current_port(&mut sample.f, state, p, n, column);
                sample.f.stamp(column + 1, p, 1.0);
                sample.f.stamp(column + 1, n, -1.0);
                sample.f.stamp_rhs(
                    column + 1,
                    -sum([(voltage(state, p), 1.0), (voltage(state, n), -1.0)].into_iter())?,
                );
                let target = if magnetic {
                    &mut sample.q
                } else {
                    &mut sample.f
                };
                target.stamp(column + 1, column + 1, -value);
                target.stamp_rhs(column + 1, value * state[column]);
            }
        }
        for pair in &self.circuit.coupled_inductor_pairs {
            check_abort(abort)?;
            let a = nodes + pair.branch1_ordinal;
            let b = nodes + pair.branch2_ordinal;
            sample.q.stamp(a, b, -pair.device.m);
            sample.q.stamp(b, a, -pair.device.m);
            sample.q.stamp_rhs(a, pair.device.m * state[b - 1]);
            sample.q.stamp_rhs(b, pair.device.m * state[a - 1]);
        }
        let currents = &self.circuit.current_sources;
        for index in 0..currents.len() {
            if index % 64 == 0 {
                check_abort(abort)?;
            }
            let value = currents.value_at_time_on_side(index, time, source_side);
            let clock =
                self.source_slope_clock(PhysicalSourceOwner::Current(index), time, source_side);
            let slope = currents
                .time_derivative_at_on_side(index, clock, 1, source_side)
                .ok_or_else(|| {
                    error(format!(
                        "source '{}' has no regular current slope",
                        currents.names[index]
                    ))
                })?;
            for (row, sign) in [
                (currents.node_pos[index], 1.0),
                (currents.node_neg[index], -1.0),
            ] {
                sample.f.stamp_rhs(row, -sign * value);
                if row != 0 {
                    sample.f_time[row - 1] =
                        sample
                            .f
                            .add_time_partial(row - 1, sample.f_time[row - 1], sign * slope)?;
                }
            }
        }
        for source in &self.circuit.behavioral_sources.current_sources {
            let (value, slope, partials) = if source.physical_time_program().is_some() {
                let [value, slope] = self.behavioral_time_values(
                    &source.name,
                    source.physical_time_program(),
                    time,
                    options,
                    abort,
                )?;
                (value, slope, Vec::new())
            } else {
                let sample = self.behavioral_sample(&source.name, time, options, |available| {
                    source.physical_sample(state, time, available, abort)
                })?;
                (sample.value, sample.time_partial, sample.partials)
            };
            for (row, sign) in [(source.node_pos, 1.0), (source.node_neg, -1.0)] {
                sample.f.stamp_rhs(row, -sign * value);
                for &(column, partial) in &partials {
                    sample.f.stamp(row, column + 1, sign * partial);
                }
                if row != 0 {
                    // Preserve numeric-domain failures for Newton backtracking.
                    // Stamp/index/quota faults still remain independently visible.
                    sample.f_time[row - 1] = sample
                        .f
                        .add_time_partial(row - 1, sample.f_time[row - 1], sign * slope)
                        .unwrap_or(Value::NAN);
                }
            }
        }
        for source in &self.circuit.behavioral_sources.voltage_sources {
            if source.physical_time_program().is_some() {
                continue; // Prescribed voltage equations belong to the topology.
            }
            let physical = self.behavioral_sample(&source.name, time, options, |available| {
                source.physical_sample(state, time, available, abort)
            })?;
            let row = nodes + source.branch_ordinal;
            // Keep each term's scale for the nonlinear voltage residual audit.
            sample.f.stamp_rhs(row, -voltage(state, source.node_pos));
            sample.f.stamp_rhs(row, voltage(state, source.node_neg));
            sample.f.stamp_rhs(row, physical.value);
            sample.f.stamp(row, source.node_pos, 1.0);
            sample.f.stamp(row, source.node_neg, -1.0);
            for (column, partial) in physical.partials {
                sample.f.stamp(row, column + 1, -partial);
            }
            sample.f_time[row - 1] = -physical.time_partial;
        }
        for diode in &self.circuit.diodes.devices {
            check_abort(abort)?;
            let p = diode.node_anode;
            let n = diode.node_cathode;
            let vd = voltage(state, p) - voltage(state, n);
            let (current, conductance) = diode.stamped_current_and_conductance(vd);
            let (charge, capacitance) = diode.junction_charge_and_capacitance(vd);
            for (stamp, value, slope) in [
                (&mut sample.f, current, conductance),
                (&mut sample.q, charge, capacitance),
            ] {
                for (row, sign) in [(p, 1.0), (n, -1.0)] {
                    stamp.stamp_rhs(row, -sign * value);
                    stamp.stamp(row, p, sign * slope);
                    stamp.stamp(row, n, -sign * slope);
                }
            }
        }
        for (index, (model, delayed)) in self.models.iter_mut().zip(delayed).enumerate() {
            check_abort(abort)?;
            model.stamp_periodic_fq_with_forward_limit(
                state,
                &mut sample.f,
                &mut sample.q,
                source_side == SourceTimeSide::RightLimit && self.forward_charge_limits[index],
            );
            if let Some(column) = model.mna_rbi_branch_matrix_node(nodes) {
                current_port(
                    &mut sample.f,
                    state,
                    model.node_bx,
                    model.node_bi,
                    column - 1,
                );
            }
            if delayed.is_some() != (model.legacy_excess_phase_delay() != 0.0) {
                return Err(error(format!(
                    "the excess phase of BJT '{}' does not match its model",
                    model.name
                )));
            }
            if let Some(delayed) = delayed {
                stamp_delayed_current(model, state, *delayed, &mut sample)?;
            }
        }
        self.stamp_ccvs_current_rows(&mut sample, state, abort)?;
        // Preserve numeric-domain failure for the event Newton backtracker.
        // Structural and resource faults remain immediate errors.
        sample.nonfinite(state.len())?;
        check_abort(abort)?;
        Ok(sample)
    }
}

/// The delayed current flows where the model has stamped the prompt one.
fn stamp_delayed_current(
    model: &Bjt,
    state: &[Value],
    delayed: DelayedCurrent,
    sample: &mut EventSample,
) -> Result<()> {
    let failure = |detail: &str| error(format!("BJT '{}': {detail}", model.name));
    let forward = model
        .legacy_forward_transport_branch(&model.mna_internal_state_at_solution(state))
        .ok_or_else(|| failure("missing GP forward-current equation"))?;
    let correction = delayed.value - forward.current;
    let terminals = [
        model.node_collector,
        model.node_base,
        model.node_emitter,
        model.node_substrate,
    ];
    let (positive, negative) = model
        .legacy_forward_transport_nodes()
        .ok_or_else(|| failure("missing prepared GP current port"))?;
    for (row, sign) in [(positive, 1.0), (negative, -1.0)] {
        sample.f.stamp_rhs(row, -sign * correction);
        for (index, &derivative) in forward.d_internal.iter().enumerate() {
            sample
                .f
                .stamp(row, model.mna_internal_node(index), -sign * derivative);
        }
        for (index, &derivative) in forward.d_external.iter().enumerate() {
            sample.f.stamp(row, terminals[index], -sign * derivative);
        }
        if row != 0 {
            sample.f_time[row - 1] =
                sample
                    .f
                    .add_time_partial(row - 1, sample.f_time[row - 1], delayed.rate * sign)?;
        }
    }
    Ok(())
}
