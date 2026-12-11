//! Retained Floquet qualification, orbit provenance, and exact PSS validation.

use crate::simulation_values::ComplexResultValue;
use crate::validation::{same_retained_float, validate_complex_values};

/// Strict residual certificate for one complete retained Floquet spectrum.
///
/// This result-owned representation is the durable serde contract. Validation is
/// delegated to the core constructor so a project cannot authenticate an
/// inflated qualification tolerance after the numerical contract changes.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FloquetSpectrumCertificateEvidence {
    pub problem_order: u64,
    pub max_backward_error: f64,
    pub qualification_tolerance: f64,
}

impl FloquetSpectrumCertificateEvidence {
    #[must_use]
    pub fn canonical_qualification_tolerance(problem_order: u64) -> Option<f64> {
        let problem_order = usize::try_from(problem_order).ok()?;
        Some(
            rspice_core::analysis::FloquetSpectrumCertificate::canonical_qualification_tolerance(
                problem_order,
            ),
        )
    }

    fn as_core(self) -> Option<rspice_core::analysis::FloquetSpectrumCertificate> {
        rspice_core::analysis::FloquetSpectrumCertificate::new(
            usize::try_from(self.problem_order).ok()?,
            self.max_backward_error,
            self.qualification_tolerance,
        )
    }

    #[must_use]
    pub fn is_strictly_qualified(self) -> bool {
        self.as_core().is_some()
    }
}

/// Provenance for a durable Floquet multiplier vector.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum FloquetSpectrumEvidence {
    /// Stability post-processing was not performed.
    NotComputed,
    /// The periodic map is an authenticated zero-order driven map.
    NoDynamicModes,
    /// Every multiplier belongs to a complete strict eigenspectrum.
    Qualified {
        certificate: FloquetSpectrumCertificateEvidence,
    },
}

impl FloquetSpectrumEvidence {
    #[must_use]
    pub const fn certificate(&self) -> Option<FloquetSpectrumCertificateEvidence> {
        match self {
            Self::Qualified { certificate } => Some(*certificate),
            Self::NotComputed | Self::NoDynamicModes => None,
        }
    }

    fn is_consistent_with_count(&self, multiplier_count: usize) -> bool {
        match self {
            Self::NotComputed | Self::NoDynamicModes => multiplier_count == 0,
            Self::Qualified { certificate } => {
                multiplier_count > 0
                    && certificate.is_strictly_qualified()
                    && u64::try_from(multiplier_count).ok() == Some(certificate.problem_order)
            }
        }
    }

    fn as_core(&self) -> Option<rspice_core::analysis::FloquetSpectrumEvidence> {
        match self {
            Self::NotComputed => Some(rspice_core::analysis::FloquetSpectrumEvidence::NotComputed),
            Self::NoDynamicModes => {
                Some(rspice_core::analysis::FloquetSpectrumEvidence::NoDynamicModes)
            }
            Self::Qualified { certificate } => {
                Some(rspice_core::analysis::FloquetSpectrumEvidence::Qualified {
                    certificate: certificate.as_core()?,
                })
            }
        }
    }
}

/// Orbit policy used to interpret a retained Floquet spectrum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FloquetOrbitKindEvidence {
    Driven,
    Autonomous,
}

/// Evidence-aware periodic stability verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FloquetStabilityVerdictEvidence {
    Stable,
    Unstable,
    Marginal,
    Indeterminate,
}

/// One exact multiplier in the complete PSS Floquet vector.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PssFloquetMultiplierEvidence {
    pub multiplier: ComplexResultValue,
}

/// Borrowed inputs for validating retained PSS Floquet evidence.
pub(crate) struct PssFloquetRef<'a> {
    pub period_s: f64,
    pub fundamental_frequency_hz: f64,
    pub residual_norm: f64,
    pub multipliers: &'a [PssFloquetMultiplierEvidence],
    pub evidence: &'a FloquetSpectrumEvidence,
    pub orbit_kind: FloquetOrbitKindEvidence,
    pub trivial_multiplier_index: Option<u64>,
    pub verdict: FloquetStabilityVerdictEvidence,
}

