//! Complete physical noise catalog on an authenticated independent-phase orbit.
use super::*;
use crate::ResourceLimits;
use crate::analysis::harmonic_balance::{ScaledNonnegative, normalize_scaled_noise_waveform};
use crate::analysis::quasi_periodic::{
    QuasiPeriodicNoiseSource as Source, QuasiPeriodicNoiseSpectrum as Spectrum,
    QuasiPeriodicTransform,
};
use crate::engine::hb::pnoise::{
    NativeNoiseWaveform, NativeNoiseWaveforms, VerilogANoiseSampler,
    checked_scaled_positive_product, pnoise_physical_constants,
};

fn error(message: impl Into<String>) -> SimulationError {
    SimulationError::Circuit(format!("QPNOISE: {}", message.into()))
}
fn core_error(error: SimulationError) -> QuasiPeriodicError {
    match error {
        SimulationError::Aborted => QuasiPeriodicError::Aborted,
        SimulationError::ResourceLimit(limit) => QuasiPeriodicError::ResourceLimit(limit),
        other => QuasiPeriodicError::InvalidCircuit(other.to_string()),
    }
}
fn direction(positive: usize, negative: usize, nodes: usize) -> Vec<(usize, Complex64)> {
    if positive == negative {
        return vec![];
    }
    let mut values = Vec::new();
    if positive < nodes {
        values.push((positive, Complex64::ONE));
    }
    if negative < nodes {
        values.push((negative, -Complex64::ONE));
    }
    values
}
fn white(name: String, injections: Vec<(usize, Complex64)>, density: ScaledNonnegative) -> Source {
    Source {
        name,
        injections,
        spectrum: Spectrum::White {
            density: vec![density.mantissa],
            binary_scale_exponent: density.exponent,
        },
    }
}
/// Give each waveform whose label an earlier one holds the first free
/// ordinal, `#2` on the second: quasi-periodic noise names every source
/// uniquely, ignoring case, and a generated model's unlabelled noise calls on
/// one branch share their mechanism's name, under which `.NOISE` sums them.
/// The ordinals stay internal: [`reported_contributors`] reports every
/// repeat under the label it repeats.
fn distinguish_repeated_labels(waveforms: &mut [NativeNoiseWaveform]) {
    let mut taken = std::collections::BTreeSet::new();
    for waveform in waveforms {
        let label = waveform.name.clone();
        let mut ordinal = 1_usize;
        while !taken.insert(waveform.name.trim().to_ascii_lowercase()) {
            ordinal += 1;
            waveform.name = format!("{label}#{ordinal}");
        }
    }
}

/// The contributors quasi-periodic noise reports for sources labelled
/// `labels`, in order of each one's first source: a source under its own
/// label, and a repeat [`distinguish_repeated_labels`] named
/// `{label}#{ordinal}` under the earlier label it repeats, as `.NOISE` sums
/// a model's repeated mechanism under one name. No contributor is named by
/// an ordinal.
pub(in crate::engine::hb) fn reported_contributors<'a>(
    labels: impl IntoIterator<Item = &'a str>,
) -> Vec<super::qpnoise::QpnoiseContributor> {
    let mut contributors: Vec<super::qpnoise::QpnoiseContributor> = Vec::new();
    let mut named = std::collections::BTreeMap::<String, usize>::new();
    for (index, label) in labels.into_iter().enumerate() {
        let repeated = label
            .rsplit_once('#')
            .filter(|(_, ordinal)| {
                !ordinal.starts_with('0')
                    && ordinal.bytes().all(|byte| byte.is_ascii_digit())
                    && ordinal.parse::<usize>().is_ok_and(|ordinal| ordinal >= 2)
            })
            .and_then(|(label, _)| named.get(&label.trim().to_ascii_lowercase()).copied());
        if let Some(contributor) = repeated {
            contributors[contributor].sources.push(index);
        } else {
            named.insert(label.trim().to_ascii_lowercase(), contributors.len());
            contributors.push(super::qpnoise::QpnoiseContributor {
                name: label.to_owned(),
                sources: vec![index],
            });
        }
    }
    contributors
}

