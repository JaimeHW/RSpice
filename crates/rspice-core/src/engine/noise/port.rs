//! Port-noise preparation and frequency evaluation, shared by standalone Cy and SP.

use super::*;
use crate::analysis::s_param::{
    MaterializedRfPort, NetworkError, invert_complex_matrix_with_abort,
};
use crate::solver::{ComplexMatrix, StaticMatrix};

pub(in crate::engine) struct PreparedPortNoise {
    pub circuit: CircuitData,
    pub matrix: StaticMatrix,
    pub linearization: PortNoiseLinearization,
}

pub(in crate::engine) struct PortNoiseLinearization {
    pub bias: Vec<Value>,
    temperature: Value,
    noise_sources: Vec<NoiseSource>,
    line_sources: Vec<(NoiseSourceIdentity, LineNoise)>,
    noise_temperatures: Vec<Option<Value>>,
    private_bjts: Vec<usize>,
    correlated_noise_sources: Vec<CorrelatedNoisePair>,
    port_rhs: Vec<Complex64>,
    selector_rows: Vec<usize>,
    num_ports: usize,
    norton_planes: Vec<NortonPlane>,
    termination_devices: HashSet<String>,
}

pub(in crate::engine) struct PortNoiseWorkspace {
    ac_matrix: ComplexMatrix,
    port_adjoint: Vec<Complex64>,
    adjoint_column: Vec<Complex64>,
}

struct NortonPlane {
    nodes: [usize; 2],
    generator: [usize; 2],
    column: usize,
}

impl NortonPlane {
    fn resolve(
        netlist: &Netlist,
        circuit: &CircuitData,
        resolved: &MaterializedRfPort,
        source: usize,
        column: usize,
    ) -> Result<Self, SimulationError> {
        let ground = netlist.ground_policy();
        let node_id = |name: &str| {
            let name = ground.canonical_node(name);
            if name == "0" {
                return Ok(0);
            }
            circuit.get_node_by_name(name).ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "SP noise reference-plane node '{name}' was not found"
                ))
            })
        };
        let port = &resolved.port;
        let sources = &circuit.voltage_sources;
        Ok(Self {
            nodes: [node_id(&port.node_pos)?, node_id(&port.node_neg)?],
            generator: [sources.node_pos[source], sources.node_neg[source]],
            column,
        })
    }

    // Replacing a generator current by a Norton injection must also
    // drive every device controlled by that current. Its column contains
    // these terms in addition to the two ordinary KCL incidences.
    fn add_controls(
        &self,
        workspace: &PortNoiseWorkspace,
        size: usize,
        drive: usize,
        transfer: &mut [Vec<Complex64>],
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        let matrix = &workspace.ac_matrix;
        let [p, n] = self.generator;
        let controls = matrix
            .column_entries(self.column)
            .map_err(SimulationError::Solver)?
            .filter_map(|(row, mut x)| {
                if row + 1 == p {
                    x.re -= 1.;
                }
                if row + 1 == n {
                    x.re += 1.;
                }
                x += matrix.stamp_remainder(row, self.column);
                (x != Complex64::ZERO).then_some((row, x))
            });
        if controls.clone().next().is_none() {
            return Ok(());
        }
        for (row, adjoint) in transfer
            .iter_mut()
            .zip(workspace.port_adjoint.chunks_exact(size))
        {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let mut sum = row[drive];
            let mut correction = Complex64::ZERO;
            for (i, coefficient) in controls.clone() {
                let term = coefficient * adjoint[i];
                crate::numerics::compensated_add(&mut sum.re, &mut correction.re, term.re);
                crate::numerics::compensated_add(&mut sum.im, &mut correction.im, term.im);
            }
            row[drive] = sum + correction;
        }
        Ok(())
    }
}

