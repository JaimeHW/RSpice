//! QPSP's port noise waves, observed through QPNOISE's adjoint route.
//!
//! Each port channel's noise wave is the observation PSP makes of it: at a
//! matched port `V/sqrt(Z)`, and at a mismatched one the combination
//! `c' = (A - S'B)c` of every channel's port voltage that carries the wave to
//! the authored reference. The ports' own terminations are left out of the
//! sources; their noise reaches the noise parameters through the scattering
//! matrix, as PSP adds it.
use super::*;
use crate::analysis::quasi_periodic::{QuasiPeriodicNoiseConfig, QuasiPeriodicNoisePoint};
use crate::analysis::s_param::{
    PortNoiseChannels, PortNoiseTemperatures, derive_port_noise_between_channels_with_abort,
};

/// What the noise solve shares with the scattering sweep before it.
pub(super) struct Setup<'a> {
    pub circuit: &'a CircuitData,
    pub point: &'a QpssOperatingPoint,
    pub grid: &'a Arc<QuasiPeriodicGrid>,
    pub request: &'a QpspRequest,
    pub planes: &'a [Plane],
    /// The ports' termination resistors, whose noise is added analytically.
    pub excluded: &'a [String],
    pub solved_ports: &'a [usize],
    pub solved_lattices: &'a [usize],
    pub reported_ports: &'a [usize],
    pub reported_lattices: &'a [usize],
    /// The whole solved matrix at each offset, at the authored references,
    /// when a mismatched termination or the noise parameters need it.
    pub whole: &'a [SMatrix],
    pub matched: bool,
    pub channels: Option<NoiseChannels>,
    /// The authored reference of each reported port, in report order.
    pub port_references: Vec<Value>,
    pub limits: crate::ResourceLimits,
}

/// The reported noise-wave correlations and, when asked for, the noise
/// parameters, offset by offset.
pub(super) struct NoiseWaves {
    pub correlations: Vec<Vec<Complex64>>,
    pub parameters: Option<Vec<QpspNoiseParameters>>,
}

/// `T M Tᵀ` for the orthogonal `T` that turns the first port of each pair
/// into the differential wave `(first − second)/√2` and the second into the
/// common wave `(first + second)/√2`, at every sideband; `pairs` are port
/// slots in a row-major `count × count` matrix of `bands` sidebands per port.
fn mix_pairs(
    matrix: &mut [Complex64],
    count: usize,
    bands: usize,
    pairs: &[(usize, usize)],
    abort: &dyn AbortSignal,
) -> Result<(), SimulationError> {
    let half = std::f64::consts::FRAC_1_SQRT_2;
    for &(first, second) in pairs {
        for band in 0..bands {
            check_abort(abort)?;
            let (a, b) = (first * bands + band, second * bands + band);
            for column in 0..count {
                let (x, y) = (matrix[a * count + column], matrix[b * count + column]);
                matrix[a * count + column] = (x - y) * half;
                matrix[b * count + column] = (x + y) * half;
            }
            for row in 0..count {
                let (x, y) = (matrix[row * count + a], matrix[row * count + b]);
                matrix[row * count + a] = (x - y) * half;
                matrix[row * count + b] = (x + y) * half;
            }
        }
    }
    Ok(())
}

/// A reported matrix with its ports paired in report order, (1,2), (3,4), …,
/// the way PSP pairs its ports: differential in the first slot of each pair
/// and common in the second.
pub(super) fn to_mixed_mode(
    matrix: &[Complex64],
    ports: usize,
    bands: usize,
    abort: &dyn AbortSignal,
) -> Result<Vec<Complex64>, SimulationError> {
    let pairs = (0..ports / 2)
        .map(|pair| (2 * pair, 2 * pair + 1))
        .collect::<Vec<_>>();
    let mut converted = matrix.to_vec();
    mix_pairs(&mut converted, ports * bands, bands, &pairs, abort)?;
    Ok(converted)
}

