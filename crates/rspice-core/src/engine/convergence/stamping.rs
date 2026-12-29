//! Nonlinear operating-point stamping and device-state update helpers.

use super::*;

impl Engine {
    /// The GMIN a device junction loads beside a stage at nodal GMIN `gmin`:
    /// the stage's GMIN while it stands above the deck's, and the deck's own
    /// once the walk reaches the nodal floor. The floor conditions the matrix
    /// and is no junction's GMIN: under `.options gmin=0` ngspice, Xyce and
    /// QSPICE all draw exactly M*IS through a reverse MOS junction, where the
    /// 1e-15 S floor added 1e-15 A per volt.
    #[inline]
    pub(in crate::engine) fn effective_device_junction_gmin(&self, gmin: Value) -> Value {
        let floor = self.config.convergence_config.junction_gmin_target.max(0.0);
        let nodal_floor = self.config.convergence_config.gmin_target.max(0.0);
        if gmin.is_finite() && gmin > floor && gmin > nodal_floor {
            gmin
        } else {
            floor
        }
    }

    #[inline]
    pub(in crate::engine::convergence) fn try_stamp_static_probe_nonlinear_devices_for_dc(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        solution: &[Value],
    ) -> Result<(), SimulationError> {
        let junction_gmin =
            self.effective_device_junction_gmin(self.config.convergence_config.gmin_target);
        self.try_stamp_static_probe_nonlinear_devices_for_dc_with_junction_gmin(
            circuit,
            matrix,
            rhs,
            solution,
            junction_gmin,
        )
    }

    /// Refresh nonlinear operating-point state at the exact DC solution that
    /// will be returned to the caller.
    ///
    /// Newton convergence and the optional fixed-point polish can accept
    /// different vectors. Device reports must therefore be observed only
    /// after the final vector has been selected. The observation is
    /// transactional so a generated-model or behavioral evaluation failure
    /// cannot leave a partially refreshed operating-point cache behind.
    pub(in crate::engine) fn try_observe_dc_operating_point(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        solution: &[Value],
    ) -> Result<(), SimulationError> {
        let snapshot = circuit.nonlinear_state_snapshot();
        let result = matrix.with_probe_values(|probe, rhs| {
            circuit.seed_dc_terminal_voltage_rows(rhs);
            self.try_stamp_static_probe_nonlinear_devices_for_dc(circuit, probe, rhs, solution)
        });
        if let Err(error) = result {
            circuit.restore_nonlinear_state(snapshot);
            return Err(error);
        }
        Ok(())
    }

    /// [`Self::try_observe_dc_operating_point`] for the operating point a
    /// transient starts from.
    pub(in crate::engine) fn try_observe_transient_operating_point(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        solution: &[Value],
    ) -> Result<(), SimulationError> {
        let snapshot = circuit.nonlinear_state_snapshot();
        let junction_gmin = self.effective_device_junction_gmin(
            self.transient_operating_point_nodal_gmin_floor(circuit),
        );
        let result = matrix.with_probe_values(|probe, rhs| {
            self.try_stamp_static_probe_nonlinear_devices_for_operating_point(
                circuit,
                probe,
                rhs,
                OperatingPointProbe {
                    solution,
                    time: 0.0,
                    analysis: crate::xspice::AnalysisType::Transient,
                    junction_gmin,
                },
            )
        });
        if result.is_err() {
            circuit.restore_nonlinear_state(snapshot);
        }
        result
    }

    #[inline]
    pub(in crate::engine::convergence) fn try_stamp_static_probe_nonlinear_devices_for_dc_with_junction_gmin(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        solution: &[Value],
        junction_gmin: Value,
    ) -> Result<(), SimulationError> {
        self.try_stamp_static_probe_nonlinear_devices_for_operating_point(
            circuit,
            matrix,
            rhs,
            OperatingPointProbe {
                solution,
                time: 0.0,
                analysis: crate::xspice::AnalysisType::DcOp,
                junction_gmin,
            },
        )
    }

    #[inline]
    pub(in crate::engine::convergence) fn try_stamp_static_probe_nonlinear_devices_for_operating_point(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        probe: OperatingPointProbe<'_>,
    ) -> Result<(), SimulationError> {
        let dc = matches!(probe.analysis, crate::xspice::AnalysisType::DcOp);
        if dc {
            circuit.hold_dc_terminal_drives(probe.solution, |row, _| rhs[row]);
        }
        let stamped = self.try_stamp_operating_point_devices(
            circuit,
            matrix,
            (rhs, None),
            probe,
            true,
            false,
        );
        if dc {
            circuit.release_dc_terminal_drives();
        }
        stamped
    }

