//! Port scattering between the sidebands of one retained, driven QPSS orbit.
//!
//! Every port is driven, one sideband at a time, through the Thevenin
//! generator its termination already forms in the steady-state circuit, and
//! the waves are read off the port voltages exactly as `.SP` reads them.
mod card;
#[cfg(test)]
mod tests;

use super::*;
use crate::analysis::quasi_periodic::{QuasiPeriodicAcConfig, QuasiPeriodicAcSolution};
use crate::analysis::s_param::{
    MaterializedRfPort, NetworkError, PortRealization, SMatrix, s_column_from_port_voltages,
};

/// The sideband vectors a QPSP run reports.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QpspLattices {
    /// The all-zero vector alone: scattering at the probe frequency itself.
    #[default]
    Zero,
    /// These vectors, in this order.
    Listed(Vec<Vec<i32>>),
    /// Every vector the QPSS lattice keeps, in lattice order.
    All,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QpspRequest {
    /// Strictly increasing probe offsets. A wave at sideband `k` has the
    /// frequency `offset + k·tones`.
    pub offsets_hz: Vec<Value>,
    /// Declared port numbers in report order; empty reports every port the
    /// circuit declares, in number order.
    pub ports: Vec<usize>,
    pub lattices: QpspLattices,
    pub solver: QuasiPeriodicAcConfig,
}

fn qpsp_error(message: impl Into<String>) -> SimulationError {
    SimulationError::Circuit(format!("QPSP: {}", message.into()))
}

fn tuple_text(tuple: &[i32]) -> String {
    format!(
        "({})",
        tuple
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(",")
    )
}

impl QpspRequest {
    pub fn validate(&self) -> Result<(), SimulationError> {
        self.solver.validate().map_err(numerical_error)?;
        // The sweep is held to `.SP`'s frequency rule.
        crate::engine::ac::validate_ac_frequencies(&self.offsets_hz)?;
        if self.offsets_hz.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err(qpsp_error(
                "the sweep frequencies must be strictly increasing; sort them and remove repeats",
            ));
        }
        for (index, number) in self.ports.iter().enumerate() {
            if *number == 0 {
                return Err(qpsp_error(
                    "port numbers start at 1; list the circuit's port numbers in PORTS=",
                ));
            }
            if self.ports[..index].contains(number) {
                return Err(qpsp_error(format!(
                    "port {number} is listed twice in PORTS=; list each port once"
                )));
            }
        }
        if let QpspLattices::Listed(tuples) = &self.lattices {
            if tuples.is_empty() {
                return Err(qpsp_error(
                    "LATTICES=() lists no sideband; list at least one, or leave LATTICES= out for \
                     the all-zero sideband",
                ));
            }
            for (index, tuple) in tuples.iter().enumerate() {
                if tuples[..index].contains(tuple) {
                    return Err(qpsp_error(format!(
                        "sideband {} is listed twice in LATTICES=; list each sideband once",
                        tuple_text(tuple)
                    )));
                }
            }
        }
        Ok(())
    }
}

/// One reported port: its declared identity and the reference of its waves.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QpspPort {
    /// The port's declared `portnum`.
    pub number: usize,
    pub source_name: String,
    pub node_pos: String,
    pub node_neg: String,
    /// Reference impedance of the port's power waves, in ohms.
    pub z0: Value,
}

/// Scattering between every reported port and sideband, offset by offset.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QpspAnalysisResult {
    pub request: QpspRequest,
    pub operating_point_identity: String,
    pub tone_frequencies_hz: Vec<Value>,
    /// Reported ports; scattering index `i + 1` is `ports[i]`.
    pub ports: Vec<QpspPort>,
    /// Reported sideband vectors.
    pub lattices: Vec<Vec<i32>>,
    /// One row-major square matrix per offset. Channel `p * lattices.len() + l`
    /// is port `p` at sideband `l`, and entry `output * channels + input` is
    /// the wave leaving `output` for a unit wave entering `input`.
    pub scattering: Vec<Vec<Complex64>>,
    /// The largest normalized equation residual among the drives at each offset.
    pub normalized_residuals: Vec<Value>,
}