impl Engine {
    /// Compute the short-circuit port-current noise correlation matrix `Cy`,
    /// with cooperative cancellation.
    ///
    /// Every entry is a complex cross-power spectral density in A²/Hz using
    /// `E[I_i * conj(I_j)]`. Each named port must be an independent voltage
    /// source: its branch enforces zero small-signal voltage at its terminals.
    /// A source directly across the DUT observes its Norton current noise.
    /// A source behind a series resistor observes loaded current noise,
    /// including that resistor's noise. Use the SP runner to refer such a
    /// physical port to the DUT reference plane.
    pub fn run_port_noise_correlation_with_abort(
        &self,
        netlist: &Netlist,
        port_sources: &[String],
        frequencies: &[Value],
        temperature: Value,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<PortNoiseCorrelationResult>, SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        validate_port_noise_frequencies(frequencies)?;
        let rebound = self.ambient_deck(netlist, abort)?;
        let netlist = rebound.as_deref().unwrap_or(netlist);
        let engine = self.resolved_for_netlist(netlist);
        let run_scope = crate::abort_signal::ModelRunSignal::if_needed(abort);
        let abort: &dyn AbortSignal = run_scope.as_ref().map_or(abort, |scope| scope);
        let PreparedPortNoise {
            mut circuit,
            mut matrix,
            linearization,
        } = engine.prepare_port_noise_analysis(
            netlist,
            port_sources,
            frequencies,
            temperature,
            abort,
        )?;
        let mut workspace = linearization.workspace(&matrix);
        let has_tasks = circuit.has_point_analog_tasks();
        let mut results = Vec::with_capacity(frequencies.len());
        for (index, &frequency) in frequencies.iter().enumerate() {
            let final_step = index + 1 == frequencies.len();
            let result = if has_tasks {
                let mut point_circuit = circuit.clone();
                Self::solve_accepted_frequency_point(
                    &mut point_circuit,
                    &mut matrix,
                    &linearization.bias,
                    super::super::analog_tasks::FrequencyModelPoint {
                        analysis: 3,
                        frequency,
                        final_step,
                    },
                    abort,
                    |point, final_step| {
                        linearization.solve(point, &mut workspace, frequency, final_step, abort)
                    },
                )?
            } else {
                linearization.solve(&mut circuit, &mut workspace, frequency, final_step, abort)?
            };
            results.push(result.0);
            if abort
                .model_control()
                .is_some_and(|control| control.is_finished())
            {
                break;
            }
        }
        Ok(results)
    }

    /// Prepare the noise-specific bias once, retaining its own model analysis identity.
    pub(in crate::engine) fn prepare_port_noise_analysis(
        &self,
        netlist: &Netlist,
        port_sources: &[String],
        frequencies: &[Value],
        temperature: Value,
        abort: &dyn AbortSignal,
    ) -> Result<PreparedPortNoise, SimulationError> {
        self.prepare_port_noise_circuit(
            netlist,
            None,
            port_sources,
            frequencies,
            temperature,
            abort,
        )
    }

    /// Reuse an uninitialized elaborated circuit while retaining noise's own bias lifecycle.
    pub(in crate::engine) fn prepare_port_noise_circuit(
        &self,
        netlist: &Netlist,
        sp: Option<(CircuitData, &[MaterializedRfPort])>,
        port_sources: &[String],
        frequencies: &[Value],
        temperature: Value,
        abort: &dyn AbortSignal,
    ) -> Result<PreparedPortNoise, SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        if port_sources.is_empty() {
            return Err(SimulationError::Circuit(
                "Port-noise analysis requires at least one voltage-source port".into(),
            ));
        }
        if !temperature.is_finite() || temperature <= 0.0 {
            return Err(SimulationError::Circuit(format!(
                "Port-noise temperature must be finite and strictly positive, got {temperature}"
            )));
        }
        let mut unique_names = HashSet::with_capacity(port_sources.len());
        for source in port_sources {
            if source.trim().is_empty() {
                return Err(SimulationError::Circuit(
                    "Port-noise voltage-source names must not be empty".into(),
                ));
            }
            if !unique_names.insert(source.to_ascii_lowercase()) {
                return Err(SimulationError::Circuit(format!(
                    "Port-noise voltage source '{source}' is listed more than once"
                )));
            }
        }
        Self::ensure_model_run_active(abort)?;
        let (circuit, planes) = match sp {
            Some((circuit, planes)) => (circuit, planes),
            None => (self.build_circuit_with_abort(netlist, abort)?, &[][..]),
        };
        Self::warn_noiseless_code_models(&circuit, "S-parameter noise");
        Self::ensure_device_noise_implemented(&circuit, crate::engine::CapabilityAnalysis::Sp)?;