    /// Complete a partially assembled operating-point system in correction
    /// coordinates. Behavioral sources, VBIC, and generated Verilog-A devices where
    /// [`Self::generated_rows_are_physical`] says so, contribute their
    /// physical currents after the other devices' companions have been
    /// converted, avoiding large J*x-I sources.
    pub(in crate::engine::convergence) fn try_stamp_operating_point_correction(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        (rhs, currents): (&mut [Value], Option<BiasCurrents>),
        probe: OperatingPointProbe<'_>,
        static_probe: bool,
        correction_rhs: &mut Vec<Value>,
    ) -> Result<(), SimulationError> {
        let solution = probe.solution;
        let analysis = probe.analysis;
        let time = probe.time;
        // Carry independent-source roundoff through the module load. Only
        // a deferred independent/B pair belongs on the far side of A*x.
        let (early, late) = match currents {
            Some(BiasCurrents::Roundoff(_)) => (currents, None),
            _ => (None, currents),
        };
        self.try_stamp_operating_point_devices(
            circuit,
            matrix,
            (rhs, early),
            probe,
            static_probe,
            true,
        )?;
        matrix.correction_rhs_into(rhs, solution, correction_rhs)?;
        circuit.finish_bias_correction(
            matrix,
            correction_rhs,
            solution,
            time,
            late,
            circuit.shares_module_rows(),
        )?;
        circuit.stamp_promoted_vbic_correction(matrix, correction_rhs, solution);
        if self.generated_rows_are_physical(circuit) {
            circuit
                .stamp_generated_veriloga_physical(
                    matrix,
                    correction_rhs,
                    solution,
                    analysis,
                    if static_probe {
                        crate::device::veriloga_builtins::GeneratedEvaluationMode::StaticProbe
                    } else {
                        crate::device::veriloga_builtins::GeneratedEvaluationMode::NewtonLimited
                    },
                )
                .map_err(SimulationError::from)?;
        }
        Ok(())
    }

    /// Assemble an operating-point Newton system using direct correction
    /// coordinates when [`Self::requires_operating_point_correction_form`]
    /// says so. The caller must apply constraints and interpret the solve in
    /// the same coordinates.
    pub(in crate::engine::convergence) fn try_stamp_operating_point_newton_system(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        (rhs, currents): (&mut [Value], Option<BiasCurrents>),
        probe: OperatingPointProbe<'_>,
        static_probe: bool,
        correction_rhs: &mut Vec<Value>,
    ) -> Result<(), SimulationError> {
        // Include B sources stamped after b - A*x in the same DC bias scope.
        let dc = matches!(probe.analysis, crate::xspice::AnalysisType::DcOp);
        if dc {
            circuit.hold_dc_terminal_drives(probe.solution, |row, _| rhs[row]);
        }
        let stamped = if self.requires_operating_point_correction_form(circuit) {
            self.try_stamp_operating_point_correction(
                circuit,
                matrix,
                (rhs, currents),
                probe,
                static_probe,
                correction_rhs,
            )
            .map(|()| rhs.copy_from_slice(correction_rhs))
        } else {
            self.try_stamp_operating_point_devices(
                circuit,
                matrix,
                (rhs, currents),
                probe,
                static_probe,
                false,
            )
        };
        if dc {
            circuit.release_dc_terminal_drives();
        }
        stamped
    }