impl QpspAnalysisResult {
    /// Wave channels per matrix: reported ports times reported sidebands.
    pub fn channels(&self) -> usize {
        self.ports.len() * self.lattices.len()
    }

    /// The position of a reported sideband vector.
    pub fn lattice_index(&self, tuple: &[i32]) -> Option<usize> {
        self.lattices.iter().position(|entry| entry == tuple)
    }

    /// A coefficient's trace name, `S21[k=(1,-1),m=(0,0)]` for the wave
    /// leaving at sideband `k` for one entering at `m`, and plain `S21`
    /// between the all-zero sidebands. Ports are one-based report positions,
    /// joined by `_` past nine ports, as `.SP` names them.
    pub fn trace_name(
        &self,
        output_port: usize,
        output_lattice: usize,
        input_port: usize,
        input_lattice: usize,
    ) -> String {
        let (output, input) = (output_port + 1, input_port + 1);
        let base = if self.ports.len() <= 9 {
            format!("S{output}{input}")
        } else {
            format!("S{output}_{input}")
        };
        let (k, m) = (
            &self.lattices[output_lattice],
            &self.lattices[input_lattice],
        );
        if k.iter().chain(m).all(|index| *index == 0) {
            base
        } else {
            format!("{base}[k={},m={}]", tuple_text(k), tuple_text(m))
        }
    }

    /// S from `input_port` at sideband `input_lattice` to `output_port` at
    /// `output_lattice`, at offset `offset`. Ports and sidebands are zero-based
    /// positions in [`Self::ports`] and [`Self::lattices`].
    pub fn coefficient(
        &self,
        offset: usize,
        output_port: usize,
        output_lattice: usize,
        input_port: usize,
        input_lattice: usize,
    ) -> Complex64 {
        let bands = self.lattices.len();
        let channels = self.channels();
        self.scattering[offset]
            [(output_port * bands + output_lattice) * channels + input_port * bands + input_lattice]
    }

    /// Check a retained result's shape and finiteness before it is used.
    pub fn validate_retained_payload_with_abort(
        &self,
        limits: &crate::ResourceLimits,
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        check_abort(abort)?;
        self.request.validate()?;
        let channels = self.channels();
        let offsets = self.request.offsets_hz.len();
        let values = channels
            .saturating_mul(channels)
            .saturating_mul(offsets)
            .saturating_mul(2);
        crate::ResourceLimitError::ensure(
            crate::ResourceKind::ResultValues,
            values,
            limits.max_result_values,
        )?;
        let tones = self.tone_frequencies_hz.len();
        if channels == 0
            || tones < 2
            || self
                .tone_frequencies_hz
                .iter()
                .any(|f| !f.is_finite() || *f <= 0.0)
            || self.lattices.iter().any(|tuple| tuple.len() != tones)
            || self.scattering.len() != offsets
            || self.normalized_residuals.len() != offsets
            || self
                .normalized_residuals
                .iter()
                .any(|r| !r.is_finite() || *r < 0.0)
            || self
                .ports
                .iter()
                .any(|port| !port.z0.is_finite() || port.z0 <= 0.0)
        {
            return Err(qpsp_error("the retained result's shape is inconsistent"));
        }
        for matrix in &self.scattering {
            check_abort(abort)?;
            if matrix.len() != channels * channels
                || matrix
                    .iter()
                    .any(|v| !v.re.is_finite() || !v.im.is_finite())
            {
                return Err(qpsp_error(
                    "a retained scattering matrix has the wrong size or a non-finite value",
                ));
            }
        }
        Ok(())
    }
}

/// A port's place in the circuit and the references its waves are read in.
struct Plane {
    positive: Option<usize>,
    negative: Option<usize>,
    /// The MNA row of the port generator's branch equation.
    drive_row: usize,
    physical: Value,
    authored: Value,
}