        let crate::engine::small_signal_bias::SmallSignalBias {
            mut circuit,
            matrix,
            bias: dc_solution,
        } = self
            .prepare_small_signal_bias(
                netlist,
                Some(circuit),
                crate::engine::CapabilityAnalysis::Sp,
                3,
                crate::engine::small_signal_bias::BiasSource::OperatingPoint,
                abort,
            )?
            .with_ac_capacitor_currents(self, frequencies, abort)?;
        self.prepare_conductances(&mut circuit, ConductanceReader::Noise)?;
        let CollectedNoiseSources {
            elementary: noise_sources,
            elementary_absolute_temperatures,
            correlated: correlated_noise_sources,
            private_bjts,
        } = Self::collect_noise_schedule(
            &circuit,
            &dc_solution,
            self.config.mos_noise_model,
            &[],
            self.noise_sweep_bias(),
        )?;
        let mut branch_matrix_indices = Vec::with_capacity(port_sources.len());
        let mut norton_planes = Vec::with_capacity(planes.len());
        let mut termination_devices = HashSet::with_capacity(planes.len());
        for (index, source_name) in port_sources.iter().enumerate() {
            let source_index = circuit
                .voltage_sources
                .names
                .iter()
                .position(|name| name.eq_ignore_ascii_case(source_name))
                .ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "Port-noise voltage source '{source_name}' was not found"
                    ))
                })?;
            let branch_ordinal = circuit.voltage_sources.branch_indices[source_index];
            let matrix_index = circuit.get_branch_matrix_index(branch_ordinal);
            if matrix_index == 0 || matrix_index > circuit.matrix_size() {
                return Err(SimulationError::Circuit(format!(
                    "Port-noise voltage source '{source_name}' has an invalid branch index"
                )));
            }
            branch_matrix_indices.push(matrix_index - 1);
            if let Some(plane) = planes.get(index) {
                if abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                norton_planes.push(NortonPlane::resolve(
                    netlist,
                    &circuit,
                    plane,
                    source_index,
                    matrix_index - 1,
                )?);
                termination_devices.insert(plane.termination.clone());
            }
        }
        let size = circuit.matrix_size();
        let num_ports = branch_matrix_indices.len();
        self.ensure_result_shape(
            frequencies.len(),
            num_ports
                .saturating_mul(num_ports)
                .saturating_mul(2)
                .saturating_add(1),
        )?;
        let zero = Complex64::new(0.0, 0.0);
        let mut port_rhs = vec![zero; size.saturating_mul(num_ports)];
        for (port, &branch_index) in branch_matrix_indices.iter().enumerate() {
            port_rhs[port * size + branch_index] = Complex64::new(-1.0, 0.0);
        }
        // A DUT-plane transformation can mix every port selector into
        // each adjoint. Only other branch columns remain homogeneous.
        branch_matrix_indices.sort_unstable();

        let line_sources = Self::line_noise_sources(&circuit, false)?;
        Ok(PreparedPortNoise {
            circuit,
            matrix,
            linearization: PortNoiseLinearization {
                bias: dc_solution,
                temperature,
                noise_sources,
                line_sources,
                noise_temperatures: elementary_absolute_temperatures,
                private_bjts,
                correlated_noise_sources,
                port_rhs,
                selector_rows: branch_matrix_indices,
                num_ports,
                norton_planes,
                termination_devices,
            },
        })
    }
}

pub(in crate::engine) fn validate_port_noise_frequencies(
    frequencies: &[Value],
) -> Result<(), SimulationError> {
    if frequencies.is_empty() {
        return Err(SimulationError::Circuit(
            "Port-noise analysis requires at least one frequency".into(),
        ));
    }
    if let Some(frequency) = frequencies
        .iter()
        .find(|frequency| !frequency.is_finite() || **frequency <= 0.0)
    {
        return Err(SimulationError::Circuit(format!(
            "Port-noise frequencies must be finite and strictly positive, got {frequency}"
        )));
    }
    Ok(())
}

// For two-port noise figures, keep the squared norm of the input
// amplitudes orthogonal to the output amplitudes. A Givens rotation of
// each new independent source updates it without subtracting two nearly
// equal powers in the final covariance.
fn input_residual_power(
    output_power: Value,
    cross: Complex64,
    input: Complex64,
    output: Complex64,
) -> Value {
    let added_power = output.norm_sqr();
    if added_power == 0.0 {
        return input.norm_sqr();
    }
    if output_power == 0.0 {
        return 0.0;
    }
    let previous = output_power.sqrt();
    let total = (output_power + added_power).sqrt();
    let residual = input * (previous / total) - (cross / previous) * (output / total);
    residual.norm_sqr()
}

impl PortNoiseLinearization {
    pub(in crate::engine) fn workspace(&self, matrix: &StaticMatrix) -> PortNoiseWorkspace {
        PortNoiseWorkspace {
            ac_matrix: ComplexMatrix::from_real_structure(matrix),
            port_adjoint: Vec::with_capacity(self.port_rhs.len()),
            adjoint_column: vec![Complex64::new(0.0, 0.0); self.num_ports],
        }
    }