/// A contributor's output covariance at one point, from each source's
/// `covariances` there: its one source's, or the sum of its sources', which
/// are independent.
pub(in crate::engine::hb) fn contributor_covariance(
    covariances: &[crate::analysis::quasi_periodic::QuasiPeriodicNoiseCovariance],
    sources: &[usize],
    abort: &dyn AbortSignal,
) -> Result<crate::analysis::quasi_periodic::QuasiPeriodicNoiseCovariance, SimulationError> {
    let members = sources
        .iter()
        .map(|&source| {
            covariances
                .get(source)
                .ok_or_else(|| error("a contributor names a source the point lacks"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    match members[..] {
        [] => Err(error("a contributor holds no source")),
        [covariance] => Ok(covariance.clone()),
        _ => {
            let members = members.into_iter().cloned().collect::<Vec<_>>();
            super::qpnoise::total_covariance(&members, members[0].outputs, abort)
        }
    }
}

fn add_scale(density: ScaledNonnegative, scale: i32) -> Result<ScaledNonnegative, SimulationError> {
    Ok(ScaledNonnegative {
        mantissa: density.mantissa,
        exponent: density
            .exponent
            .checked_add(scale)
            .ok_or_else(|| error("noise coefficient exponent exceeds signed range"))?,
    })
}
#[derive(Default)]
struct Catalog {
    sources: Vec<Source>,
    values: usize,
}
impl Catalog {
    fn check(&self, engine: &Engine, extra: usize) -> Result<(), SimulationError> {
        engine.ensure_result_values(self.values.saturating_add(extra))
    }
    fn remaining(&self, engine: &Engine) -> ResourceLimits {
        let mut limits = engine.config.resource_limits;
        limits.max_result_values = limits.max_result_values.saturating_sub(self.values);
        limits
    }
    fn push(&mut self, engine: &Engine, source: Source) -> Result<(), SimulationError> {
        if source.injections.is_empty()
            && !matches!(source.spectrum, Spectrum::Bsim4Correlated { .. })
        {
            return Ok(());
        }
        let spectrum = match &source.spectrum {
            Spectrum::Bsim4Correlated { waveform } => waveform.samples.len().saturating_mul(7),
            Spectrum::White { density, .. } => density.len(),
            Spectrum::PowerLaw {
                modulation,
                modulation_lattices,
                ..
            } => modulation.len().saturating_mul(2).saturating_add(
                modulation_lattices.as_ref().map_or(0, |tuples| {
                    tuples.iter().fold(0usize, |s, t| s.saturating_add(t.len()))
                }),
            ),
        };
        let values = spectrum
            .saturating_add(source.injections.len().saturating_mul(3))
            .saturating_add(8);
        self.check(engine, values)?;
        self.values = self.values.saturating_add(values);
        self.sources.push(source);
        Ok(())
    }
}

impl Engine {
    /// Physical source evidence for the exact retained QPSS producer. This
    /// authenticates the orbit; numerical projection still requires QPNOISE's
    /// adjoint solve, and this catalog alone is not an output noise result.
    #[cfg(test)]
    pub fn qpss_noise_sources_with_abort(
        &self,
        netlist: &Netlist,
        point: &QpssOperatingPoint,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Source>, SimulationError> {
        check_abort(abort)?;
        let engine = self.resolved_for_netlist(netlist);
        let producer = state::Producer::capture(netlist, &engine.config, point.config())?;
        let grid = engine.validate_qpss_operating_point_with_abort(netlist, point, abort)?;
        let circuit = engine.build_circuit_with_abort(netlist, abort)?;
        Self::ensure_analysis_capability(
            &circuit,
            crate::engine::CapabilityAnalysis::QuasiPeriodic,
        )?;
        let mut solver = engine.qpss_circuit_solver(&circuit, &grid, true)?;
        let sources = engine.prepare_quasi_periodic_noise_sources(
            &circuit,
            &mut solver,
            point,
            grid,
            &[],
            "qpnoise",
            abort,
        )?;
        if producer != state::Producer::capture(netlist, &engine.config, point.config())? {
            return Err(error("noise producer changed during sampling"));
        }
        check_abort(abort)?;
        Ok(sources)
    }

    /// Every noise mechanism of the circuit but the resistors named in
    /// `excluded_resistors`, which a caller accounts for itself: QPSP's port
    /// terminations, whose noise its channels' terminations already carry.
    /// `analysis`, `"qpnoise"` or `"qpsp"`, names the analysis a refusal of
    /// noise the catalog cannot sample names.
    #[expect(
        clippy::too_many_arguments,
        reason = "the circuit, its orbit, the exclusions and the analysis are independent inputs"
    )]
    pub(super) fn prepare_quasi_periodic_noise_sources(
        &self,
        circuit: &CircuitData,
        solver: &mut HbSolver,
        point: &QpssOperatingPoint,
        grid: Arc<QuasiPeriodicGrid>,
        excluded_resistors: &[String],
        analysis: &'static str,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Source>, SimulationError> {
        self.validate_cyclostationary_noise_circuit(circuit, analysis)?;
        let mut catalog = Catalog::default();
        self.quasi_periodic_resistor_noise(
            circuit,
            solver,
            point,
            &grid,
            excluded_resistors,
            &mut catalog,
            abort,
        )?;
        let compact = solver
            .quasi_periodic_device_noise_sources_with_abort(
                grid.clone(),
                point.complete_spectra(),
                self.config.temperature,
                pnoise_physical_constants(self.config.spice_dialect),
                &catalog.remaining(self),
                abort,
            )
            .map_err(numerical_error)?;
        for source in compact {
            check_abort(abort)?;
            catalog.push(self, source)?;
        }
        self.quasi_periodic_native_noise(
            circuit,
            solver,
            point,
            grid.clone(),
            &mut catalog,
            abort,
        )?;
        self.quasi_periodic_veriloga_noise(
            circuit,
            solver,
            point,
            grid,
            analysis,
            &mut catalog,
            abort,
        )?;
        Ok(catalog.sources)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the circuit, its orbit, the exclusions and the catalog are independent inputs"
    )]
    fn quasi_periodic_resistor_noise(
        &self,
        circuit: &CircuitData,
        solver: &HbSolver,
        point: &QpssOperatingPoint,
        grid: &QuasiPeriodicGrid,
        excluded_resistors: &[String],
        catalog: &mut Catalog,
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        let excluded = |name: &str| {
            excluded_resistors
                .iter()
                .any(|excluded| excluded.eq_ignore_ascii_case(name))
        };
        let nodes = circuit.num_nodes();
        let ambient = self.config.temperature;
        let kb = pnoise_physical_constants(self.config.spice_dialect).boltzmann;
        let shunt = circuit.global_shunt_conductance() - circuit.large_signal_shunt_conductance;
        if !shunt.is_finite() || shunt < 0.0 {
            return Err(error("RSHUNT conductance must be finite and nonnegative"));
        }
        if shunt > 0.0 {
            let q = checked_scaled_positive_product(&[4.0, kb, ambient, shunt], "QPNOISE RSHUNT")?;
            for node in 0..nodes {
                check_abort(abort)?;
                if !circuit.has_global_shunt_at(node) {
                    continue;
                }
                let name = point
                    .node_names()
                    .get(node)
                    .ok_or_else(|| error("RSHUNT node table differs from retained QPSS"))?;
                catalog.push(
                    self,
                    white(
                        format!("RSHUNT:{name} thermal"),
                        vec![(node, Complex64::ONE)],
                        q,
                    ),
                )?;
            }
        }
        for i in 0..circuit.resistors.len() {
            check_abort(abort)?;
            if !circuit.resistor_noise_enabled(i)
                || Self::bsim4_owns_periodic_resistor_noise(circuit, &circuit.resistors.names[i])
                || excluded(&circuit.resistors.names[i])
            {
                continue;
            }
            let name = &circuit.resistors.names[i];
            let g = circuit.resistors.small_signal_conductance(i);
            if !g.is_finite() || g < 0.0 {
                return Err(error(format!(
                    "resistor '{name}' has invalid noise conductance"
                )));
            }
            if g == 0.0 {
                continue;
            }
            let temperature = circuit.resistor_noise_temperature(i, ambient);
            if !temperature.is_finite() || temperature <= 0.0 {
                return Err(error(format!(
                    "resistor '{name}' noise temperature must be finite and positive"
                )));
            }
            let pos = Self::hb_node_to_solver_index(circuit.resistors.stamps[i].pp.row, nodes);
            let neg = Self::hb_node_to_solver_index(circuit.resistors.stamps[i].nn.row, nodes);
            let injections = direction(pos, neg, nodes);
            let q = checked_scaled_positive_product(&[4.0, kb, temperature, g], name)?;
            catalog.push(
                self,
                white(
                    Self::periodic_resistor_thermal_noise_name(circuit, i),
                    injections.clone(),
                    q,
                ),
            )?;
            if let Some(crate::circuit::ResistorFlickerNoise {
                coefficient,
                binary_scale,
                af: 2.0,
                ef,
            }) = circuit.resistors.flicker[i]
                && coefficient != 0.0
            {
                catalog.check(self, grid.len().saturating_mul(2).saturating_add(14))?;
                let dcg = circuit.resistors.conductances[i];
                let q = add_scale(
                    checked_scaled_positive_product(&[coefficient, dcg, dcg], name)?,
                    binary_scale,
                )?;
                let mut modulation = Vec::with_capacity(grid.len());
                for k in 0..grid.len() {
                    if k.is_multiple_of(256) {
                        check_abort(abort)?;
                    }
                    let v = |row: usize| {
                        if row >= nodes {
                            Complex64::ZERO
                        } else {
                            point.complete_spectra()[row][k]
                        }
                    };
                    let value = v(pos) - v(neg);
                    if !value.re.is_finite() || !value.im.is_finite() {
                        return Err(error("resistor modulation overflowed"));
                    }
                    modulation.push(value);
                }
                catalog.push(
                    self,
                    Source {
                        name: format!("{name} flicker"),
                        injections,
                        spectrum: Spectrum::PowerLaw {
                            coefficient: q.mantissa,
                            binary_scale_exponent: q.exponent,
                            exponent: ef,
                            modulation,
                            modulation_lattices: None,
                        },
                    },
                )?;
            }
        }
        let branches = solver
            .try_periodic_mna_branch_names()
            .map_err(|e| error(e.to_string()))?;
        for i in 0..circuit.resistor_branches.len() {
            check_abort(abort)?;
            if !circuit.branch_resistor_noise_enabled(i)
                || excluded(&circuit.resistor_branches.names[i])
            {
                continue;
            }
            let name = &circuit.resistor_branches.names[i];
            let r = circuit.resistor_branches.small_signal_resistances[i];
            if !r.is_finite() || r < 0.0 {
                return Err(error(format!(
                    "resistor '{name}' has invalid noise resistance"
                )));
            }
            if r == 0.0 {
                continue;
            }
            let temperature = circuit.resistor_branches.noise_temperature(i, ambient);
            if !temperature.is_finite() || temperature <= 0.0 {
                return Err(error(format!(
                    "resistor '{name}' noise temperature must be finite and positive"
                )));
            }
            let branch = circuit.resistor_branches.branch_indices[i]
                .checked_sub(1)
                .ok_or_else(|| error("invalid resistor branch ordinal"))?;
            if branches.get(branch) != Some(name) || point.branch_names().get(branch) != Some(name)
            {
                return Err(error("resistor branch differs from retained exact MNA"));
            }
            let injections = vec![(nodes + branch, Complex64::ONE)];
            // Series Thevenin noise: the resistor's own branch current includes
            // its intrinsic fluctuation, which a Norton-only probe would miss.
            let q = checked_scaled_positive_product(&[4.0, kb, temperature, r], name)?;
            catalog.push(
                self,
                white(format!("{name} thermal"), injections.clone(), q),
            )?;
            if let Some(crate::circuit::ResistorFlickerNoise {
                coefficient,
                binary_scale,
                af: 2.0,
                ef,
            }) = circuit.resistor_branches.flicker[i]
                && coefficient != 0.0
            {
                catalog.check(self, grid.len().saturating_mul(2).saturating_add(11))?;
                let q = add_scale(
                    checked_scaled_positive_product(&[coefficient, r, r], name)?,
                    binary_scale,
                )?;
                let modulation = point.complete_spectra()[nodes + branch].clone();
                catalog.push(
                    self,
                    Source {
                        name: format!("{name} flicker"),
                        injections,
                        spectrum: Spectrum::PowerLaw {
                            coefficient: q.mantissa,
                            binary_scale_exponent: q.exponent,
                            exponent: ef,
                            modulation,
                            modulation_lattices: None,
                        },
                    },
                )?;
            }
        }
        Ok(())
    }

    fn quasi_periodic_native_noise(
        &self,
        circuit: &CircuitData,
        solver: &mut HbSolver,
        point: &QpssOperatingPoint,
        grid: Arc<QuasiPeriodicGrid>,
        catalog: &mut Catalog,
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        let mut frames = None;
        solver
            .visit_quasi_periodic_native_noise_samples_with_abort(
                grid.clone(),
                point.complete_spectra(),
                &catalog.remaining(self),
                abort,
                |phase, count, devices, solution, remaining| {
                    let frames = frames.get_or_insert_with(|| {
                        NativeNoiseWaveforms::new(
                            circuit,
                            self.config.temperature,
                            remaining.max_result_values,
                        )
                    });
                    frames
                        .sample(self, phase, count, devices, solution, abort)
                        .map_err(core_error)
                },
            )
            .map_err(numerical_error)?;
        let Some(mut frames) = frames else {
            return Ok(());
        };
        // The correlated frames stay resident while the waveforms are pushed.
        let pending = frames
            .correlated
            .len()
            .saturating_mul(grid.sample_count())
            .saturating_mul(10);
        let waveforms = std::mem::take(&mut frames.waveforms);
        self.push_quasi_periodic_waveforms(waveforms, pending, point, &grid, catalog, abort)?;
        let mut frame_values = pending;
        for frame in frames.correlated {
            check_abort(abort)?;
            frame_values = frame_values.saturating_sub(grid.sample_count().saturating_mul(10));
            catalog.check(
                self,
                frame_values.saturating_add(grid.sample_count().saturating_mul(12)),
            )?;
            let (name, waveform) = frame.finish()?;
            catalog.push(
                self,
                Source {
                    name,
                    injections: vec![],
                    spectrum: Spectrum::Bsim4Correlated { waveform },
                },
            )?;
        }
        Ok(())
    }

    /// Every generated model's `white_noise` and `flicker_noise` processes,
    /// sampled at each point of the lattice of independent tone phases as
    /// periodic noise samples them at each collocation sample: on the
    /// solver's own sampled copy of the instance, at the orbit's value of
    /// every operator site it carries as an unknown of its own (see
    /// [`VerilogANoiseSampler`]).
    #[expect(
        clippy::too_many_arguments,
        reason = "the circuit, its orbit, the analysis and the catalog are independent inputs"
    )]
    fn quasi_periodic_veriloga_noise(
        &self,
        circuit: &CircuitData,
        solver: &mut HbSolver,
        point: &QpssOperatingPoint,
        grid: Arc<QuasiPeriodicGrid>,
        analysis: &'static str,
        catalog: &mut Catalog,
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        let Some(mut sampler) =
            VerilogANoiseSampler::new(circuit, solver, solver.fundamental_freq(), analysis)?
        else {
            return Ok(());
        };
        loop {
            let resolved = sampler.resolved();
            let mut failure = None;
            let visited = solver.visit_quasi_periodic_samples_with_abort(
                grid.clone(),
                point.complete_spectra(),
                &catalog.remaining(self),
                abort,
                |_, phase, count, solution, _| {
                    let sampled = if resolved {
                        sampler.sample(phase, count, solution)
                    } else {
                        sampler.record_derivatives(phase, count, solution)
                    };
                    sampled.map_err(|error| {
                        let message = error.to_string();
                        failure = Some(error);
                        QuasiPeriodicError::InvalidCircuit(message)
                    })
                },
            );
            if let Some(error) = failure {
                return Err(error);
            }
            visited.map_err(numerical_error)?;
            if resolved {
                break;
            }
            let mut transform = QuasiPeriodicTransform::new_with_abort(grid.clone(), abort)
                .map_err(numerical_error)?;
            sampler.differentiate(|samples| {
                let samples: Vec<_> = samples
                    .iter()
                    .map(|&sample| Complex64::new(sample, 0.0))
                    .collect();
                transform
                    .to_spectrum_with_abort(&samples, abort)
                    .and_then(|spectrum| grid.differentiate_with_abort(&spectrum, abort))
                    .and_then(|spectrum| transform.to_real_samples_with_abort(&spectrum, abort))
                    .map_err(numerical_error)
            })?;
        }
        let mut waveforms = sampler.finish();
        distinguish_repeated_labels(&mut waveforms);
        self.push_quasi_periodic_waveforms(waveforms, 0, point, &grid, catalog, abort)
    }

    /// Push each sampled waveform as one source: a white intensity over the
    /// lattice's phases, or a flicker law's amplitude as its complete
    /// spectrum. `pending` counts the values the caller holds resident
    /// beside the waveforms.
    fn push_quasi_periodic_waveforms(
        &self,
        waveforms: Vec<NativeNoiseWaveform>,
        pending: usize,
        point: &QpssOperatingPoint,
        grid: &Arc<QuasiPeriodicGrid>,
        catalog: &mut Catalog,
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        let unknowns = point.complete_spectra().len();
        let mut frame_values = waveforms.iter().fold(pending, |n, w| {
            n.saturating_add(w.samples.len().saturating_mul(2))
        });
        catalog.check(
            self,
            frame_values.saturating_add(grid.sample_count().saturating_mul(8)),
        )?;
        let mut transform =
            QuasiPeriodicTransform::new_with_abort(grid.clone(), abort).map_err(numerical_error)?;
        for mut frame in waveforms {
            check_abort(abort)?;
            let own = frame.samples.len().saturating_mul(2);
            frame_values = frame_values.saturating_sub(own);
            let mut injections = direction(
                frame.nodes[0].checked_sub(1).unwrap_or(usize::MAX),
                frame.nodes[1].checked_sub(1).unwrap_or(usize::MAX),
                point.node_names().len(),
            );
            // A Verilog-A process may reach branch rows, or several rows in
            // one proportion, beside or instead of one pair of nodes.
            for to in &frame.further_rows {
                let row = to
                    .row
                    .checked_sub(1)
                    .filter(|&row| row < unknowns)
                    .ok_or_else(|| {
                        error(format!(
                            "{} reaches a row outside the retained QPSS basis",
                            frame.name
                        ))
                    })?;
                // The sampler of these analyses refuses a gain through a `ddt`.
                let weight = Complex64::new(to.gain, 0.0);
                match injections.iter_mut().find(|(existing, _)| *existing == row) {
                    Some((_, value)) => *value += weight,
                    None => injections.push((row, weight)),
                }
            }
            injections.retain(|&(_, value)| value != Complex64::ZERO);
            if injections.is_empty() {
                continue;
            }
            let mut nonzero = false;
            for (i, sample) in frame.samples.iter_mut().enumerate() {
                if i.is_multiple_of(256) {
                    check_abort(abort)?;
                }
                nonzero |= sample.mantissa != 0.0;
                if frame.frequency_exponent.is_some() {
                    sample.mantissa = (sample.mantissa
                        * if sample.exponent.rem_euclid(2) == 0 {
                            1.0
                        } else {
                            2.0
                        })
                    .sqrt();
                    sample.exponent = sample.exponent.div_euclid(2);
                }
            }
            if !nonzero {
                continue;
            }
            let extra = frame_values
                .saturating_add(own)
                .saturating_add(frame.samples.len())
                .saturating_add(grid.sample_count().saturating_mul(8));
            catalog.check(self, extra)?;
            let (samples, exponent) = normalize_scaled_noise_waveform(&frame.samples)
                .map_err(|e| error(format!("{}: {e}", frame.name)))?;
            check_abort(abort)?;
            let spectrum = if let Some(power) = frame.frequency_exponent {
                let mut limits = catalog.remaining(self);
                limits.max_result_values = limits.max_result_values.saturating_sub(extra);
                let full = transform
                    .to_complete_real_spectrum_with_abort(&samples, &limits, abort)
                    .map_err(numerical_error)?;
                Spectrum::PowerLaw {
                    coefficient: 1.0,
                    exponent: power,
                    binary_scale_exponent: exponent
                        .checked_mul(2)
                        .ok_or_else(|| error("native amplitude exponent exceeds signed range"))?,
                    modulation: full.coefficients,
                    modulation_lattices: Some(full.tuples),
                }
            } else {
                Spectrum::White {
                    density: samples,
                    binary_scale_exponent: exponent,
                }
            };
            catalog.push(
                self,
                Source {
                    name: frame.name,
                    injections,
                    spectrum,
                },
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