fn resolve_lattices(
    lattices: &QpspLattices,
    grid: &crate::analysis::quasi_periodic::QuasiPeriodicGrid,
) -> Result<Vec<Vec<i32>>, SimulationError> {
    let config = grid.config();
    let tones = config.harmonics.len();
    let tuples = match lattices {
        QpspLattices::Zero => vec![vec![0; tones]],
        QpspLattices::Listed(tuples) => tuples.clone(),
        QpspLattices::All => grid.indices().to_vec(),
    };
    for tuple in &tuples {
        if tuple.len() != tones {
            return Err(qpsp_error(format!(
                "sideband {} has {} coordinates, but the .QPSS before it has {tones} tones; give \
                 each sideband one coordinate per tone",
                tuple_text(tuple),
                tuple.len()
            )));
        }
        if grid.index_of(tuple).is_none() {
            let harmonics = config
                .harmonics
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(",");
            let kept = match config.max_mixing_order {
                Some(order) => format!("HARMS=({harmonics}), MAXMIXING={order}"),
                None => format!("HARMS=({harmonics})"),
            };
            return Err(qpsp_error(format!(
                "sideband {} lies outside the harmonics the .QPSS before it keeps ({kept}); raise \
                 them on the .QPSS card or remove the sideband",
                tuple_text(tuple)
            )));
        }
    }
    Ok(tuples)
}

fn declared_ports_text(ports: &[MaterializedRfPort]) -> String {
    let numbers = ports
        .iter()
        .map(|port| port.port.number.to_string())
        .collect::<Vec<_>>();
    match numbers.as_slice() {
        [one] => format!("port {one}"),
        [rest @ .., last] => format!("ports {} and {last}", rest.join(", ")),
        [] => "no ports".into(),
    }
}

/// Positions in `rf_ports` of the reported ports, in report order.
fn select_ports(
    requested: &[usize],
    rf_ports: &[MaterializedRfPort],
) -> Result<Vec<usize>, SimulationError> {
    if requested.is_empty() {
        let mut order: Vec<usize> = (0..rf_ports.len()).collect();
        order.sort_by_key(|&index| rf_ports[index].port.number);
        return Ok(order);
    }
    requested
        .iter()
        .map(|&number| {
            rf_ports
                .iter()
                .position(|port| port.port.number == number)
                .ok_or_else(|| {
                    qpsp_error(format!(
                        "port {number} does not exist; the circuit declares {}. List declared \
                         ports in PORTS=, or add a port element with portnum={number} to the circuit",
                        declared_ports_text(rf_ports)
                    ))
                })
        })
        .collect()
}

fn network_error(error: NetworkError) -> QuasiPeriodicError {
    match error {
        NetworkError::Aborted => QuasiPeriodicError::Aborted,
        error => QuasiPeriodicError::Numerical(format!("QPSP wave extraction failed: {error}")),
    }
}