/// Every source's covariance at one offset, summed with compensation.
fn total_covariance(
    point: &QuasiPeriodicNoisePoint,
    count: usize,
    abort: &dyn AbortSignal,
) -> Result<Vec<Complex64>, QuasiPeriodicError> {
    let entries = count * count;
    let mut sums = vec![Complex64::ZERO; entries];
    let mut corrections = vec![Complex64::ZERO; entries];
    for source in &point.source_covariances {
        if abort.is_aborted() {
            return Err(QuasiPeriodicError::Aborted);
        }
        if source.outputs != count || source.values.len() != entries {
            return Err(QuasiPeriodicError::Numerical(
                "QPSP: a noise source's covariance differs from the observed channels".into(),
            ));
        }
        for (index, value) in source.values.iter().enumerate() {
            crate::numerics::compensated_add(
                &mut sums[index].re,
                &mut corrections[index].re,
                value.re,
            );
            crate::numerics::compensated_add(
                &mut sums[index].im,
                &mut corrections[index].im,
                value.im,
            );
        }
    }
    sums.iter_mut()
        .zip(corrections)
        .map(|(sum, correction)| {
            let total = *sum + correction;
            if total.re.is_finite() && total.im.is_finite() {
                Ok(total)
            } else {
                Err(QuasiPeriodicError::Numerical(
                    "QPSP: the noise covariance overflowed".into(),
                ))
            }
        })
        .collect()
}

