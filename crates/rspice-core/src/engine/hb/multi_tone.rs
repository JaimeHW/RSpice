//! A multi-tone sine source as a periodic drive: each of its tones lands on a
//! frequency the analysis keeps, or the run is refused before it solves.

use super::*;
use crate::analysis::quasi_periodic::QuasiPeriodicGrid;
use crate::netlist::MultiTone;

/// The multi-tone sine inside `spec`, through the wrappers a source card can
/// put around its waveform.
pub(super) fn multi_tone_of(spec: &SourceSpec) -> Option<&MultiTone> {
    match spec {
        SourceSpec::MultiTone(source) => Some(source),
        SourceSpec::Distortion { inner, .. }
        | SourceSpec::RfPort { inner, .. }
        | SourceSpec::DcTransient {
            transient: inner, ..
        }
        | SourceSpec::AcTransient {
            transient: inner, ..
        }
        | SourceSpec::DcAcTransient {
            transient: inner, ..
        } => multi_tone_of(inner),
        _ => None,
    }
}

/// The refusal for a tone of `source` at `frequency` that `analysis`, run on
/// `fundamentals`, does not carry.
fn off_basis_tone(
    source: &str,
    frequency: Value,
    analysis: &str,
    fundamentals: &[Value],
) -> String {
    let named: Vec<String> = fundamentals
        .iter()
        .map(|&f| super::drive::hertz(f))
        .collect();
    let fundamentals = match named.as_slice() {
        [] => String::new(),
        [only] => only.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    };
    format!(
        "{source}'s tone at {} is neither a fundamental of the {analysis} ({fundamentals}) \
         nor a mixing product it keeps; add the tone to the analysis or remove it from {source}",
        super::drive::hertz(frequency)
    )
}

/// The harmonic of the common basis `fundamental` a tone at `frequency` sits
/// on, when the basis keeps it.
fn basis_harmonic(frequency: Value, fundamental: Value, num_harmonics: usize) -> Option<usize> {
    let ratio = frequency / fundamental;
    let rounded = ratio.round();
    let relative_error = (ratio - rounded).abs() / rounded.abs().max(1.0);
    (ratio.is_finite() && rounded >= 1.0 && relative_error <= 1.0e-9)
        .then_some(rounded as usize)
        .filter(|&harmonic| harmonic <= num_harmonics)
}

/// The multi-tone sines of a built circuit, by source name, held apart from
/// the circuit, so a pass that builds a deck before the run can ask what a
/// harmonic-balance run of it would refuse.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MultiToneSources(Vec<(String, MultiTone)>);

impl MultiToneSources {
    /// Every multi-tone sine of `circuit`.
    pub fn of(circuit: &CircuitData) -> Self {
        Self(
            multi_tone_sources(circuit)
                .map(|(name, source)| (name.clone(), source.clone()))
                .collect(),
        )
    }

    /// Whether the circuit has none.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The source a harmonic-balance run on `config` refuses before it
    /// solves, because a tone of its multi-tone sine is off the analysis's
    /// basis, and the run's sentence naming the source and the tone. `None`
    /// when every tone lands, and when the run refuses `config` for a reason
    /// of its own.
    pub fn harmonic_balance_refusal(&self, config: &HbConfig) -> Option<(&str, String)> {
        let drive_tones = Engine::hb_collect_drive_tones(config).ok()?;
        self.0.iter().find_map(|(name, source)| {
            match Engine::hb_check_multi_tone(name, source, config, &drive_tones) {
                Ok(()) => None,
                Err(SimulationError::Circuit(sentence)) => Some((name.as_str(), sentence)),
                Err(other) => Some((name.as_str(), other.to_string())),
            }
        })
    }

