//! Numerical capability contracts between dependent analyses.
//!
//! The plan editor and immutable execution boundary use the same predicates so
//! a dependency accepted by quick repair cannot later fail for a different
//! interpretation of its sampling or time-window requirements.

/// Execution-relevant capability published by a PSS prerequisite.
///
/// Keep this deliberately independent of both dialog state and prepared
/// `AnalysisSpec` so the editable plan and immutable execution boundary use
/// the same compatibility predicate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeriodicStateCapability {
    pub shooting: bool,
    pub autonomous: bool,
}

/// Validate the execution contract shared by PAC, PXF, PNOISE, and PSTB.
pub fn validate_periodic_state_contract(
    consumer: &str,
    capability: PeriodicStateCapability,
    require_autonomous: bool,
) -> Result<(), String> {
    if !capability.shooting {
        return Err(format!(
            "{consumer} requires a shooting-PSS periodic-state artifact; harmonic-balance PSS does not retain the shooting state and monodromy contract"
        ));
    }
    if require_autonomous && !capability.autonomous {
        return Err(format!(
            "{consumer} phase-noise analysis requires an autonomous producer PSS state"
        ));
    }
    Ok(())
}

/// Validate the execution contract shared by PAC, PXF and PNOISE when their
/// carrier is a harmonic-balance solve.
///
/// A harmonic-balance orbit is driven by construction: its tones are the
/// deck's own sources, so the period is authored rather than a solver unknown
/// and there is no free phase to diffuse. `check_pnoise_card_carrier` in
/// `rspice-core/src/engine/pss_noise.rs` refuses `NOISEREF=PHASE` against such
/// a carrier for exactly that reason, and the plan editor says the same thing
/// before a run rather than after one.
pub fn validate_harmonic_balance_carrier_contract(
    consumer: &str,
    require_autonomous: bool,
) -> Result<(), String> {
    if require_autonomous {
        return Err(format!(
            "{consumer} phase-noise analysis needs an autonomous carrier, and a harmonic-balance orbit is driven by its authored tones; carry it on an autonomous PSS or ask for output-referred noise"
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FourierTransientRequirement {
    pub start_time: f64,
    pub stop_time: f64,
    pub fundamental_freq: f64,
    pub num_harmonics: u32,
}

/// Whether a window `length` seconds long holds `periods` whole periods of
/// `fundamental`, to one part in 1e9: 60 ms less 40 ms is a hair under one
/// period of 50 Hz in binary arithmetic.
#[must_use]
pub fn window_holds_periods(length: f64, fundamental: f64, periods: f64) -> bool {
    let held = length * fundamental;
    held.is_finite() && held * (1.0 + 1e-9) >= periods
}

impl FourierTransientRequirement {
    pub fn required_sample_interval(self) -> Result<f64, String> {
        self.validate()?;
        let maximum_frequency = self.fundamental_freq * (f64::from(self.num_harmonics) + 1.0);
        Ok(1.0 / (maximum_frequency * 8.0))
    }

    fn validate(self) -> Result<(), String> {
        if !self.fundamental_freq.is_finite() || self.fundamental_freq <= 0.0 {
            return Err(
                "Fourier fundamental frequency must be finite and greater than zero".to_owned(),
            );
        }
        if !self.start_time.is_finite() || self.start_time < 0.0 {
            return Err("Fourier start time must be finite and non-negative".to_owned());
        }
        if !self.stop_time.is_finite() || self.stop_time <= self.start_time {
            return Err("Fourier stop time must be finite and after its start time".to_owned());
        }
        if !window_holds_periods(self.stop_time - self.start_time, self.fundamental_freq, 1.0) {
            return Err("Fourier window must contain at least one fundamental period".to_owned());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TransientCapability {
    pub start_time: f64,
    pub stop_time: f64,
    pub step_time: f64,
    pub max_timestep: Option<f64>,
}

impl TransientCapability {
    fn validate(self) -> Result<(), String> {
        if !self.start_time.is_finite() || self.start_time < 0.0 {
            return Err("Transient start time must be finite and non-negative".to_owned());
        }
        if !self.stop_time.is_finite() || self.stop_time <= self.start_time {
            return Err("Transient stop time must be finite and after its start time".to_owned());
        }
        if !self.step_time.is_finite() || self.step_time <= 0.0 {
            return Err(
                "Transient sample interval must be finite and greater than zero".to_owned(),
            );
        }
        if self
            .max_timestep
            .is_some_and(|value| !value.is_finite() || value <= 0.0)
        {
            return Err(
                "Transient maximum timestep must be finite and greater than zero when set"
                    .to_owned(),
            );
        }
        Ok(())
    }
}

/// A transient a Fourier analysis can read: a valid one that covers the
/// whole window. Its sampling is not refused: every simulator reads a coarse
/// window by its own interpolation rule, and the engine warns
/// (`[four.coarse]`), as Spectre does.
pub fn validate_fourier_transient_coverage(
    requirement: FourierTransientRequirement,
    capability: TransientCapability,
) -> Result<(), String> {
    requirement.validate()?;
    capability.validate()?;

    let scale = requirement
        .stop_time
        .abs()
        .max(capability.stop_time.abs())
        .max(1.0);
    let tolerance = 16.0 * f64::EPSILON * scale;
    if requirement.start_time + tolerance < capability.start_time
        || requirement.stop_time > capability.stop_time + tolerance
    {
        return Err(format!(
            "Fourier window [{:.12e}, {:.12e}] is outside the transient window [{:.12e}, {:.12e}]",
            requirement.start_time,
            requirement.stop_time,
            capability.start_time,
            capability.stop_time
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_of_exactly_one_period_is_accepted_wherever_it_starts() {
        for (fundamental_freq, start_time, stop_time) in [
            (50.0, 40e-3, 60e-3),
            (1.0e6, 5e-6, 6e-6),
            (1.0e3, 8e-3, 9e-3),
            (50.0, 0.0, 20e-3),
        ] {
            let requirement = FourierTransientRequirement {
                start_time,
                stop_time,
                fundamental_freq,
                num_harmonics: 10,
            };
            requirement
                .validate()
                .unwrap_or_else(|refusal| panic!("{start_time} to {stop_time}: {refusal}"));
            let short = FourierTransientRequirement {
                stop_time: stop_time - 1e-6 * (stop_time - start_time),
                ..requirement
            };
            assert!(short.validate().is_err(), "{start_time} to {stop_time}");
        }
    }

    #[test]
    fn a_coarse_transient_is_read_and_a_short_one_refused() {
        let requirement = FourierTransientRequirement {
            start_time: 1.0e-6,
            stop_time: 11.0e-6,
            fundamental_freq: 1.0e6,
            num_harmonics: 10,
        };
        let compatible = TransientCapability {
            start_time: 0.0,
            stop_time: 20.0e-6,
            step_time: 10.0e-9,
            max_timestep: None,
        };
        validate_fourier_transient_coverage(requirement, compatible)
            .expect("a transient that covers the window is read");

        let coarse = TransientCapability {
            step_time: 20.0e-9,
            ..compatible
        };
        validate_fourier_transient_coverage(requirement, coarse)
            .expect("a coarse transient that covers the window is read");

        let short = TransientCapability {
            stop_time: 10.0e-6,
            ..compatible
        };
        assert!(validate_fourier_transient_coverage(requirement, short).is_err());
    }

    #[test]
    fn periodic_contract_rejects_hb_and_driven_phase_noise_producers() {
        let driven_shooting = PeriodicStateCapability {
            shooting: true,
            autonomous: false,
        };
        validate_periodic_state_contract("PAC", driven_shooting, false)
            .expect("PAC accepts a driven shooting state");
        assert!(
            validate_periodic_state_contract(
                "PAC",
                PeriodicStateCapability {
                    shooting: false,
                    autonomous: false,
                },
                false,
            )
            .unwrap_err()
            .contains("shooting-PSS")
        );
        assert!(
            validate_periodic_state_contract("PNOISE", driven_shooting, true)
                .unwrap_err()
                .contains("autonomous")
        );
    }
}