    fn norton_transfer(
        &self,
        circuit: &CircuitData,
        matrix: &ComplexMatrix,
        adjoint: &[Complex64],
        positive: usize,
        negative: usize,
    ) -> Complex64 {
        Engine::norton_noise_transfer(adjoint, circuit.num_nodes(), positive, negative, |pair| {
            super::super::transfer::adjoint_branch_drop(
                matrix,
                circuit,
                pair,
                adjoint,
                &self.selector_rows,
            )
            .filter(|gain| gain.is_finite())
        })
    }

    fn refer_adjoint_to_dut(
        &self,
        circuit: &CircuitData,
        workspace: &mut PortNoiseWorkspace,
        frequency: Value,
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        if self.norton_planes.is_empty() {
            return Ok(());
        }
        // L observes currents through the loaded port generators. Injecting a
        // unit current at each DUT plane gives H = L B. Any DUT Norton source
        // therefore produces measured current H i_n; H^-1 L is the unloaded
        // Norton observation. Obtain H from the *noise* operator, since a
        // model can have different AC/noise conductance at the same bias.
        let size = self.bias.len();
        let mut transfer = Vec::with_capacity(self.num_ports);
        for adjoint in workspace.port_adjoint.chunks_exact(size) {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            transfer.push(
                self.norton_planes
                    .iter()
                    .map(|plane| {
                        let [positive, negative] = plane.nodes;
                        self.norton_transfer(
                            circuit,
                            &workspace.ac_matrix,
                            adjoint,
                            positive,
                            negative,
                        )
                    })
                    .collect(),
            );
        }
        for (drive, plane) in self.norton_planes.iter().enumerate() {
            plane.add_controls(workspace, size, drive, &mut transfer, abort)?;
        }
        let inverse = invert_complex_matrix_with_abort(&transfer, abort)
            .map_err(|error| match error {
                NetworkError::Aborted => SimulationError::Aborted,
                other => SimulationError::Circuit(format!("SP noise reference-plane conversion failed at {frequency} Hz: {other}")),
            })?
            .ok_or_else(|| SimulationError::Circuit(format!(
                "SP noise reference planes have no finite Norton representation at {frequency} Hz"
            )))?;
        // Transform in place with only one saved column, avoiding a second
        // ports-by-unknowns allocation for every frequency and worker.
        for unknown in 0..size {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            for (port, value) in workspace.adjoint_column.iter_mut().enumerate() {
                *value = workspace.port_adjoint[port * size + unknown];
            }
            for (port, weights) in inverse.iter().enumerate() {
                let mut sum = Complex64::new(0.0, 0.0);
                let mut correction = Complex64::new(0.0, 0.0);
                for (&weight, &value) in weights.iter().zip(&workspace.adjoint_column) {
                    let term = weight * value;
                    crate::numerics::compensated_add(&mut sum.re, &mut correction.re, term.re);
                    crate::numerics::compensated_add(&mut sum.im, &mut correction.im, term.im);
                }
                let value = sum + correction;
                if !value.re.is_finite() || !value.im.is_finite() {
                    return Err(SimulationError::Circuit(format!(
                        "SP noise reference-plane conversion overflowed at {frequency} Hz"
                    )));
                }
                workspace.port_adjoint[port * size + unknown] = value;
            }
        }
        Ok(())
    }

