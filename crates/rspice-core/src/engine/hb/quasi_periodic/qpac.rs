//! Authenticated QPSS reuse and arbitrary-dimensional QPAC source/observation binding.
mod card;
mod result;
use super::*;
use crate::analysis::quasi_periodic::{QuasiPeriodicAcConfig, QuasiPeriodicAcSolution};
pub use crate::netlist::{QpacLatticeBounds, QpacOutput};
pub use result::{QpacAnalysisResult, QpacInputQuantity, QpacResultMetadata};

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "QpacRequestWire", into = "QpacRequestWire")]
pub struct QpacRequest {
    /// Ordered explicit probe offsets. Generated LIN/DEC/OCT sweeps resolve
    /// to this same grid; translated input frequency is offset + k_in·tones.
    pub offsets_hz: Vec<Value>,
    pub input_source: String,
    pub input_lattice: Vec<i32>,
    /// One named output tuple, or every node at every retained sideband.
    pub output: QpacOutput,
    pub magnitude: Value,
    pub phase_degrees: Value,
    pub solver: QuasiPeriodicAcConfig,
}

/// The request as it is written: a named output keeps exactly the fields,
/// and so the bytes, it always had, and a request without one writes none of
/// them, so neither reads as the other.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct QpacRequestWire {
    offsets_hz: Vec<Value>,
    input_source: String,
    input_lattice: Vec<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    output_node: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    output_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    output_lattice: Option<Vec<i32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lattice_bounds: Option<QpacLatticeBounds>,
    magnitude: Value,
    phase_degrees: Value,
    solver: QuasiPeriodicAcConfig,
}

impl TryFrom<QpacRequestWire> for QpacRequest {
    type Error = String;

    fn try_from(wire: QpacRequestWire) -> Result<Self, Self::Error> {
        let output = match (
            wire.output_node,
            wire.output_ref,
            wire.output_lattice,
            wire.lattice_bounds,
        ) {
            (Some(node), Some(reference), Some(lattice), None) => QpacOutput::Named {
                node,
                reference,
                lattice,
            },
            (None, None, None, bounds) => QpacOutput::EverySideband { bounds },
            _ => {
                return Err(
                    "a QPAC request names its output node, reference and tuple together, \
                     and gives lattice bounds only without them"
                        .into(),
                );
            }
        };
        Ok(Self {
            offsets_hz: wire.offsets_hz,
            input_source: wire.input_source,
            input_lattice: wire.input_lattice,
            output,
            magnitude: wire.magnitude,
            phase_degrees: wire.phase_degrees,
            solver: wire.solver,
        })
    }
}

impl From<QpacRequest> for QpacRequestWire {
    fn from(request: QpacRequest) -> Self {
        let (output_node, output_ref, output_lattice, lattice_bounds) = match request.output {
            QpacOutput::Named {
                node,
                reference,
                lattice,
            } => (Some(node), Some(reference), Some(lattice), None),
            QpacOutput::EverySideband { bounds } => (None, None, None, bounds),
        };
        Self {
            offsets_hz: request.offsets_hz,
            input_source: request.input_source,
            input_lattice: request.input_lattice,
            output_node,
            output_ref,
            output_lattice,
            lattice_bounds,
            magnitude: request.magnitude,
            phase_degrees: request.phase_degrees,
            solver: request.solver,
        }
    }
}