impl Engine {
    /// The intrinsic noise waves of the reported channels and, when the
    /// request names two channels, the noise parameters between them.
    pub(super) fn qpsp_noise_waves(
        &self,
        setup: Setup<'_>,
        solver: &mut HbSolver,
        abort: &dyn AbortSignal,
    ) -> Result<NoiseWaves, SimulationError> {
        let Setup {
            circuit,
            point,
            grid,
            request,
            planes,
            excluded,
            solved_ports,
            solved_lattices,
            reported_ports,
            reported_lattices,
            whole,
            matched,
            channels,
            port_references,
            limits,
        } = setup;
        let sources = self.prepare_quasi_periodic_noise_sources(
            circuit,
            solver,
            point,
            grid.clone(),
            excluded,
            "qpsp",
            abort,
        )?;
        // The reported sidebands come first, so the reported block of the
        // observed matrix keeps the scattering matrix's channel order.
        let mut observed = reported_lattices.to_vec();
        if let Some(channels) = channels {
            for lattice in [channels.input_lattice, channels.output_lattice] {
                if !observed.contains(&lattice) {
                    observed.push(lattice);
                }
            }
        }
        let bands = observed.len();
        let ports = reported_ports.len();
        let count = ports * bands;
        let rows = point.complete_spectra().len();
        crate::ResourceLimitError::ensure(
            crate::ResourceKind::ResultValues,
            count
                .saturating_mul(rows)
                .saturating_mul(grid.len())
                .saturating_add(count.saturating_mul(count))
                .saturating_mul(2),
            limits.max_result_values,
        )?;
        let solved_bands = solved_lattices.len();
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
                .expect("observed sidebands are solved")
        };
        // One observation per observed channel. `offset` names the whole
        // matrix a mismatched termination mixes the channel's wave through.
        let observation = |offset: Option<usize>,
                           channel: usize|
         -> Result<Vec<Vec<Complex64>>, SimulationError> {
            let (port, lattice) = (reported_ports[channel / bands], observed[channel % bands]);
            let mut vector = vec![vec![Complex64::ZERO; grid.len()]; rows];
            // The kernel reads y = cᴴx, so each weight enters conjugated.
            let mut add = |plane: &Plane, lattice: usize, weight: Complex64| {
                if let Some(row) = plane.positive {
                    vector[row][lattice] += weight.conj();
                }
                if let Some(row) = plane.negative {
                    vector[row][lattice] -= weight.conj();
                }
            };
            let Some(offset) = offset else {
                let plane = &planes[port];
                add(
                    plane,
                    lattice,
                    Complex64::new(1.0 / plane.authored.sqrt(), 0.0),
                );
                return Ok(vector);
            };
            let scattering = &whole[offset];
            let row = solved_port(port) * solved_bands + solved_lattice(lattice);
            for (position, &column_port) in solved_ports.iter().enumerate() {
                let plane = &planes[column_port];
                let root_z = plane.authored.sqrt();
                for (band, &column_lattice) in solved_lattices.iter().enumerate() {
                    let column = position * solved_bands + band;
                    // b = S a + c; a' = A a + B b and b' = B a + A b give
                    // c' = (A − S'B)c, with c = V/sqrt(R) at the physical
                    // matched loads, as PSP observes its noise waves.
                    let s = scattering.get(row + 1, column + 1);
                    let weight = if plane.physical == plane.authored {
                        if row == column {
                            Complex64::new(1.0 / root_z, 0.0)
                        } else {
                            Complex64::ZERO
                        }
                    } else if row == column {
                        (Complex64::ONE - s) * (0.5 / root_z)
                            + (Complex64::ONE + s) * (0.5 * root_z / plane.physical)
                    } else {
                        s * (0.5 * root_z / plane.physical - 0.5 / root_z)
                    };
                    if !weight.re.is_finite() || !weight.im.is_finite() {
                        return Err(qpsp_error(
                            "the noise-wave projection overflowed at a mismatched port",
                        ));
                    }
                    if weight != Complex64::ZERO {
                        add(plane, column_lattice, weight);
                    }
                }
            }
            Ok(vector)
        };
        let tones = grid.config().harmonics.len();
        let config = |frequencies_hz: Vec<Value>| QuasiPeriodicNoiseConfig {
            frequencies_hz,
            frequency_lattice: vec![0; tones],
            input_lattices: grid.indices().to_vec(),
            linear: request.solver.linear.clone(),
        };
        let offsets = request.offsets_hz.len();
        let mut totals = Vec::with_capacity(offsets);
        let mut consume =
            |_: usize, noise_point: QuasiPeriodicNoisePoint| -> Result<(), QuasiPeriodicError> {
                totals.push(total_covariance(&noise_point, count, abort)?);
                Ok(())
            };
        if matched {
            let observations = (0..count)
                .map(|channel| observation(None, channel))
                .collect::<Result<Vec<_>, _>>()?;
            solver
                .visit_quasi_periodic_noise_from_orbit_with_abort(
                    grid.clone(),
                    &config(request.offsets_hz.clone()),
                    point.complete_spectra(),
                    None,
                    &observations,
                    &sources,
                    &limits,
                    abort,
                    &mut consume,
                )
                .map_err(numerical_error)?;
        } else {
            // A mismatched termination's projection follows S' at each
            // offset, so each offset has its own observations.
            for (offset, &offset_hz) in request.offsets_hz.iter().enumerate() {
                let observations = (0..count)
                    .map(|channel| observation(Some(offset), channel))
                    .collect::<Result<Vec<_>, _>>()?;
                solver
                    .visit_quasi_periodic_noise_from_orbit_with_abort(
                        grid.clone(),
                        &config(vec![offset_hz]),
                        point.complete_spectra(),
                        None,
                        &observations,
                        &sources,
                        &limits,
                        abort,
                        &mut consume,
                    )
                    .map_err(numerical_error)?;
            }
        }
        if totals.len() != offsets {
            return Err(qpsp_error(
                "the noise solve returned a different number of offsets",
            ));
        }
        let reported_bands = reported_lattices.len();
        let boltzmann =
            crate::engine::hb::pnoise::pnoise_physical_constants(self.config.spice_dialect)
                .boltzmann;
        let mut correlations = Vec::with_capacity(offsets);
        let mut parameters = channels.map(|_| Vec::with_capacity(offsets));
        for (offset, total) in totals.into_iter().enumerate() {
            check_abort(abort)?;
            let total = if request.mixed_mode {
                to_mixed_mode(&total, ports, bands, abort)?
            } else {
                total
            };
            let mut cells = Vec::with_capacity(ports * reported_bands * ports * reported_bands);
            for output in 0..ports * reported_bands {
                let output = output / reported_bands * bands + output % reported_bands;
                for input in 0..ports * reported_bands {
                    let input = input / reported_bands * bands + input % reported_bands;
                    cells.push(total[output * count + input]);
                }
            }
            correlations.push(cells);
            let (Some(channels), Some(parameters), Some(reference)) =
                (channels, &mut parameters, &request.noise_reference)
            else {
                continue;
            };
            let mut scattering = whole[offset].clone();
            if request.mixed_mode {
                let size = solved_ports.len() * solved_bands;
                let mut cells = Vec::with_capacity(size * size);
                for row in 0..size {
                    for column in 0..size {
                        cells.push(scattering.get(row + 1, column + 1));
                    }
                }
                let pairs = reported_ports
                    .chunks_exact(2)
                    .map(|pair| (solved_port(pair[0]), solved_port(pair[1])))
                    .collect::<Vec<_>>();
                mix_pairs(&mut cells, size, solved_bands, &pairs, abort)?;
                for (index, value) in cells.into_iter().enumerate() {
                    scattering.set(index / size + 1, index % size + 1, value);
                }
            }
            // With mixed mode a report position names the differential or
            // common wave that sits in its port's slot.
            let channel = |report: usize, lattice: usize| {
                solved_port(reported_ports[report]) * solved_bands + solved_lattice(lattice)
            };
            let observed_channel = |report: usize, lattice: usize| {
                report * bands
                    + observed
                        .iter()
                        .position(|entry| *entry == lattice)
                        .expect("the noise channels are observed")
            };
            let (input, output) = (
                observed_channel(channels.input_port, channels.input_lattice),
                observed_channel(channels.output_port, channels.output_lattice),
            );
            let intrinsic = [
                [total[input * count + input], total[input * count + output]],
                [
                    total[output * count + input],
                    total[output * count + output],
                ],
            ];
            // Each other channel's termination at its own port's noise
            // temperature, and the load silent on every sideband.
            let at_ports = reference.terminations_at_ports.then(|| {
                let load = solved_port(reported_ports[channels.output_port]);
                solved_ports
                    .iter()
                    .enumerate()
                    .flat_map(|(slot, &plane)| {
                        let kelvin = if slot == load {
                            0.0
                        } else {
                            planes[plane].noise_temperature
                        };
                        std::iter::repeat_n(kelvin, solved_bands)
                    })
                    .collect::<Vec<_>>()
            });
            let reference_ohm = port_references[channels.input_port];
            let input_reference_ohm = match (request.mixed_mode, channels.input_port % 2) {
                (false, _) => reference_ohm,
                (true, 0) => 2.0 * reference_ohm,
                (true, _) => 0.5 * reference_ohm,
            };
            let derived = derive_port_noise_between_channels_with_abort(
                &scattering,
                intrinsic,
                PortNoiseChannels {
                    input: channel(channels.input_port, channels.input_lattice),
                    output: channel(channels.output_port, channels.output_lattice),
                    image: channels
                        .image_lattice
                        .map(|lattice| channel(channels.input_port, lattice)),
                },
                input_reference_ohm,
                PortNoiseTemperatures {
                    reference_kelvin: reference.reference_temperature_kelvin,
                    termination_kelvin: reference.termination_temperature_kelvin,
                    termination_by_channel: at_ports.as_deref(),
                },
                boltzmann,
                abort,
            )
            .map_err(|error| match error {
                NetworkError::Aborted => SimulationError::Aborted,
                error => qpsp_error(format!(
                    "the noise parameters at {} Hz: {error}",
                    request.offsets_hz[offset]
                )),
            })?;
            let noise = derived.single_sideband;
            parameters.push(QpspNoiseParameters {
                noise_resistance_ohm: noise.noise_resistance,
                noise_factor: noise.noise_factor,
                minimum_noise_factor: noise.minimum_noise_factor,
                optimum_source_reflection: noise.optimum_source_reflection,
                double_sideband_noise_factor: derived.double_sideband_noise_factor,
            });
        }
        Ok(NoiseWaves {
            correlations,
            parameters,
        })
    }
}
