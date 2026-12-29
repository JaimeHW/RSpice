//! Port scattering between the sidebands of one retained, driven QPSS orbit.
//!
//! Every port is driven, one sideband at a time, through the Thevenin
//! generator its termination already forms in the steady-state circuit, and
//! the waves are read off the port voltages exactly as `.SP` reads them.
//!
//! The ports' own noise waves come from QPNOISE's adjoint route on the same
//! orbit, observed as PSP observes them: one noise wave per port and
//! sideband, without the ports' terminations, whose noise reaches every
//! channel through the scattering matrix instead. Mixed mode pairs the
//! reported ports in report order and changes both to differential and
//! common waves, as PSP pairs its ports.
mod card;
mod noise;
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

/// The two channels a QPSP run's noise parameters are read between, and the
/// temperatures they refer to.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QpspNoiseReference {
    /// One-based report position of the input port. With mixed mode the
    /// positions count d1, c1, d2, c2, … as 1, 2, 3, 4, ….
    pub input_port: usize,
    /// One-based report position of the output port, counted as the input's.
    pub output_port: usize,
    /// The input's sideband; `None` is the all-zero sideband.
    pub input_lattice: Option<Vec<i32>>,
    /// The output's sideband; `None` is the all-zero sideband.
    pub output_lattice: Option<Vec<i32>>,
    /// The source temperature the noise figure refers to, in kelvin.
    pub reference_temperature_kelvin: Value,
    /// Every other channel's matched termination, in kelvin. Zero silences
    /// them; it does not change their impedance.
    pub termination_temperature_kelvin: Value,
    /// In place of `termination_temperature_kelvin`, every other channel's
    /// termination at its own port's noise temperature, and the output
    /// port, the load, silent on every sideband: the noise factor
    /// (No^2 - Nl^2)/Ns^2 Spectre's psp, hbsp and qpsp report.
    #[serde(default)]
    pub terminations_at_ports: bool,
    /// A second desired input sideband at the input port, whose source is
    /// at the reference temperature, for the double-sideband noise figure.
    pub image_lattice: Option<Vec<i32>>,
}

impl Default for QpspNoiseReference {
    fn default() -> Self {
        Self {
            input_port: 1,
            output_port: 2,
            input_lattice: None,
            output_lattice: None,
            reference_temperature_kelvin: 290.0,
            termination_temperature_kelvin: 290.0,
            terminations_at_ports: false,
            image_lattice: None,
        }
    }
}

/// Whether two sidebands are the same vector, `None` being the all-zero one.
fn same_sideband(left: &Option<Vec<i32>>, right: &Option<Vec<i32>>) -> bool {
    let zero = |tuple: &[i32]| tuple.iter().all(|index| *index == 0);
    match (left, right) {
        (None, None) => true,
        (Some(tuple), None) | (None, Some(tuple)) => zero(tuple),
        (Some(left), Some(right)) => left == right,
    }
}