impl QpacRequest {
    pub fn validate(&self) -> Result<(), SimulationError> {
        self.solver.validate().map_err(numerical_error)?;
        if self.offsets_hz.is_empty()
            || self.offsets_hz.iter().any(|f| !f.is_finite())
            || self.offsets_hz.windows(2).any(|p| p[0] >= p[1])
        {
            return Err(qpac_error(
                "probe offsets must be finite, nonempty and strictly increasing",
            ));
        }
        let tones = self.input_lattice.len();
        // A card writes each name between quotes as written, and a deck
        // string ends at its next quote, so a name cannot hold one.
        let unwritable = |name: &String| name.trim().is_empty() || name.contains(['\r', '\n', '"']);
        match &self.output {
            QpacOutput::Named {
                node,
                reference,
                lattice,
            } => {
                if tones < 2 || tones != lattice.len() {
                    return Err(qpac_error(
                        "input and output tuples need the same number of coordinates (at least two)",
                    ));
                }
                if [&self.input_source, node, reference]
                    .into_iter()
                    .any(unwritable)
                {
                    return Err(qpac_error(
                        "input source, output node and reference must be nonempty single-line names without a double quote",
                    ));
                }
            }
            QpacOutput::EverySideband { bounds } => {
                if tones < 2 {
                    return Err(qpac_error(
                        "the input tuple needs at least two coordinates, one per tone",
                    ));
                }
                if unwritable(&self.input_source) {
                    return Err(qpac_error(
                        "the input source must be a nonempty single-line name without a double quote",
                    ));
                }
                if let Some(bounds) = bounds {
                    if bounds.minimum.len() != tones || bounds.maximum.len() != tones {
                        return Err(qpac_error(
                            "MINLATTICE and MAXLATTICE need one coordinate per tone, as many as the input tuple has",
                        ));
                    }
                    if bounds
                        .minimum
                        .iter()
                        .zip(&bounds.maximum)
                        .any(|(a, b)| a > b)
                    {
                        return Err(qpac_error(
                            "MINLATTICE must not exceed MAXLATTICE in any coordinate",
                        ));
                    }
                }
            }
        }
        if !self.magnitude.is_finite() || self.magnitude <= 0.0 || !self.phase_degrees.is_finite() {
            return Err(qpac_error(
                "drive magnitude must be positive and finite and phase must be finite",
            ));
        }
        Ok(())
    }
}

fn qpac_error(message: impl Into<String>) -> SimulationError {
    SimulationError::Circuit(format!("QPAC: {}", message.into()))
}