impl Engine {
    /// Scatter power waves through the exact retained driven QPSS orbit,
    /// without re-solving it.
    ///
    /// Ports are the circuit's own terminated port elements: their
    /// terminations load the steady state, so none can be added after it. When
    /// every port's termination equals its reference impedance, only the
    /// reported ports and sidebands are driven. Otherwise every port is driven
    /// at every sideband the lattice keeps, the whole matrix is converted to
    /// the reference impedances, and the reported part is taken from it, since
    /// a mismatched termination couples each reported wave to every other.
    pub fn run_qpsp_from_qpss_with_abort(
        &self,
        netlist: &Netlist,
        request: QpspRequest,
        point: &QpssOperatingPoint,
        abort: &dyn AbortSignal,
    ) -> Result<QpspAnalysisResult, SimulationError> {
        check_abort(abort)?;
        request.validate()?;
        if point.config().oscillator.is_some() {
            return Err(qpsp_error(
                "the .QPSS before it has a free-running tone (OSCTONE=), and QPSP runs only on a \
                 driven steady state; drive that tone with a source and remove OSCTONE=",
            ));
        }
        let engine = self.resolved_for_netlist(netlist);
        let producer = state::Producer::capture(netlist, &engine.config, point.config())?;
        let grid = engine.validate_qpss_operating_point_with_abort(netlist, point, abort)?;
        let lattices = resolve_lattices(&request.lattices, &grid)?;
        let built = engine.build_circuit_with_rf_ports(netlist, &[], abort)?;
        let (circuit, rf_ports) = (built.circuit, built.rf_ports);
        Self::ensure_analysis_capability(
            &circuit,
            crate::engine::CapabilityAnalysis::QuasiPeriodic,
        )?;
        if rf_ports.is_empty() {
            return Err(qpsp_error(
                "the circuit has no ports; add a port element (P with portnum= and z0=) to the \
                 circuit, so its termination is part of the steady state .QPSS solves",
            ));
        }
        let reported_ports = select_ports(&request.ports, &rf_ports)?;
        let mut solver = engine.qpss_circuit_solver(&circuit, &grid, true)?;
        let nodes = point.node_names().len();
        let node_row = |name: &str| -> Result<Option<usize>, SimulationError> {
            if netlist.ground_policy().is_ground(name.trim()) {
                return Ok(None);
            }
            point
                .node_names()
                .iter()
                .position(|node| node.eq_ignore_ascii_case(name.trim()))
                .map(Some)
                .ok_or_else(|| {
                    qpsp_error(format!(
                        "port node '{name}' is absent from the steady-state circuit"
                    ))
                })
        };
        let mut planes = Vec::with_capacity(rf_ports.len());
        for materialized in &rf_ports {
            check_abort(abort)?;
            let port = &materialized.port;
            if port.realization != PortRealization::Thevenin {
                return Err(qpsp_error(format!(
                    "port {} ({}) has no termination in the circuit; give it z0= so its \
                     termination is part of the steady state .QPSS solves",
                    port.number, port.source_name
                )));
            }
            let physical = crate::engine::sp::termination_impedance(&circuit, materialized, abort)?;
            let generator = Self::pac_input_port(&circuit, &port.source_name, nodes)?;
            let branch = generator
                .voltage_source_index
                .and_then(|index| solver.periodic_voltage_source_branch(index))
                .ok_or_else(|| {
                    qpsp_error(format!(
                        "port {} ({}) has no generator branch to drive",
                        port.number, port.source_name
                    ))
                })?;
            planes.push(Plane {
                positive: node_row(&port.node_pos)?,
                negative: node_row(&port.node_neg)?,
                drive_row: nodes + branch,
                physical,
                authored: port.z0,
            });
        }
        let lattice_indices = lattices
            .iter()
            .map(|tuple| {
                grid.index_of(tuple)
                    .expect("resolved sidebands are retained")
            })
            .collect::<Vec<_>>();
        let matched = planes.iter().all(|plane| plane.physical == plane.authored);
        let (solved_ports, solved_lattices) = if matched {
            (reported_ports.clone(), lattice_indices.clone())
        } else {
            ((0..planes.len()).collect(), (0..grid.len()).collect())
        };
        let bands = solved_lattices.len();
        let channels = solved_ports.len() * bands;
        let reported = reported_ports
            .iter()
            .flat_map(|port| {
                let port = solved_ports
                    .iter()
                    .position(|solved| solved == port)
                    .expect("reported ports are solved");
                lattice_indices.iter().map(move |lattice| (port, *lattice))
            })
            .map(|(port, lattice)| {
                port * bands
                    + solved_lattices
                        .iter()
                        .position(|solved| *solved == lattice)
                        .expect("reported sidebands are solved")
            })
            .collect::<Vec<_>>();
        let offsets = request.offsets_hz.len();
        let retained = reported
            .len()
            .saturating_mul(reported.len())
            .saturating_mul(offsets)
            .saturating_mul(2)
            .saturating_add(offsets.saturating_mul(2));
        let working = channels
            .saturating_mul(channels)
            .saturating_mul(2)
            .saturating_add(channels.saturating_mul(4));
        engine.ensure_result_values(retained.saturating_add(working))?;
        let mut limits = engine.config.resource_limits;
        limits.max_result_values = limits
            .max_result_values
            .saturating_sub(retained.saturating_add(working));
        let drives = solved_ports
            .iter()
            .flat_map(|&port| {
                let row = planes[port].drive_row;
                solved_lattices
                    .iter()
                    .map(move |&lattice| vec![(row, lattice, Complex64::ONE)])
            })
            .collect::<Vec<_>>();
        let references = |authored: bool| {
            solved_ports
                .iter()
                .flat_map(|&port| {
                    let plane = &planes[port];
                    let value = if authored {
                        plane.authored
                    } else {
                        plane.physical
                    };
                    std::iter::repeat_n(value, bands)
                })
                .collect::<Vec<_>>()
        };
        let (physical, authored) = (references(false), references(true));
        let mut scattering = Vec::with_capacity(offsets);
        let mut residuals = Vec::with_capacity(offsets);
        let mut matrix = SMatrix::new(0.0, channels);
        let mut residual: Value = 0.0;
        let mut voltages = Vec::with_capacity(channels);
        solver
            .visit_quasi_periodic_ac_drives_from_orbit_with_abort(
                grid.clone(),
                &request.solver,
                point.complete_spectra(),
                &request.offsets_hz,
                &drives,
                &limits,
                abort,
                |offset, column, solution: &QuasiPeriodicAcSolution| {
                    if column == 0 {
                        matrix = SMatrix::new(request.offsets_hz[offset], channels);
                        residual = 0.0;
                    }
                    voltages.clear();
                    for &port in &solved_ports {
                        let plane = &planes[port];
                        for &lattice in &solved_lattices {
                            let voltage = |row: Option<usize>| {
                                row.map_or(Complex64::ZERO, |row| solution.spectra[row][lattice])
                            };
                            voltages.push(voltage(plane.positive) - voltage(plane.negative));
                        }
                    }
                    let waves = s_column_from_port_voltages(&voltages, column, &physical)
                        .map_err(network_error)?;
                    for (row, wave) in waves.into_iter().enumerate() {
                        matrix.set(row + 1, column + 1, wave);
                    }
                    residual = residual.max(solution.normalized_residual);
                    if column + 1 == channels {
                        if !matched {
                            matrix
                                .renormalize_with_abort(&physical, &authored, abort)
                                .map_err(network_error)?;
                        }
                        let mut cells = Vec::with_capacity(reported.len() * reported.len());
                        for &output in &reported {
                            for &input in &reported {
                                cells.push(matrix.get(output + 1, input + 1));
                            }
                        }
                        scattering.push(cells);
                        residuals.push(residual);
                    }
                    Ok(())
                },
            )
            .map_err(numerical_error)?;
        if producer != state::Producer::capture(netlist, &engine.config, point.config())? {
            return Err(qpsp_error("the circuit changed during the analysis"));
        }
        check_abort(abort)?;
        let ports = reported_ports
            .iter()
            .map(|&index| {
                let port = &rf_ports[index].port;
                QpspPort {
                    number: port.number,
                    source_name: port.source_name.clone(),
                    node_pos: port.node_pos.clone(),
                    node_neg: port.node_neg.clone(),
                    z0: port.z0,
                }
            })
            .collect();
        Ok(QpspAnalysisResult {
            operating_point_identity: point.retained_identity().to_owned(),
            tone_frequencies_hz: grid.config().frequencies_hz.clone(),
            ports,
            lattices,
            scattering,
            normalized_residuals: residuals,
            request,
        })
    }
}