impl QpspNoiseReference {
    /// Refuse a reference no circuit could satisfy; `ports` is the reported
    /// port count when the request lists its ports.
    pub fn validate(&self, ports: Option<usize>) -> Result<(), SimulationError> {
        for (keyword, port) in [("NOISEIN", self.input_port), ("NOISEOUT", self.output_port)] {
            if port == 0 {
                return Err(qpsp_error(format!(
                    "{keyword}= counts the reported ports from 1; give a report position"
                )));
            }
            if let Some(count) = ports.filter(|count| port > *count) {
                return Err(qpsp_error(format!(
                    "{keyword}={port} is past the {count} reported ports; give a report \
                     position from 1 to {count}"
                )));
            }
        }
        if self.input_port == self.output_port
            && same_sideband(&self.input_lattice, &self.output_lattice)
        {
            return Err(qpsp_error(
                "the noise input and output are the same channel; give NOISEOUT= another port \
                 or NOISEOUTLATTICE= another sideband",
            ));
        }
        if !self.reference_temperature_kelvin.is_finite()
            || self.reference_temperature_kelvin <= 0.0
        {
            return Err(qpsp_error("TREF= must be a positive temperature in kelvin"));
        }
        if !self.termination_temperature_kelvin.is_finite()
            || self.termination_temperature_kelvin < 0.0
        {
            return Err(qpsp_error(
                "TUNUSED= must be a temperature in kelvin, zero or above",
            ));
        }
        if let Some(image) = &self.image_lattice {
            let image = Some(image.clone());
            if same_sideband(&image, &self.input_lattice) {
                return Err(qpsp_error(
                    "IMAGELATTICE= is the input's own sideband; give the image another sideband",
                ));
            }
            if self.input_port == self.output_port && same_sideband(&image, &self.output_lattice) {
                return Err(qpsp_error(
                    "IMAGELATTICE= is the output's channel; give the image another sideband",
                ));
            }
        }
        let lengths = [
            &self.input_lattice,
            &self.output_lattice,
            &self.image_lattice,
        ]
        .into_iter()
        .flatten()
        .map(Vec::len)
        .collect::<Vec<_>>();
        if lengths
            .iter()
            .any(|length| *length < 2 || *length != lengths[0])
        {
            return Err(qpsp_error(
                "the noise sidebands need one coordinate per .QPSS tone, at least two, and the \
                 same number in each",
            ));
        }
        Ok(())
    }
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
    /// Pair the reported ports in report order, (1,2), (3,4), …, and report
    /// differential and common waves in place of each pair's own.
    #[serde(default)]
    pub mixed_mode: bool,
    /// Report the intrinsic noise-wave correlations between the reported
    /// channels.
    #[serde(default)]
    pub noise_correlations: bool,
    /// Report two-port noise parameters between two channels; needs the
    /// noise correlations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub noise_reference: Option<QpspNoiseReference>,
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
        if self.mixed_mode && !self.ports.len().is_multiple_of(2) {
            return Err(qpsp_error(format!(
                "MIXEDMODE=YES pairs the reported ports in report order, and PORTS= lists {}; \
                 list an even number of ports",
                self.ports.len()
            )));
        }
        if let Some(reference) = &self.noise_reference {
            if !self.noise_correlations {
                return Err(qpsp_error(
                    "noise parameters are derived from the noise correlations; set DONOISE=YES, \
                     or remove NOISEIN= and NOISEOUT=",
                ));
            }
            reference.validate((!self.ports.is_empty()).then_some(self.ports.len()))?;
            if reference.terminations_at_ports && self.mixed_mode {
                return Err(qpsp_error(
                    "TUNUSED=PORTS reads each port's own termination, and MIXEDMODE=YES mixes \
                     two ports into each wave; give TUNUSED= a temperature",
                ));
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

/// Two-port noise parameters at one offset, between the channels the
/// request's noise reference names.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QpspNoiseParameters {
    /// Equivalent noise resistance, in ohms, against the input channel's
    /// reference.
    pub noise_resistance_ohm: Value,
    /// Single-sideband noise factor from a matched source.
    pub noise_factor: Value,
    pub minimum_noise_factor: Value,
    /// The source reflection, against the input channel's reference, that
    /// gives the minimum noise factor.
    pub optimum_source_reflection: Complex64,
    /// Double-sideband noise factor, when the reference names an image.
    pub double_sideband_noise_factor: Option<Value>,
}

/// Scattering between every reported port and sideband, offset by offset.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QpspAnalysisResult {
    pub request: QpspRequest,
    pub operating_point_identity: String,
    pub tone_frequencies_hz: Vec<Value>,
    /// Reported ports; scattering index `i + 1` is `ports[i]`. With mixed
    /// mode, position `2j` is the differential and `2j + 1` the common wave
    /// of the pair `ports[2j]`, `ports[2j + 1]`.
    pub ports: Vec<QpspPort>,
    /// Reported sideband vectors.
    pub lattices: Vec<Vec<i32>>,
    /// One row-major square matrix per offset. Channel `p * lattices.len() + l`
    /// is port `p` at sideband `l`, and entry `output * channels + input` is
    /// the wave leaving `output` for a unit wave entering `input`.
    pub scattering: Vec<Vec<Complex64>>,
    /// The largest normalized equation residual among the drives at each offset.
    pub normalized_residuals: Vec<Value>,
    /// The intrinsic noise waves' correlations `E[c_r conj(c_c)]`, in W/Hz,
    /// without the ports' own terminations: one row-major matrix per offset,
    /// in the channel order and basis of [`Self::scattering`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub noise_correlations: Option<Vec<Vec<Complex64>>>,
    /// The noise parameters at each offset, between the channels the
    /// request's noise reference names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub noise_parameters: Option<Vec<QpspNoiseParameters>>,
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

    /// The `[k=…,m=…]` a trace between two sidebands carries: nothing between
    /// the all-zero sidebands.
    fn sideband_suffix(&self, output_lattice: usize, input_lattice: usize) -> String {
        let (k, m) = (
            &self.lattices[output_lattice],
            &self.lattices[input_lattice],
        );
        if k.iter().chain(m).all(|index| *index == 0) {
            String::new()
        } else {
            format!("[k={},m={}]", tuple_text(k), tuple_text(m))
        }
    }

    /// The two ports a coefficient joins: `21` as `.SP` names them, joined
    /// by `_` past nine or always for a noise wave, as PSP joins `Cw2_1`;
    /// with mixed mode `dc21`, the modes and then the pairs.
    fn port_pair(&self, output_port: usize, input_port: usize, noise: bool) -> String {
        let join = |output: usize, input: usize, count: usize| {
            if noise || count > 9 {
                format!("{output}_{input}")
            } else {
                format!("{output}{input}")
            }
        };
        if self.request.mixed_mode {
            let mode = |port: usize| if port.is_multiple_of(2) { 'd' } else { 'c' };
            format!(
                "{}{}{}",
                mode(output_port),
                mode(input_port),
                join(
                    output_port / 2 + 1,
                    input_port / 2 + 1,
                    self.ports.len() / 2
                )
            )
        } else {
            join(output_port + 1, input_port + 1, self.ports.len())
        }
    }

    /// A coefficient's trace name, `S21[k=(1,-1),m=(0,0)]` for the wave
    /// leaving at sideband `k` for one entering at `m`, and plain `S21`
    /// between the all-zero sidebands. Ports are one-based report positions,
    /// joined by `_` past nine ports, as `.SP` names them; with mixed mode
    /// they are `Sdc21`, as PSP names its modal waves.
    pub fn trace_name(
        &self,
        output_port: usize,
        output_lattice: usize,
        input_port: usize,
        input_lattice: usize,
    ) -> String {
        format!(
            "S{}{}",
            self.port_pair(output_port, input_port, false),
            self.sideband_suffix(output_lattice, input_lattice)
        )
    }

    /// A noise correlation's trace name, `Cw2_1[k=(1,-1),m=(0,0)]` or
    /// `Cwdc2_1`, as PSP names its noise waves.
    pub fn noise_trace_name(
        &self,
        output_port: usize,
        output_lattice: usize,
        input_port: usize,
        input_lattice: usize,
    ) -> String {
        format!(
            "Cw{}{}",
            self.port_pair(output_port, input_port, true),
            self.sideband_suffix(output_lattice, input_lattice)
        )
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
        self.scattering[offset][self.entry(output_port, output_lattice, input_port, input_lattice)]
    }

    /// The intrinsic noise-wave correlation between two reported channels at
    /// `offset`, in W/Hz, when the run reports its noise correlations.
    pub fn noise_correlation(
        &self,
        offset: usize,
        output_port: usize,
        output_lattice: usize,
        input_port: usize,
        input_lattice: usize,
    ) -> Option<Complex64> {
        let entry = self.entry(output_port, output_lattice, input_port, input_lattice);
        self.noise_correlations
            .as_ref()
            .map(|matrices| matrices[offset][entry])
    }

    fn entry(
        &self,
        output_port: usize,
        output_lattice: usize,
        input_port: usize,
        input_lattice: usize,
    ) -> usize {
        let bands = self.lattices.len();
        let channels = self.channels();
        (output_port * bands + output_lattice) * channels + input_port * bands + input_lattice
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
        let matrices = 1 + usize::from(self.noise_correlations.is_some());
        let values = channels
            .saturating_mul(channels)
            .saturating_mul(offsets)
            .saturating_mul(2)
            .saturating_mul(matrices)
            .saturating_add(offsets.saturating_mul(8));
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
            || (self.request.mixed_mode
                && (!self.ports.len().is_multiple_of(2)
                    || self
                        .ports
                        .chunks_exact(2)
                        .any(|pair| pair[0].z0.to_bits() != pair[1].z0.to_bits())))
            || self.noise_correlations.is_some() != self.request.noise_correlations
            || self.noise_parameters.is_some() != self.request.noise_reference.is_some()
        {
            return Err(qpsp_error("the retained result's shape is inconsistent"));
        }
        let finite = |v: &Complex64| v.re.is_finite() && v.im.is_finite();
        for matrix in self
            .scattering
            .iter()
            .chain(self.noise_correlations.iter().flatten())
        {
            check_abort(abort)?;
            if matrix.len() != channels * channels || !matrix.iter().all(finite) {
                return Err(qpsp_error(
                    "a retained scattering or noise matrix has the wrong size or a non-finite \
                     value",
                ));
            }
        }
        if let Some(matrices) = &self.noise_correlations
            && matrices.len() != offsets
        {
            return Err(qpsp_error("the retained result's shape is inconsistent"));
        }
        if let (Some(parameters), Some(reference)) =
            (&self.noise_parameters, &self.request.noise_reference)
            && (parameters.len() != offsets
                || reference.input_port > self.ports.len()
                || reference.output_port > self.ports.len()
                || parameters.iter().any(|p| {
                    !p.noise_resistance_ohm.is_finite()
                        || p.noise_resistance_ohm < 0.0
                        || !p.minimum_noise_factor.is_finite()
                        || p.minimum_noise_factor < 1.0
                        || !p.noise_factor.is_finite()
                        || p.noise_factor < p.minimum_noise_factor - 1e-10
                        || !finite(&p.optimum_source_reflection)
                        || p.double_sideband_noise_factor.is_some()
                            != reference.image_lattice.is_some()
                        || p.double_sideband_noise_factor
                            .is_some_and(|f| !f.is_finite() || f < 1.0)
                }))
        {
            return Err(qpsp_error(
                "the retained noise parameters are inconsistent with their request",
            ));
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
    /// The temperature the termination makes its noise at, zero when it
    /// is noiseless.
    noise_temperature: Value,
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
        resolve_sideband("sideband", tuple, grid)?;
    }
    Ok(tuples)
}

/// The lattice index of one sideband, refused in the words of what names it
/// when the `.QPSS` keeps no such sideband.
fn resolve_sideband(
    what: &str,
    tuple: &[i32],
    grid: &crate::analysis::quasi_periodic::QuasiPeriodicGrid,
) -> Result<usize, SimulationError> {
    let config = grid.config();
    let tones = config.harmonics.len();
    if tuple.len() != tones {
        return Err(qpsp_error(format!(
            "{what} {} has {} coordinates, but the .QPSS before it has {tones} tones; give \
             each sideband one coordinate per tone",
            tuple_text(tuple),
            tuple.len()
        )));
    }
    grid.index_of(tuple).ok_or_else(|| {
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
        qpsp_error(format!(
            "{what} {} lies outside the harmonics the .QPSS before it keeps ({kept}); raise \
             them on the .QPSS card or remove the sideband",
            tuple_text(tuple)
        ))
    })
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

/// Refuse a mixed-mode pairing whose two ports do not share one reference:
/// their differential and common waves would have no single impedance.
fn validate_mixed_mode_pairs(
    reported: &[usize],
    rf_ports: &[MaterializedRfPort],
) -> Result<(), SimulationError> {
    if !reported.len().is_multiple_of(2) {
        return Err(qpsp_error(format!(
            "MIXEDMODE=YES pairs the reported ports in report order, and the run reports {} \
             ports; report an even number in PORTS=",
            reported.len()
        )));
    }
    for pair in reported.chunks_exact(2) {
        let (first, second) = (&rf_ports[pair[0]].port, &rf_ports[pair[1]].port);
        if first.z0.to_bits() != second.z0.to_bits() {
            return Err(qpsp_error(format!(
                "MIXEDMODE=YES pairs port {} with port {}, whose references differ ({} and {} \
                 ohms); give the two ports one z0",
                first.number, second.number, first.z0, second.z0
            )));
        }
        if !(2.0 * first.z0).is_finite() || 0.5 * first.z0 <= 0.0 {
            return Err(qpsp_error(format!(
                "port {}'s reference has no finite differential and common impedance",
                first.number
            )));
        }
    }
    Ok(())
}

/// The noise reference resolved against the run: report positions from
/// zero, and lattice indices.
#[derive(Debug, Clone, Copy)]
struct NoiseChannels {
    input_port: usize,
    output_port: usize,
    input_lattice: usize,
    output_lattice: usize,
    image_lattice: Option<usize>,
}

fn resolve_noise_channels(
    reference: &QpspNoiseReference,
    grid: &crate::analysis::quasi_periodic::QuasiPeriodicGrid,
    reported: usize,
) -> Result<NoiseChannels, SimulationError> {
    reference.validate(Some(reported))?;
    let tones = grid.config().harmonics.len();
    let zero = vec![0; tones];
    let lattice = |what: &str, tuple: &Option<Vec<i32>>| {
        resolve_sideband(what, tuple.as_deref().unwrap_or(&zero), grid)
    };
    Ok(NoiseChannels {
        input_port: reference.input_port - 1,
        output_port: reference.output_port - 1,
        input_lattice: lattice("the noise input sideband", &reference.input_lattice)?,
        output_lattice: lattice("the noise output sideband", &reference.output_lattice)?,
        image_lattice: reference
            .image_lattice
            .as_ref()
            .map(|tuple| resolve_sideband("the image sideband", tuple, grid))
            .transpose()?,
    })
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
    /// reported ports and sidebands are driven. Otherwise, and whenever noise
    /// parameters are asked for, every port is driven at every sideband the
    /// lattice keeps, the whole matrix is converted to the reference
    /// impedances, and the reported part is taken from it, since a
    /// mismatched termination couples each reported wave to every other, and
    /// every channel's termination noise reaches the noise parameters' output.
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
        let (engine, ref netlist) = self.resolved_for_periodic(netlist, abort)?;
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
        if request.mixed_mode {
            validate_mixed_mode_pairs(&reported_ports, &rf_ports)?;
        }
        let noise_channels = request
            .noise_reference
            .as_ref()
            .map(|reference| resolve_noise_channels(reference, &grid, reported_ports.len()))
            .transpose()?;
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
            let noise_temperature = crate::engine::sp::termination_noise_temperature(
                &circuit,
                materialized,
                self.config.temperature,
            )?;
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
                noise_temperature,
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
        let (solved_ports, solved_lattices) = if matched && noise_channels.is_none() {
            (reported_ports.clone(), lattice_indices.clone())
        } else {
            ((0..planes.len()).collect(), (0..grid.len()).collect())
        };
        let bands = solved_lattices.len();
        let channels = solved_ports.len() * bands;
        let solved_port = |port: usize| {
            solved_ports
                .iter()
                .position(|solved| *solved == port)
                .expect("reported ports are solved")
        };
        let solved_lattice = |lattice: usize| {
            solved_lattices
                .iter()
                .position(|solved| *solved == lattice)
                .expect("reported sidebands are solved")
        };
        let reported = reported_ports
            .iter()
            .flat_map(|&port| {
                let port = solved_port(port);
                lattice_indices
                    .iter()
                    .map(move |&lattice| port * bands + solved_lattice(lattice))
            })
            .collect::<Vec<_>>();
        // The whole matrix at every offset is kept for the noise waves when
        // the terminations mix every channel into each, and for the noise
        // parameters, whose output every termination's noise reaches.
        let keep_whole = noise_channels.is_some() || (request.noise_correlations && !matched);
        let offsets = request.offsets_hz.len();
        let reported_values = reported.len().saturating_mul(reported.len());
        let retained = reported_values
            .saturating_mul(offsets)
            .saturating_mul(2)
            .saturating_mul(1 + usize::from(request.noise_correlations))
            .saturating_add(offsets.saturating_mul(10))
            .saturating_add(if keep_whole {
                channels
                    .saturating_mul(channels)
                    .saturating_mul(offsets)
                    .saturating_mul(2)
            } else {
                0
            });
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
        let mut whole = Vec::with_capacity(if keep_whole { offsets } else { 0 });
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
                        let mut cells = Vec::with_capacity(reported_values);
                        for &output in &reported {
                            for &input in &reported {
                                cells.push(matrix.get(output + 1, input + 1));
                            }
                        }
                        scattering.push(cells);
                        residuals.push(residual);
                        if keep_whole {
                            whole.push(matrix.clone());
                        }
                    }
                    Ok(())
                },
            )
            .map_err(numerical_error)?;
        let reported_bands = lattice_indices.len();
        if request.mixed_mode {
            for cells in &mut scattering {
                check_abort(abort)?;
                *cells = noise::to_mixed_mode(cells, reported_ports.len(), reported_bands, abort)?;
            }
        }
        let noise = if request.noise_correlations {
            let excluded = rf_ports
                .iter()
                .map(|port| port.termination.clone())
                .collect::<Vec<_>>();
            Some(
                engine.qpsp_noise_waves(
                    noise::Setup {
                        circuit: &circuit,
                        point,
                        grid: &grid,
                        request: &request,
                        planes: &planes,
                        excluded: &excluded,
                        solved_ports: &solved_ports,
                        solved_lattices: &solved_lattices,
                        reported_ports: &reported_ports,
                        reported_lattices: &lattice_indices,
                        whole: &whole,
                        matched,
                        channels: noise_channels,
                        port_references: reported_ports
                            .iter()
                            .map(|&port| rf_ports[port].port.z0)
                            .collect(),
                        limits,
                    },
                    &mut solver,
                    abort,
                )?,
            )
        } else {
            None
        };
        drop(whole);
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
        let (noise_correlations, noise_parameters) = match noise {
            Some(noise) => (Some(noise.correlations), noise.parameters),
            None => (None, None),
        };
        Ok(QpspAnalysisResult {
            operating_point_identity: point.retained_identity().to_owned(),
            tone_frequencies_hz: grid.config().frequencies_hz.clone(),
            ports,
            lattices,
            scattering,
            normalized_residuals: residuals,
            noise_correlations,
            noise_parameters,
            request,
        })
    }
}
