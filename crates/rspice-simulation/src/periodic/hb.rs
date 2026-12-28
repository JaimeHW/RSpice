//! Harmonic-balance request validation and canonical engine configuration.

use crate::error::{ServiceRunError, ServiceRunResult, ensure_not_aborted};
use rspice_core::Value;
use rspice_core::abort_signal::AbortSignal;
#[cfg(test)]
use rspice_core::abort_signal::NoAbort;

/// Harmonic Balance run configuration passed from the simulation pipeline.
#[derive(Debug, Clone)]
pub struct HbToneRunConfig {
    pub frequency: Value,
    pub harmonics: usize,
    pub source: Option<String>,
    pub name: Option<String>,
}

impl HbToneRunConfig {
    pub fn new(frequency: Value, harmonics: usize) -> Self {
        Self {
            frequency,
            harmonics,
            source: None,
            name: None,
        }
    }
}

/// Harmonic Balance run configuration passed from the simulation pipeline.
#[derive(Debug, Clone)]
pub struct HbRunConfig {
    pub tones: Vec<HbToneRunConfig>,
    pub reltol: Value,
    pub abstol: Value,
    pub max_iterations: usize,
    pub damping: Value,
    pub min_damping: Value,
    pub oversample: usize,
    pub collocation_points: Option<usize>,
    /// The highest intermodulation order several tones are solved to. `None`
    /// keeps each tone's own harmonics and no more.
    pub max_mixing_order: Option<usize>,
    pub use_krylov: bool,
    pub gmres_restart: usize,
    pub source_stepping: bool,
    pub use_exact_jacobian: bool,
    pub verbose: bool,
}

impl Default for HbRunConfig {
    fn default() -> Self {
        Self {
            tones: vec![HbToneRunConfig::new(1e9, 9)],
            reltol: 1e-6,
            abstol: 1e-12,
            max_iterations: 100,
            damping: 1.0,
            min_damping: 0.01,
            oversample: 2,
            collocation_points: None,
            max_mixing_order: Some(5),
            use_krylov: false,
            gmres_restart: 30,
            source_stepping: false,
            use_exact_jacobian: true,
            verbose: false,
        }
    }
}

impl HbRunConfig {
    #[cfg(test)]
    fn validate(&self) -> Result<(), String> {
        self.validate_with_abort(&NoAbort)
            .map_err(|error| error.to_string())
    }

    pub fn validate_with_abort(&self, abort: &dyn AbortSignal) -> ServiceRunResult<()> {
        ensure_not_aborted(abort)?;
        if self.tones.is_empty() {
            return Err(ServiceRunError::Failure(
                "HB requires at least one tone".to_string(),
            ));
        }
        for (idx, tone) in self.tones.iter().enumerate() {
            ensure_not_aborted(abort)?;
            if !tone.frequency.is_finite() || tone.frequency <= 0.0 {
                return Err(ServiceRunError::Failure(format!(
                    "HB tone {} frequency must be positive",
                    idx + 1
                )));
            }
            if tone.harmonics == 0 {
                return Err(ServiceRunError::Failure(format!(
                    "HB tone {} harmonics must be > 0",
                    idx + 1
                )));
            }
        }
        if !self.reltol.is_finite() || self.reltol <= 0.0 {
            return Err(ServiceRunError::Failure(
                "HB reltol must be > 0".to_string(),
            ));
        }
        if !self.abstol.is_finite() || self.abstol <= 0.0 {
            return Err(ServiceRunError::Failure(
                "HB abstol must be > 0".to_string(),
            ));
        }
        if self.max_iterations == 0 {
            return Err(ServiceRunError::Failure(
                "HB max_iterations must be > 0".to_string(),
            ));
        }
        if !self.damping.is_finite() || self.damping <= 0.0 || self.damping > 1.0 {
            return Err(ServiceRunError::Failure(
                "HB damping must be in (0, 1]".to_string(),
            ));
        }
        if !self.min_damping.is_finite()
            || self.min_damping <= 0.0
            || self.min_damping > self.damping
        {
            return Err(ServiceRunError::Failure(
                "HB min_damping must be in (0, damping]".to_string(),
            ));
        }
        if self.oversample == 0 {
            return Err(ServiceRunError::Failure(
                "HB oversample must be > 0".to_string(),
            ));
        }
        if self.gmres_restart == 0 {
            return Err(ServiceRunError::Failure(
                "HB gmres_restart must be > 0".to_string(),
            ));
        }
        ensure_not_aborted(abort)?;
        Ok(())
    }
}