impl Engine {
    /// Consume the exact retained driven orbit, without re-solving QPSS or
    /// substituting a commensurate HB basis. Probe AC annotations in the deck
    /// do not override this request's explicitly authored drive.
    pub fn run_qpac_from_qpss_with_abort(
        &self,
        netlist: &Netlist,
        request: QpacRequest,
        point: &QpssOperatingPoint,
        abort: &dyn AbortSignal,
    ) -> Result<QpacAnalysisResult, SimulationError> {
        check_abort(abort)?;
        request.validate()?;
        let (engine, ref netlist) = self.resolved_for_periodic(netlist, abort)?;
        let producer = state::Producer::capture(netlist, &engine.config, point.config())?;
        let grid = engine.validate_qpss_operating_point_with_abort(netlist, point, abort)?;
        let input_index = grid
            .index_of(&request.input_lattice)
            .ok_or_else(|| qpac_error("input tuple is absent from the retained QPSS lattice"))?;
        let node = |name: &str| -> Result<Option<usize>, SimulationError> {
            let name = name.trim();
            if netlist.ground_policy().is_ground(name) {
                return Ok(None);
            }
            point
                .node_names()
                .iter()
                .position(|n| n.eq_ignore_ascii_case(name))
                .map(Some)
                .ok_or_else(|| {
                    qpac_error(format!("output node '{name}' is absent from the circuit"))
                })
        };
        // The named output's tuple and its two rows. A request without an
        // output reads every row at every tuple its bounds admit.
        let named = match &request.output {
            QpacOutput::Named {
                node: output_node,
                reference,
                lattice,
            } => {
                let output_index = grid.index_of(lattice).ok_or_else(|| {
                    qpac_error("output tuple is absent from the retained QPSS lattice")
                })?;
                let positive = node(output_node)?;
                let negative = node(reference)?;
                if positive == negative {
                    return Err(qpac_error("output and reference must be distinct nodes"));
                }
                Some((output_index, positive, negative))
            }
            QpacOutput::EverySideband { bounds } => {
                if let Some(bounds) = bounds
                    && !grid.indices().iter().any(|tuple| bounds.contains(tuple))
                {
                    return Err(qpac_error(
                        "MINLATTICE and MAXLATTICE hold no tuple of the retained QPSS lattice",
                    ));
                }
                None
            }
        };
        let circuit = engine.build_circuit_with_abort(netlist, abort)?;
        Self::ensure_analysis_capability(
            &circuit,
            crate::engine::CapabilityAnalysis::QuasiPeriodic,
        )?;
        let mut solver = engine.qpss_circuit_solver(&circuit, &grid, true)?;
        let source =
            Self::pac_input_port(&circuit, &request.input_source, point.node_names().len())?;
        let input_quantity = if source.voltage_source_index.is_some() {
            QpacInputQuantity::Voltage
        } else {
            QpacInputQuantity::Current
        };
        let mut sources = vec![vec![Complex64::ZERO; grid.len()]; point.complete_spectra().len()];
        for (row, amplitude) in source.node_injections {
            sources[row][input_index] += amplitude;
        }
        if let Some(index) = source.voltage_source_index {
            let branch = solver
                .periodic_voltage_source_branch(index)
                .ok_or_else(|| qpac_error("input voltage source has no exact MNA branch"))?;
            sources[point.node_names().len() + branch][input_index] = Complex64::new(1.0, 0.0);
        }
        let metadata_values = request
            .offsets_hz
            .len()
            .saturating_mul(8)
            .saturating_add(grid.len().saturating_mul(grid.dimensions().len()))
            .saturating_add(grid.dimensions().len());
        engine.ensure_result_values(metadata_values)?;
        let mut limits = engine.config.resource_limits;
        limits.max_result_values = limits.max_result_values.saturating_sub(metadata_values);
        let mut solutions =
            solver
                .solve_quasi_periodic_ac_from_orbit_with_abort(
                    grid.clone(),
                    &request.solver,
                    point.complete_spectra(),
                    point.config().oscillator.as_ref().map(|oscillator| {
                        (oscillator.tone, point.config().solver.relative_tolerance)
                    }),
                    &request.offsets_hz,
                    &sources,
                    &limits,
                    abort,
                )
                .map_err(numerical_error)?;
        let drive = Complex64::from_polar(
            request.magnitude,
            (request.phase_degrees % 360.0).to_radians(),
        );
        let mut transfer = Vec::with_capacity(solutions.len());
        let mut response = Vec::with_capacity(solutions.len());
        let mut input_frequencies = Vec::with_capacity(solutions.len());
        let mut output_frequencies = Vec::with_capacity(solutions.len());
        for solution in &solutions {
            check_abort(abort)?;
            input_frequencies.push(solution.offset_hz + grid.frequencies_hz()[input_index]);
            let Some((output_index, positive, negative)) = named else {
                continue;
            };
            let voltage = |row: Option<usize>| {
                row.map_or(Complex64::ZERO, |row| solution.spectra[row][output_index])
            };
            let value = voltage(positive) - voltage(negative);
            let scaled = value * drive;
            if [value, scaled]
                .iter()
                .any(|v| !v.re.is_finite() || !v.im.is_finite())
            {
                return Err(qpac_error("output response overflowed"));
            }
            transfer.push(value);
            response.push(scaled);
            output_frequencies.push(solution.offset_hz + grid.frequencies_hz()[output_index]);
        }
        if producer != state::Producer::capture(netlist, &engine.config, point.config())? {
            return Err(qpac_error("producer inputs changed during the analysis"));
        }
        check_abort(abort)?;
        // The full state participates in the solve and residual certificate;
        // published electrical responses contain only voltage/current rows.
        for solution in &mut solutions {
            solution.spectra.truncate(point.spectra().len());
        }
        QpacAnalysisResult::bind(
            QpacResultMetadata {
                version: 1,
                grid: grid.config().clone(),
                input_quantity,
                output_rows: named
                    .map_or([None, None], |(_, positive, negative)| [positive, negative]),
                normalized_residuals: solutions.iter().map(|s| s.normalized_residual).collect(),
                retained_identity: String::new(),
                request,
                operating_point_identity: point.retained_identity().to_owned(),
                tone_frequencies_hz: grid.config().frequencies_hz.clone(),
                tuples: grid.indices().to_vec(),
                node_names: point.node_names().to_vec(),
                branch_names: point.branch_names().to_vec(),
                input_frequencies_hz: input_frequencies,
                output_frequencies_hz: output_frequencies,
            },
            solutions,
            transfer,
            response,
            &engine.config.resource_limits,
            abort,
        )
    }
}

#[cfg(test)]
mod tests;