    pub(in crate::engine) fn solve(
        &self,
        circuit: &mut CircuitData,
        workspace: &mut PortNoiseWorkspace,
        frequency: Value,
        final_step: bool,
        abort: &dyn AbortSignal,
    ) -> Result<(PortNoiseCorrelationResult, Option<Value>), SimulationError> {
        let zero = Complex64::new(0.0, 0.0);
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let point = super::super::ac::SmallSignalFrequency::from_hz(frequency);
        circuit.refuse_translated_transfers_at(point.omega)?;
        circuit
            .prepare_veriloga_frequency_analysis_point(3, final_step)
            .map_err(SimulationError::Circuit)?;
        circuit
            .prepare_behavioral_small_signal_at_frequency(&self.bias, frequency)
            .map_err(SimulationError::Circuit)?;
        Engine::try_fill_small_signal_matrix_with_vbic_delay_mode(
            circuit,
            &mut workspace.ac_matrix,
            &self.bias,
            point,
            super::super::ac::SmallSignalAnalysisKind::Noise,
            true,
            true,
        )?;
        // As in ordinary noise, a final_step event may feed a generated
        // or runtime Verilog-A noise expression. Refresh only the final
        // public point against the accepted initial state. These
        // numerical probes never accept model state or publish tasks.
        let final_noise_sources = if final_step && Engine::has_veriloga_noise_devices(circuit) {
            Some(Engine::try_refresh_veriloga_noise_sources(
                circuit,
                &self.bias,
                &self.noise_sources,
                &self.noise_temperatures,
            )?)
        } else {
            None
        };
        let point_noise_sources = final_noise_sources
            .as_ref()
            .map_or(self.noise_sources.as_slice(), |sources| {
                sources.0.as_slice()
            });
        let point_noise_temperatures = final_noise_sources
            .as_ref()
            .map_or(self.noise_temperatures.as_slice(), |sources| {
                sources.1.as_slice()
            });
        let point_correlated_noise_sources = self.correlated_noise_sources.as_slice();
        #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
        let point_processes =
            crate::engine::transient::device_noise::processes::collect_noise_processes(
                circuit, &self.bias, frequency,
            )?;
        let mut covariance = vec![vec![zero; self.num_ports]; self.num_ports];
        let mut compensation = vec![vec![zero; self.num_ports]; self.num_ports];

        // One adjoint solve per observed port replaces one forward solve
        // per device-noise source. Port count is normally tiny while a
        // transistor-level circuit can contain thousands of sources.
        workspace
            .ac_matrix
            .solve_many_transpose_into(&self.port_rhs, self.num_ports, &mut workspace.port_adjoint)
            .map_err(SimulationError::Solver)?;

        self.refer_adjoint_to_dut(circuit, workspace, frequency, abort)?;
        let stride = self.bias.len()
            + self.private_bjts.len() * crate::device::semiconductor::BJT_INTERNAL_STATE_DIM;
        if !self.private_bjts.is_empty() {
            workspace.port_adjoint.resize(self.num_ports * stride, zero);
            for port in (0..self.num_ports).rev() {
                let start = port * stride;
                workspace
                    .port_adjoint
                    .copy_within(port * self.bias.len()..(port + 1) * self.bias.len(), start);
                for (block, &index) in self.private_bjts.iter().enumerate() {
                    let recovered = Engine::bjt_noise_adjoint(
                        &circuit.bjts.devices[index],
                        &self.bias,
                        Complex64::new(0.0, point.omega),
                        &workspace.port_adjoint[start..start + self.bias.len()],
                    )?;
                    let first = start
                        + self.bias.len()
                        + block * crate::device::semiconductor::BJT_INTERNAL_STATE_DIM;
                    workspace.port_adjoint[first..first + recovered.len()]
                        .copy_from_slice(&recovered);
                }
            }
        }
        let mut residual =
            (self.num_ports == 2 && !self.norton_planes.is_empty()).then_some((0.0, 0.0));
        let mut accumulate = |amplitude: &[Complex64]| {
            if let Some((sum, correction)) = &mut residual {
                let power = input_residual_power(
                    covariance[1][1].re + compensation[1][1].re,
                    covariance[0][1] + compensation[0][1],
                    amplitude[0],
                    amplitude[1],
                );
                crate::numerics::compensated_add(sum, correction, power);
            }
            Engine::add_port_noise_outer_product(&mut covariance, &mut compensation, amplitude)
        };
        debug_assert_eq!(point_noise_sources.len(), point_noise_temperatures.len());
        for (source, &absolute_temperature) in
            point_noise_sources.iter().zip(point_noise_temperatures)
        {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let device_name = source.identity.device.to_ascii_lowercase();
            if self.termination_devices.contains(&device_name) {
                continue;
            }
            let source_temperature =
                Engine::elementary_noise_temperature(self.temperature, absolute_temperature);
            let density = Engine::frequency_noise_density(
                circuit,
                &self.bias,
                source,
                frequency,
                source_temperature,
            )?;
            if density == 0.0 {
                continue;
            }
            let scale = density.sqrt();
            let amplitude = (0..self.num_ports)
                .map(|port| {
                    let adjoint = &workspace.port_adjoint[port * stride..(port + 1) * stride];
                    Engine::elementary_noise_transfer(adjoint, source, |p, n| {
                        self.norton_transfer(circuit, &workspace.ac_matrix, adjoint, p, n)
                    }) * scale
                })
                .collect::<Vec<_>>();
            accumulate(&amplitude)?;
        }

        let solve_transfer = |p, n| {
            workspace
                .port_adjoint
                .chunks_exact(stride)
                .map(|adjoint| self.norton_transfer(circuit, &workspace.ac_matrix, adjoint, p, n))
                .collect::<Vec<_>>()
        };
        #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
        for process in &point_processes {
            let density = Engine::collected_process_density(process, frequency)?;
            if density == 0.0 {
                continue;
            }
            let mut amplitude_sums = (0..self.num_ports)
                .map(|_| ComplexBinAccumulator::default())
                .collect::<Vec<_>>();
            for injection in &process.injections {
                for (slot, transfer) in solve_transfer(injection.node_pos, injection.node_neg)
                    .into_iter()
                    .enumerate()
                {
                    Engine::add_complex_bin(
                        &mut amplitude_sums[slot],
                        transfer * injection.gain,
                        &process.mechanism,
                        frequency,
                    )?;
                }
            }
            let scale = density.sqrt();
            let amplitude = amplitude_sums
                .into_iter()
                .map(|sum| {
                    Engine::finish_complex_bins(sum, &process.mechanism, frequency)
                        .map(|value| value * scale)
                })
                .collect::<Result<Vec<_>, _>>()?;
            accumulate(&amplitude)?;
        }

        if !self.line_sources.is_empty() {
            let mut amplitude = vec![Complex64::ZERO; self.num_ports];
            for (identity, source) in &self.line_sources {
                if abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                for [u, v] in source
                    .factors(frequency, self.temperature)
                    .map_err(|error| {
                        SimulationError::Circuit(format!("{identity} at {frequency} Hz: {error}"))
                    })?
                {
                    for (slot, value) in amplitude.iter_mut().enumerate() {
                        let [a, b] = source
                            .rows
                            .map(|row| workspace.port_adjoint[slot * stride + row]);
                        *value = a * u + b * v;
                    }
                    accumulate(&amplitude)?;
                }
            }
        }

        // N-ports: each independent factor of their branch-row noise.
        let num_nodes = circuit.num_nodes();
        for port in &circuit.nports {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            for factor in port
                .noise_factors(frequency, self.temperature)
                .map_err(|why| {
                    SimulationError::Circuit(format!("{} at {frequency} Hz: {why}", port.name))
                })?
            {
                let amplitude = (0..self.num_ports)
                    .map(|slot| {
                        let adjoint = &workspace.port_adjoint[slot * stride..(slot + 1) * stride];
                        port.branches
                            .iter()
                            .zip(&factor)
                            .map(|(&branch, l)| {
                                adjoint
                                    .get(num_nodes + branch - 1)
                                    .copied()
                                    .unwrap_or_default()
                                    * l
                            })
                            .sum()
                    })
                    .collect::<Vec<Complex64>>();
                accumulate(&amplitude)?;
            }
        }

        for source in point_correlated_noise_sources {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let Some(densities) =
                Engine::evaluated_correlated_noise_densities(source, frequency, self.temperature)?
            else {
                continue;
            };
            let first = solve_transfer(source.first.node_pos, source.first.node_neg);
            let second = solve_transfer(source.second.node_pos, source.second.node_neg);
            let first_scale = densities.first_psd.sqrt();
            let second_scale =
                Complex64::from_polar(densities.second_psd.sqrt(), densities.phase_rad);
            let amplitude = first
                .into_iter()
                .zip(second)
                .map(|(first_gain, second_gain)| {
                    first_gain * first_scale + second_gain * second_scale
                })
                .collect::<Vec<_>>();
            accumulate(&amplitude)?;
        }

        // Complete both triangles from each corrected value. Averaging
        // two copies would overflow near the top of the finite range.
        #[allow(clippy::needless_range_loop)]
        for row in 0..self.num_ports {
            for column in row..self.num_ports {
                let value = covariance[row][column] + compensation[row][column];
                if !value.is_finite() {
                    return Err(SimulationError::Circuit(format!(
                        "Port-noise covariance overflowed at {frequency} Hz"
                    )));
                }
                if row == column {
                    covariance[row][row] = Complex64::new(value.re.max(0.), 0.);
                } else {
                    covariance[row][column] = value;
                    covariance[column][row] = value.conj();
                }
            }
        }

        let point = PortNoiseCorrelationResult {
            frequency,
            current_correlation: covariance,
        };
        Ok((point, residual.map(|(sum, correction)| sum + correction)))
    }
}