    fn try_stamp_operating_point_devices(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        (rhs, currents): (&mut [Value], Option<BiasCurrents>),
        probe: OperatingPointProbe<'_>,
        static_probe: bool,
        defer_physical: bool,
    ) -> Result<(), SimulationError> {
        let OperatingPointProbe {
            solution,
            time,
            analysis,
            junction_gmin,
        } = probe;
        // One call assembles one complete nonlinear Newton Jacobian. Keep the
        // public convergence metric at this common assembly boundary so DC,
        // startup, and continuation paths cannot silently omit successful
        // iterations or double-count residual-only probes.
        if !static_probe {
            self.record_convergence(|quality| {
                quality.total_iterations = quality.total_iterations.saturating_add(1);
            });
        }
        circuit.set_b3soi_operating_point_mode(true);
        circuit.set_xyce_memristor_operating_point_mode(true);
        circuit.set_semiconductor_junction_gmin(junction_gmin);
        // The BSIM3 channel charge deficit relaxes to zero at equilibrium.
        // Close this private row here, since the dynamic stamps supply their
        // own relaxation equation. An empty row forces GMIN onto every net.
        for mos in &circuit.bsim3v3.devices {
            if mos.node_charge_deficit != 0 {
                let row = mos.node_charge_deficit - 1;
                matrix.add(row, row, 1.0);
            }
        }
        self.update_operating_point_nonlinear(circuit, matrix.team(), solution);
        if static_probe {
            circuit.update_bjt_static_linearizations(solution);
            circuit.update_b3soi_static_linearizations(solution);
            circuit.update_jfet_static_linearizations(solution);
        }
        circuit.stamp_generic_switches_with_solution(matrix, rhs, solution, time);
        let mut currents = currents;
        let mut tails = BiasCurrents::take_roundoff(&mut currents);
        circuit.try_stamp_nonlinear_with_tails(
            matrix,
            rhs,
            solution,
            static_probe,
            defer_physical,
            &mut tails,
        )?;
        let shared = circuit.shares_module_rows();
        if !defer_physical {
            circuit.stamp_bias_with_tails(
                matrix,
                rhs,
                solution,
                time,
                currents,
                (&mut tails, shared),
            )?;
        } else if shared {
            circuit.stamp_module_correction_currents(rhs, solution, time, &mut tails)?;
        }
        if !defer_physical || !self.generated_rows_are_physical(circuit) {
            circuit.stamp_generated_veriloga_companions(
                matrix,
                rhs,
                solution,
                analysis,
                if static_probe {
                    crate::device::veriloga_builtins::GeneratedEvaluationMode::StaticProbe
                } else {
                    crate::device::veriloga_builtins::GeneratedEvaluationMode::NewtonLimited
                },
            )?;
        }
        if circuit.has_independent_xspice_evaluation() {
            circuit.evaluate_xspice_operating_point_load(time, solution, analysis);
            circuit
                .stamp_xspice(matrix, rhs)
                .map_err(SimulationError::from)?;
        }
        #[cfg(feature = "veriloga")]
        if circuit.has_mixed_signal_hosts() {
            circuit.stamp_mixed_operating_point(matrix, rhs, solution, time)?;
        }
        tails.finish(rhs);
        Ok(())
    }

    /// The device update of an operating-point Newton load. A large BSIM4 or
    /// classic-MOS population is shared among threads as in the transient
    /// update, and as ngspice-46 loads BSIM4 under OpenMP in every analysis.
    /// Each instance reads only the solution and writes only its
    /// own state, so the result is the serial one; a pool that cannot start
    /// has touched nothing, and the serial update runs instead.
    fn update_operating_point_nonlinear(
        &self,
        circuit: &mut CircuitData,
        team: &rspice_matrix::SharedTeam,
        solution: &[Value],
    ) {
        if self
            .update_transient_nonlinear_devices(circuit, team, solution)
            .is_err()
        {
            circuit.update_nonlinear(solution);
        }
    }

    #[inline]
    pub(in crate::engine::convergence) fn update_device_states_for_dc(
        &self,
        circuit: &mut CircuitData,
        team: &rspice_matrix::SharedTeam,
        solution: &[Value],
    ) {
        let junction_gmin =
            self.effective_device_junction_gmin(self.config.convergence_config.gmin_target);
        self.update_device_states_for_dc_with_junction_gmin(circuit, team, solution, junction_gmin);
    }

    #[inline]
    pub(in crate::engine::convergence) fn update_device_states_for_dc_with_junction_gmin(
        &self,
        circuit: &mut CircuitData,
        team: &rspice_matrix::SharedTeam,
        solution: &[Value],
        junction_gmin: Value,
    ) {
        self.update_device_states_for_scaled_dc(circuit, team, solution, junction_gmin, 1.);
    }

    pub(in crate::engine::convergence) fn update_device_states_for_scaled_dc(
        &self,
        circuit: &mut CircuitData,
        team: &rspice_matrix::SharedTeam,
        solution: &[Value],
        junction_gmin: Value,
        scale: Value,
    ) {
        circuit.hold_dc_terminal_drives(solution, |_, value| value * scale);
        self.update_device_states_for_operating_point(
            circuit,
            team,
            OperatingPointProbe {
                solution,
                time: 0.0,
                analysis: crate::xspice::AnalysisType::DcOp,
                junction_gmin,
            },
        );
        circuit.release_dc_terminal_drives();
    }