    /// The source a quasi-periodic steady-state run on `config` refuses
    /// before it solves, because a tone of its multi-tone sine is not in the
    /// run's tone lattice, and the run's sentence naming the source and the
    /// tone. `None` when every tone lands, and when the run refuses `config`
    /// for a reason of its own, a lattice larger than `limits` allow among
    /// them.
    pub fn quasi_periodic_refusal(
        &self,
        config: &QpssConfig,
        limits: &crate::ResourceLimits,
    ) -> Option<(&str, String)> {
        if self.0.is_empty() {
            return None;
        }
        config.validate_configuration().ok()?;
        let grid = QuasiPeriodicGrid::new_with_abort(
            config.grid.clone(),
            limits,
            &crate::abort_signal::NoAbort,
        )
        .ok()?;
        self.0.iter().find_map(|(name, source)| {
            Some((
                name.as_str(),
                quasi_periodic_off_basis(name, source, &grid)?,
            ))
        })
    }
}

/// Every independent source of `circuit` that is a multi-tone sine, by name.
fn multi_tone_sources(circuit: &CircuitData) -> impl Iterator<Item = (&String, &MultiTone)> {
    circuit
        .voltage_sources
        .names
        .iter()
        .zip(&circuit.voltage_sources.source_specs)
        .chain(
            circuit
                .current_sources
                .names
                .iter()
                .zip(&circuit.current_sources.source_specs),
        )
        .filter_map(|(name, spec)| Some((name, spec.as_ref().and_then(multi_tone_of)?)))
}

impl Engine {
    /// Refuse a periodic analysis on `fundamental` in which a multi-tone sine
    /// has a tone that is no harmonic of it, naming the source and the tone.
    pub(in crate::engine::hb) fn hb_validate_multi_tone_harmonics(
        circuit: &CircuitData,
        fundamental: Value,
    ) -> Result<(), SimulationError> {
        for (name, source) in multi_tone_sources(circuit) {
            for tone in source.sounding_tones() {
                if basis_harmonic(tone.frequency, fundamental, usize::MAX).is_none() {
                    return Err(SimulationError::Circuit(off_basis_tone(
                        name,
                        tone.frequency,
                        "periodic steady state",
                        &[fundamental],
                    )));
                }
            }
        }
        Ok(())
    }

    /// Refuse a harmonic-balance run in which a driven multi-tone sine has a
    /// tone off the analysis's basis, naming the source and the tone. A source
    /// no tone drives contributes only its offset and is not checked.
    pub(in crate::engine::hb) fn hb_validate_multi_tone_sources(
        circuit: &CircuitData,
        config: &HbConfig,
        drive_tones: &[HbDriveTone],
    ) -> Result<(), SimulationError> {
        for (name, source) in multi_tone_sources(circuit) {
            Self::hb_check_multi_tone(name, source, config, drive_tones)?;
        }
        Ok(())
    }

    /// Refuse a harmonic-balance run in which the multi-tone sine `name`,
    /// when a tone drives it, has a tone off the analysis's basis.
    fn hb_check_multi_tone(
        name: &str,
        source: &MultiTone,
        config: &HbConfig,
        drive_tones: &[HbDriveTone],
    ) -> Result<(), SimulationError> {
        if Self::hb_drive_harmonics_for_source(drive_tones, name).is_empty() {
            return Ok(());
        }
        for tone in source.sounding_tones() {
            if basis_harmonic(
                tone.frequency,
                config.fundamental_freq,
                config.num_harmonics,
            )
            .is_none()
            {
                let fundamentals: Vec<Value> = if config.tones.is_empty() {
                    vec![config.fundamental_freq]
                } else {
                    config.tones.iter().map(|tone| tone.frequency).collect()
                };
                return Err(SimulationError::Circuit(off_basis_tone(
                    name,
                    tone.frequency,
                    "harmonic balance",
                    &fundamentals,
                )));
            }
        }
        Ok(())
    }