impl PssFloquetRef<'_> {
    pub fn validate(self) -> Result<(), String> {
        let Self {
            period_s,
            fundamental_frequency_hz: frequency_hz,
            residual_norm,
            multipliers,
            evidence,
            orbit_kind,
            trivial_multiplier_index,
            verdict,
        } = self;
        if !period_s.is_finite()
            || period_s <= 0.0
            || !frequency_hz.is_finite()
            || frequency_hz <= 0.0
            || !same_retained_float(frequency_hz, 1.0 / period_s)
            || !residual_norm.is_finite()
            || residual_norm < 0.0
        {
            return Err("PSS Floquet period, frequency, or residual is invalid".to_owned());
        }

        let values = multipliers
            .iter()
            .map(|mode| mode.multiplier)
            .collect::<Vec<_>>();
        validate_complex_values(&values, "PSS Floquet multiplier")?;
        if !evidence.is_consistent_with_count(values.len()) {
            return Err(
                "PSS Floquet certificate does not cover the complete multiplier vector".to_owned(),
            );
        }
        if matches!(evidence, FloquetSpectrumEvidence::NoDynamicModes)
            && orbit_kind != FloquetOrbitKindEvidence::Driven
        {
            return Err(
                "a zero-order PSS Floquet spectrum must use the driven orbit policy".to_owned(),
            );
        }

        let expected_trivial = expected_trivial_floquet_index(&values, evidence, orbit_kind)?;
        if trivial_multiplier_index != expected_trivial {
            return Err(
                "PSS autonomous phase-mode index is inconsistent with the spectrum".to_owned(),
            );
        }
        let expected_verdict = derive_floquet_verdict(
            &values,
            evidence,
            orbit_kind,
            trivial_multiplier_index,
            rspice_core::analysis::FLOQUET_UNIT_CIRCLE_BAND,
        )?;
        if verdict != expected_verdict {
            return Err("PSS stability verdict disagrees with its Floquet multipliers".to_owned());
        }
        Ok(())
    }
}

fn expected_trivial_floquet_index(
    values: &[ComplexResultValue],
    evidence: &FloquetSpectrumEvidence,
    orbit_kind: FloquetOrbitKindEvidence,
) -> Result<Option<u64>, String> {
    match orbit_kind {
        FloquetOrbitKindEvidence::Driven => Ok(None),
        FloquetOrbitKindEvidence::Autonomous => {
            if !matches!(evidence, FloquetSpectrumEvidence::Qualified { .. }) {
                return Ok(None);
            }
            let values = values
                .iter()
                .copied()
                .map(num_complex::Complex64::from)
                .collect::<Vec<_>>();
            rspice_core::analysis::select_autonomous_phase_mode(&values)
                .map(u64::try_from)
                .transpose()
                .map_err(|_| {
                    "Floquet phase-mode index does not fit the durable contract".to_owned()
                })
        }
    }
}

fn derive_floquet_verdict(
    values: &[ComplexResultValue],
    evidence: &FloquetSpectrumEvidence,
    orbit_kind: FloquetOrbitKindEvidence,
    trivial_multiplier_index: Option<u64>,
    band: f64,
) -> Result<FloquetStabilityVerdictEvidence, String> {
    let values = values
        .iter()
        .copied()
        .map(num_complex::Complex64::from)
        .collect::<Vec<_>>();
    let evidence = evidence
        .as_core()
        .ok_or_else(|| "Floquet certificate is not core-authentic".to_owned())?;
    let orbit_kind = match orbit_kind {
        FloquetOrbitKindEvidence::Driven => rspice_core::analysis::FloquetOrbitKind::Driven,
        FloquetOrbitKindEvidence::Autonomous => rspice_core::analysis::FloquetOrbitKind::Autonomous,
    };
    let trivial_multiplier_index = trivial_multiplier_index
        .map(usize::try_from)
        .transpose()
        .map_err(|_| "Floquet phase-mode index does not fit this platform".to_owned())?;
    let verdict = match rspice_core::analysis::classify_floquet_stability(
        &values,
        &evidence,
        orbit_kind,
        trivial_multiplier_index,
        band,
    ) {
        rspice_core::analysis::FloquetStabilityVerdict::Stable => {
            FloquetStabilityVerdictEvidence::Stable
        }
        rspice_core::analysis::FloquetStabilityVerdict::Unstable => {
            FloquetStabilityVerdictEvidence::Unstable
        }
        rspice_core::analysis::FloquetStabilityVerdict::Marginal => {
            FloquetStabilityVerdictEvidence::Marginal
        }
        rspice_core::analysis::FloquetStabilityVerdict::Indeterminate => {
            FloquetStabilityVerdictEvidence::Indeterminate
        }
    };
    Ok(verdict)
}