/// The engine's configuration for `config`, on the basis the engine places
/// its tones on, checked by the engine's own rules.
pub fn build_core_hb_config(
    config: &HbRunConfig,
    abort: &dyn AbortSignal,
) -> ServiceRunResult<rspice_core::analysis::HbConfig> {
    use rspice_core::analysis::{HbConfig, HbTone};

    config.validate_with_abort(abort)?;
    let mut core_tones = Vec::with_capacity(config.tones.len());
    for (idx, tone) in config.tones.iter().enumerate() {
        ensure_not_aborted(abort)?;
        let mut hb_tone = HbTone::new(tone.frequency, tone.harmonics.max(1));
        if let Some(name) = tone
            .name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            hb_tone = hb_tone.with_name(name.to_string());
        } else {
            hb_tone = hb_tone.with_name(format!("tone{}", idx + 1));
        }
        if let Some(source) = tone
            .source
            .as_deref()
            .map(str::trim)
            .filter(|source| !source.is_empty())
        {
            hb_tone = hb_tone.with_source(source.to_string());
        }
        core_tones.push(hb_tone);
    }
    let refused = |error| ServiceRunError::Failure(format!("HB {error}"));
    let mut hb_config = HbConfig::multi_tone(core_tones);
    if let Some(order) = config.max_mixing_order {
        hb_config = hb_config.with_mixing_order(order).map_err(refused)?;
    }
    hb_config = hb_config
        .with_tolerance(config.reltol)
        .with_max_iterations(config.max_iterations)
        .with_damping(config.damping)
        .with_oversample(config.oversample);
    if let Some(points) = config.collocation_points {
        hb_config = hb_config.with_collocation_points(points);
    }
    hb_config.abstol = config.abstol;
    hb_config.min_damping = config.min_damping;
    hb_config.use_krylov = config.use_krylov;
    hb_config.gmres_restart = config.gmres_restart;
    hb_config.source_stepping = config.source_stepping;
    hb_config.use_exact_jacobian = config.use_exact_jacobian;
    hb_config.verbose = config.verbose;
    hb_config.validate().map_err(refused)?;

    ensure_not_aborted(abort)?;
    Ok(hb_config)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    struct AbortOnPoll {
        abort_on: usize,
        polls: AtomicUsize,
    }

    impl AbortSignal for AbortOnPoll {
        fn is_aborted(&self) -> bool {
            self.polls.fetch_add(1, Ordering::Relaxed) + 1 >= self.abort_on
        }
    }

    /// Every solver control the form authors arrives at the engine's own
    /// configuration, and arrives at its own field.
    ///
    /// Each value is distinct and none is a default, so a control that stopped
    /// at this crate's run configuration, or landed on the neighbouring field
    /// of the same type, is visible here. `build_core_hb_config` is the last
    /// hop: what it returns is what `HbEngine` solves with.
    #[test]
    fn every_hb_solver_control_reaches_the_engine_config() {
        let config = HbRunConfig {
            tones: vec![HbToneRunConfig::new(2.0e9, 6)],
            reltol: 1.0e-7,
            abstol: 1.0e-11,
            max_iterations: 42,
            damping: 0.5,
            min_damping: 0.25,
            oversample: 8,
            collocation_points: Some(37),
            max_mixing_order: Some(7),
            use_krylov: true,
            gmres_restart: 16,
            source_stepping: true,
            use_exact_jacobian: false,
            verbose: true,
        };

        let core = build_core_hb_config(&config, &NoAbort).expect("the run configuration resolves");

        assert_eq!(core.tolerance, config.reltol);
        assert_eq!(core.abstol, config.abstol);
        assert_eq!(core.max_iterations, config.max_iterations);
        assert_eq!(core.damping, config.damping);
        assert_eq!(core.min_damping, config.min_damping);
        assert_eq!(core.oversample_factor, config.oversample);
        assert_eq!(core.collocation_points, config.collocation_points);
        assert_eq!(Some(core.max_mixing_order), config.max_mixing_order);
        assert_eq!(core.use_krylov, config.use_krylov);
        assert_eq!(core.gmres_restart, config.gmres_restart);
        assert_eq!(core.source_stepping, config.source_stepping);
        assert_eq!(core.use_exact_jacobian, config.use_exact_jacobian);
        assert_eq!(core.verbose, config.verbose);
    }

    /// A floor above the factor it is a floor for is not a configuration the
    /// engine would accept, and the run configuration says so before a solve
    /// is ever prepared.
    #[test]
    fn run_config_rejects_a_damping_floor_above_the_damping_factor() {
        let config = HbRunConfig {
            damping: 0.2,
            min_damping: 0.5,
            ..HbRunConfig::default()
        };

        let err = config.validate().expect_err("the floor exceeds the factor");
        assert!(err.contains("min_damping must be in (0, damping]"), "{err}");
    }

    #[test]
    fn run_config_rejects_undersized_exact_grid() {
        let config = HbRunConfig {
            tones: vec![HbToneRunConfig::new(1.0e6, 3)],
            collocation_points: Some(5),
            ..HbRunConfig::default()
        };

        let err = build_core_hb_config(&config, &NoAbort).expect_err("grid is undersized");
        assert!(err.to_string().contains("at least 7 points"), "{err}");
    }

    /// The basis is the engine's: 1 GHz and 1.01 GHz share 10 MHz, and an
    /// order several tones are solved to widens it as a `.HB` card's does.
    #[test]
    fn close_tones_are_placed_on_the_basis_the_engine_gives_them() {
        let config = HbRunConfig {
            tones: vec![
                HbToneRunConfig::new(1.0e9, 3),
                HbToneRunConfig::new(1.01e9, 3),
            ],
            ..HbRunConfig::default()
        };
        for (order, card) in [
            (None, ".HB 1G 1.01G HARMS=3"),
            (Some(7), ".HB 1G 1.01G HARMS=3 MAXMIXING=7"),
        ] {
            let built = build_core_hb_config(
                &HbRunConfig {
                    max_mixing_order: order,
                    ..config.clone()
                },
                &NoAbort,
            )
            .expect("the engine places the tones");
            let netlist = rspice_core::Netlist::parse(&format!(
                "close tones\nV1 a 0 1\nR1 a 0 1\n{card}\n.end\n"
            ))
            .expect("the deck parses");
            let command_line = netlist
                .analyses
                .iter()
                .find_map(|analysis| match analysis {
                    rspice_core::netlist::AnalysisCommand::Hb(card) => {
                        rspice_core::analysis::HbConfig::from_hb_card(card, &netlist.options).ok()
                    }
                    _ => None,
                })
                .expect("the card resolves");
            assert_eq!(built.fundamental_freq, command_line.fundamental_freq);
            assert_eq!(built.num_harmonics, command_line.num_harmonics, "{card}");
        }
    }

    #[test]
    fn hb_validation_observes_abort_while_visiting_tones() {
        let config = HbRunConfig {
            tones: vec![
                HbToneRunConfig::new(1.0e6, 3),
                HbToneRunConfig::new(2.0e6, 3),
                HbToneRunConfig::new(3.0e6, 3),
            ],
            ..HbRunConfig::default()
        };
        let abort = AbortOnPoll {
            abort_on: 3,
            polls: AtomicUsize::new(0),
        };

        let result = config.validate_with_abort(&abort);

        assert!(matches!(result, Err(ServiceRunError::Aborted)));
    }
}