    /// The highest basis harmonic a multi-tone sine drives on `fundamental`.
    pub(in crate::engine::hb) fn hb_multi_tone_required_harmonic(
        source: &MultiTone,
        fundamental: Value,
    ) -> Result<usize, SimulationError> {
        source
            .sounding_tones()
            .map(|tone| {
                basis_harmonic(tone.frequency, fundamental, usize::MAX).ok_or_else(|| {
                    SimulationError::Circuit(off_basis_tone(
                        "a multi-tone sine",
                        tone.frequency,
                        "periodic analysis",
                        &[fundamental],
                    ))
                })
            })
            .try_fold(0, |highest, harmonic| Ok(highest.max(harmonic?)))
    }

    /// A multi-tone sine's spectrum on the basis: its offset, and each tone as
    /// a cosine-reference phasor on the harmonic it lands on. A source no tone
    /// drives contributes only its offset, as a single-tone SIN does.
    pub(in crate::engine::hb) fn hb_multi_tone_spectrum(
        source: &MultiTone,
        config: &HbConfig,
        driven: bool,
    ) -> Result<HbSourceSpectrum, SimulationError> {
        if !driven || source.sounding_tones().next().is_none() {
            return Ok(HbSourceSpectrum {
                dc: source.offset,
                harmonics: Vec::new(),
            });
        }
        if source.damping != 0.0 {
            return Err(HbError::InvalidConfig(
                "HB requires periodic sources; a damped multi-tone SIN is not periodic".to_string(),
            )
            .into());
        }
        let mut harmonics = Vec::new();
        for tone in source.sounding_tones() {
            let harmonic = basis_harmonic(
                tone.frequency,
                config.fundamental_freq,
                config.num_harmonics,
            )
            .ok_or_else(|| {
                SimulationError::Circuit(off_basis_tone(
                    "a multi-tone sine",
                    tone.frequency,
                    "harmonic balance",
                    &[config.fundamental_freq],
                ))
            })?;
            // The SIN's sine reference is a quarter turn behind the solver's
            // cosine reference, and the delay turns each tone by its own
            // frequency.
            let phase = tone.phase
                - std::f64::consts::FRAC_PI_2
                - std::f64::consts::TAU * tone.frequency * source.delay;
            harmonics.push((harmonic, tone.amplitude, phase));
        }
        Self::hb_merge_source_harmonics(&mut harmonics);
        Ok(HbSourceSpectrum {
            dc: source.offset,
            harmonics,
        })
    }
}

/// Refuse a quasi-periodic run in which a multi-tone sine has a tone the tone
/// lattice does not hold, naming the source and the tone.
pub(super) fn check_quasi_periodic_tones(
    name: &str,
    spec: &SourceSpec,
    grid: &QuasiPeriodicGrid,
) -> Result<(), SimulationError> {
    multi_tone_of(spec)
        .and_then(|source| quasi_periodic_off_basis(name, source, grid))
        .map_or(Ok(()), |sentence| Err(SimulationError::Circuit(sentence)))
}

/// The refusal for the first tone of `source` the tone lattice does not
/// hold, if one is not held.
fn quasi_periodic_off_basis(
    name: &str,
    source: &MultiTone,
    grid: &QuasiPeriodicGrid,
) -> Option<String> {
    let tone = source
        .sounding_tones()
        .find(|tone| grid.clock_tuple(tone.frequency).is_err())?;
    Some(off_basis_tone(
        name,
        tone.frequency,
        "quasi-periodic steady state",
        &grid.config().frequencies_hz,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_refusal_names_the_source_the_tone_and_the_fundamentals() {
        assert_eq!(
            off_basis_tone("V1", 1.5e6, "harmonic balance", &[1e6, 1.01e6]),
            "V1's tone at 1.5 MHz is neither a fundamental of the harmonic balance \
             (1 MHz and 1.01 MHz) nor a mixing product it keeps; add the tone to the analysis \
             or remove it from V1"
        );
    }

    #[test]
    fn a_tone_lands_only_on_a_kept_harmonic_of_the_basis() {
        assert_eq!(basis_harmonic(1.01e6, 1e4, 303), Some(101));
        assert_eq!(basis_harmonic(1.01e6, 1e4, 100), None);
        assert_eq!(basis_harmonic(1.015e6, 1e4, 303), None);
    }
}