    #[inline]
    pub(in crate::engine::convergence) fn update_device_states_for_operating_point(
        &self,
        circuit: &mut CircuitData,
        team: &rspice_matrix::SharedTeam,
        probe: OperatingPointProbe<'_>,
    ) {
        let OperatingPointProbe {
            solution,
            time,
            analysis,
            junction_gmin,
        } = probe;
        circuit.set_b3soi_operating_point_mode(true);
        circuit.set_xyce_memristor_operating_point_mode(true);
        circuit.set_semiconductor_junction_gmin(junction_gmin);
        self.update_operating_point_nonlinear(circuit, team, solution);
        // A Verilog-A device has no convergence test of its own beyond its
        // limiters, so the iterate is held to the terminal currents its
        // Newton stamp predicts, as a SPICE device is held to its branch
        // currents.
        #[cfg(feature = "veriloga")]
        circuit
            .veriloga_devices_mut()
            .settle_newton_currents(solution, self.device_convergence_criteria());
        if circuit.has_independent_xspice_evaluation() {
            circuit.evaluate_xspice_operating_point_load(time, solution, analysis);
        }
    }

    #[inline]
    pub(in crate::engine::convergence) fn prime_operating_point_seed(
        &self,
        circuit: &mut CircuitData,
        solution: &[Value],
        time: Value,
        analysis: crate::xspice::AnalysisType,
    ) {
        let junction_gmin =
            self.effective_device_junction_gmin(self.config.convergence_config.gmin_target);
        circuit.begin_switch_initial_junction_load();
        #[cfg(feature = "veriloga")]
        circuit
            .veriloga_devices_mut()
            .begin_initial_junction_limiting();
        circuit.set_b3soi_operating_point_mode(true);
        circuit.set_xyce_memristor_operating_point_mode(true);
        circuit.set_semiconductor_junction_gmin(junction_gmin);
        circuit.prime_nonlinear_operating_point(solution);
        if circuit.has_independent_xspice_evaluation() {
            circuit.evaluate_xspice_operating_point_load(time, solution, analysis);
        }
    }

    #[inline]
    pub(in crate::engine::convergence) fn stamp_transient_operating_point_linear(
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        time: Value,
        gmin: Value,
        stamp_generic_switches: bool,
    ) -> Option<BiasCurrents> {
        Self::stamp_nodal_gmin(circuit, matrix, gmin);

        circuit.stamp_transient_operating_point_direct(matrix, rhs);
        Self::stamp_transient_bias_sources(circuit, matrix, rhs, time, stamp_generic_switches)
    }

    #[inline]
    pub(in crate::engine::convergence) fn stamp_transient_current_seed_linear(
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        time: Value,
        gmin: Value,
        stamp_generic_switches: bool,
    ) -> Option<BiasCurrents> {
        Self::stamp_nodal_gmin(circuit, matrix, gmin);

        circuit.stamp_transient_current_seed_direct(matrix, rhs);
        Self::stamp_transient_bias_sources(circuit, matrix, rhs, time, stamp_generic_switches)
    }

    fn stamp_transient_bias_sources(
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        time: Value,
        stamp_generic_switches: bool,
    ) -> Option<BiasCurrents> {
        let num_nodes = circuit.num_nodes();
        circuit
            .voltage_sources
            .update_transient_rhs(rhs, time, |br_ordinal| num_nodes + br_ordinal);
        let currents =
            circuit.stamp_transient_currents(rhs, time, crate::circuit::SourceTimeSide::Published);
        if stamp_generic_switches {
            circuit.stamp_generic_switches(matrix, rhs, time);
        }
        currents
    }

    /// How this assembly reports a device that is not finite at the all-zero
    /// probe it evaluates every device at.
    ///
    /// A rejectable trial says "offer me another point", and every other
    /// producer of that classification is answering about a point the solver
    /// proposed. Here the point is a fixed zero vector that the seed path will
    /// never vary, so there is nothing to reject — and the callers treat the
    /// two answers differently: the startup ladders inside the transient
    /// operating-point solve (`is_recoverable_startup_error`) let a model's
    /// own evaluation refusal end their attempt, so a `NonFiniteTrial` from
    /// this probe would skip the retries the base ran after handing the
    /// non-finite value to the factorization and reading back a singular
    /// matrix. Reporting the unsolvable system directly is that same
    /// behaviour, without the wasted solve.
    pub(in crate::engine::convergence) fn linear_seed_probe_error(
        error: impl Into<SimulationError>,
    ) -> SimulationError {
        match error.into() {
            SimulationError::NonFiniteTrial(_) => {
                SimulationError::Solver(crate::solver::SolverError::SingularMatrix)
            }
            other => other,
        }
    }

    /// Assemble the complete linear transient-startup system identified by an
    /// accepted operating-point contract. The solver and post-solve physical
    /// audit share this routine so behavioral and XSPICE contributions cannot
    /// silently drift between acceptance and verification.
    pub(in crate::engine::convergence) fn stamp_linear_transient_operating_point_system(
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        time: Value,
        gmin: Value,
        linear_system: TransientOperatingPointLinearSystem,
    ) -> Result<crate::circuit::StampRemainders, SimulationError> {
        let mut currents = match linear_system {
            TransientOperatingPointLinearSystem::IdealInductorShorts => {
                Self::stamp_transient_operating_point_linear(circuit, matrix, rhs, time, gmin, true)
            }
            TransientOperatingPointLinearSystem::CurrentSeededInductors => {
                Self::stamp_transient_current_seed_linear(circuit, matrix, rhs, time, gmin, true)
            }
        };

        let mut roundoff = crate::circuit::StampRemainders::default();
        if !circuit.behavioral_sources.is_empty()
            && !circuit.behavioral_sources.has_solution_dependent_sources()
        {
            let zero_solution = vec![0.0; rhs.len()];
            circuit
                .stamp_bias_sources::<false>(matrix, rhs, &zero_solution, time, currents)
                .map_err(SimulationError::from)?;
        } else if matches!(currents, Some(BiasCurrents::Roundoff(_))) {
            roundoff = BiasCurrents::take_roundoff(&mut currents);
        } else if let Some(currents) = currents {
            currents.stamp(&circuit.current_sources, rhs);
        }
        if circuit.has_xspice_devices() {
            let zero_solution = vec![0.0; rhs.len()];
            circuit
                .stamp_xspice_transient_trial(matrix, rhs, time, 0.0, &zero_solution)
                .map_err(Self::linear_seed_probe_error)?;
        }
        #[cfg(feature = "veriloga")]
        if circuit.has_mixed_signal_hosts() {
            let zero_solution = vec![0.0; rhs.len()];
            circuit.stamp_mixed_operating_point(matrix, rhs, &zero_solution, time)?;
        }
        Ok(roundoff)
    }
}

#[cfg(all(test, feature = "parallel"))]
mod tests {
    use super::*;

    /// A 64-stage BSIM4 inverter chain (128 instances) reaches its operating
    /// point with the device updates shared among the matrix's team, as the
    /// transient load of the same population is.
    #[test]
    fn a_large_bsim4_population_shares_its_updates_at_the_operating_point() {
        let mut deck = String::from(concat!(
            "bsim4 chain\n",
            ".subckt inv in out vdd\n",
            "MN out in 0 0 nm l=0.1u w=1u\n",
            "MP out in vdd vdd pm l=0.1u w=2u\n",
            ".ends\n",
            "VDD vdd 0 1\n",
            "VIN in 0 1\n",
        ));
        for stage in 1..=64 {
            let input = if stage == 1 {
                "in".to_string()
            } else {
                format!("o{}", stage - 1)
            };
            deck.push_str(&format!("X{stage} {input} o{stage} vdd inv\n"));
        }
        deck.push_str(".model nm nmos level=54\n.model pm pmos level=54\n.op\n.end\n");
        let netlist = crate::netlist::Netlist::parse(&deck).unwrap();
        let engine = Engine::default().resolved_for_netlist(&netlist);
        let mut circuit = engine.build_circuit(&netlist).unwrap();
        let mut matrix = engine.build_matrix(&circuit).unwrap();
        circuit.link_indices(&matrix);
        let solution = engine
            .solve_dc_operating_point_with_abort(
                &netlist,
                &mut circuit,
                &mut matrix,
                &crate::abort_signal::NoAbort,
            )
            .unwrap();
        let last = circuit.get_node_by_name("o64").unwrap();
        assert!(
            (solution[last - 1] - 1.0).abs() < 1e-3,
            "o64 = {}",
            solution[last - 1]
        );
        let team = matrix.team().lock();
        assert!(team.has_started() || team.workers() == 1);
    }
}
