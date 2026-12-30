//! One limit judged over a run's samples.
//!
//! A caller hands the stress of one device and limit at every sample, and
//! gets back what a run keeps of it: the worst sample, its verdict, and, for
//! a limit that allows short excursions, how long they lasted. Nothing is
//! held from one limit to the next, so checking many devices takes no more
//! memory than checking one.
use super::{
    SoADefinition, SoAEvaluation, SoALimit, SoAParameter, SoARuleVerdict, SoaCurrentEnvelope,
    SoaCurrentEnvelopeEvidence, SoaDurationScanError, SoaLimitTrace, SoaPowerDeratingEvidence,
    SoaThresholds, compare_soa_stress, scan_soa_duration_with_mode, soa_duration_verdict,
};

/// How many samples are judged between two looks at the abort signal.
const BLOCK: usize = 4096;

impl SoADefinition {
    /// Whether the limits of the device `device_id` can be judged: each of
    /// them whole, and no two on one quantity.
    pub fn validate(&self, device_id: &str) -> Result<(), String> {
        if device_id.trim().is_empty() {
            return Err("SOA device identity is empty".to_owned());
        }
        if self.limits.is_empty() {
            return Err(format!("SOA device '{device_id}' has no enabled rules"));
        }
        let mut parameters = std::collections::HashSet::new();
        for limit in &self.limits {
            if !parameters.insert(limit.parameter) {
                return Err(format!(
                    "SOA device '{device_id}' has duplicate rules for {:?}",
                    limit.parameter
                ));
            }
            limit.validate(device_id)?;
        }
        Ok(())
    }
}

impl SoALimit {
    fn validate(&self, device_id: &str) -> Result<(), String> {
        if !self.max_value.is_finite()
            || self.max_value < 0.0
            || (self.max_value == 0.0 && self.parameter.polarity().is_none())
        {
            return Err(format!(
                "SOA device '{device_id}' has an invalid {:?} limit",
                self.parameter
            ));
        }
        self.duration_mode.validate(self.minimum_duration_s)?;
        if let Some(curve) = &self.current_envelope {
            curve.validate()?;
            if self.max_value <= 0.0 {
                return Err(
                    "SOA current/voltage curves require a positive maximum-current cap".into(),
                );
            }
            if SoaCurrentEnvelope::voltage_parameter(self.parameter).is_none() {
                return Err("SOA current/voltage curves require Id, Ic or Ia".into());
            }
        }
        if let Some(curve) = self.power_derating {
            curve.validate()?;
            if self.parameter != SoAParameter::Pdiss {
                return Err("SOA temperature derating applies only to conductive power".into());
            }
        }
        if self.unit.trim().is_empty() || self.description.trim().is_empty() {
            return Err(format!(
                "SOA device '{device_id}' has incomplete {:?} rule metadata",
                self.parameter
            ));
        }
        Ok(())
    }

    /// Whether the limit moves from sample to sample, with the device's
    /// temperature or the voltage across it.
    #[must_use]
    pub const fn varies(&self) -> bool {
        self.power_derating.is_some() || self.current_envelope.is_some()
    }

    /// The limit where the device is at `temperature_kelvin` with
    /// `voltage_v` across the terminals its current curve is over: its
    /// maximum, derated, and no more than the curve allows.
    pub fn at(
        &self,
        temperature_kelvin: Option<f64>,
        voltage_v: Option<f64>,
    ) -> Result<f64, String> {
        let mut maximum = self.max_value;
        if let Some(curve) = self.power_derating {
            let temperature = temperature_kelvin
                .filter(|kelvin| kelvin.is_finite() && *kelvin > 0.0)
                .ok_or("SOA derating requires a device temperature above absolute zero")?;
            maximum = curve.limit(maximum, temperature);
        }
        if let Some(curve) = &self.current_envelope {
            let voltage = voltage_v.ok_or("SOA current curve is missing terminal voltage")?;
            maximum = maximum.min(curve.limit(voltage)?);
        }
        Ok(maximum)
    }
}

/// Judge `limit` of the device `device_id` over its `stress` at each of the
/// samples at `time`, against the limit in force at each. The worst sample is
/// the one that uses most of its limit, the first of equals. Where the limit
/// allows short excursions, a sample of one that was short enough counts as
/// near the limit at most.
pub fn evaluate_soa_limit(
    device_id: &str,
    limit: &SoALimit,
    thresholds: SoaThresholds,
    (time, stress, limits): (&[f64], &[f64], SoaLimitTrace<'_>),
    mut is_aborted: impl FnMut() -> bool,
) -> Result<SoAEvaluation, SoaDurationScanError> {
    if time.is_empty()
        || time.len() != stress.len()
        || matches!(limits, SoaLimitTrace::Samples(values) if values.len() != time.len())
    {
        return Err(SoaDurationScanError::InvalidInput(format!(
            "SOA device '{device_id}' has incomplete sample coverage"
        )));
    }
    for block in stress.chunks(BLOCK) {
        if is_aborted() {
            return Err(SoaDurationScanError::Aborted);
        }
        if block
            .iter()
            .any(|actual| !actual.is_finite() || *actual < 0.0)
        {
            return Err(SoaDurationScanError::InvalidInput(format!(
                "SOA device '{device_id}' has an invalid {:?} sample",
                limit.parameter
            )));
        }
    }
    let (worst, verdict, duration) = match limit.minimum_duration_s {
        None => {
            let worst = worst_sample(stress, limits, &mut is_aborted)?;
            let verdict = thresholds.verdict(stress[worst], limits.at(worst));
            (worst, verdict, None)
        }
        Some(minimum) => {
            let scan = scan_soa_duration_with_mode(
                time,
                stress,
                limits,
                minimum,
                limit.duration_mode,
                &mut is_aborted,
            )?;
            let (worst, verdict) = worst_qualified_sample(
                stress,
                limits,
                |i| {
                    soa_duration_verdict(
                        thresholds,
                        stress[i],
                        limits.at(i),
                        scan.qualified_samples[i],
                    )
                },
                &mut is_aborted,
            )?;
            (worst, verdict, Some(scan.evidence))
        }
    };
    Ok(SoAEvaluation {
        duration,
        thresholds,
        envelope: limit
            .current_envelope
            .clone()
            .map(|curve| SoaCurrentEnvelopeEvidence {
                maximum_current_a: limit.max_value,
                curve,
            }),
        derating: limit.power_derating.map(|curve| SoaPowerDeratingEvidence {
            rated_power_w: limit.max_value,
            curve,
        }),
        device_id: device_id.to_owned(),
        parameter: limit.parameter,
        limit_value: limits.at(worst),
        worst_actual_value: stress[worst],
        worst_time: time[worst],
        sample_count: time.len() as u64,
        unit: limit.unit.clone(),
        description: limit.description.clone(),
        verdict,
    })
}

/// The first of the samples that use most of their limit.
fn worst_sample(
    stress: &[f64],
    limits: SoaLimitTrace<'_>,
    is_aborted: &mut impl FnMut() -> bool,
) -> Result<usize, SoaDurationScanError> {
    let mut worst = 0;
    for start in (0..stress.len()).step_by(BLOCK) {
        if is_aborted() {
            return Err(SoaDurationScanError::Aborted);
        }
        for i in start..stress.len().min(start + BLOCK) {
            let further = match limits {
                // Of one limit, the most used is the greatest stress.
                SoaLimitTrace::Constant(_) => stress[i].total_cmp(&stress[worst]),
                SoaLimitTrace::Samples(values) => {
                    compare_soa_stress(stress[i], values[i], stress[worst], values[worst])
                }
            };
            if further.is_gt() {
                worst = i;
            }
        }
    }
    Ok(worst)
}

/// The first of the samples with the gravest verdict that use most of their
/// limit, and that verdict.
fn worst_qualified_sample(
    stress: &[f64],
    limits: SoaLimitTrace<'_>,
    verdict_at: impl Fn(usize) -> SoARuleVerdict,
    is_aborted: &mut impl FnMut() -> bool,
) -> Result<(usize, SoARuleVerdict), SoaDurationScanError> {
    let (mut worst, mut verdict) = (0, verdict_at(0));
    for i in 0..stress.len() {
        if i % BLOCK == 0 && is_aborted() {
            return Err(SoaDurationScanError::Aborted);
        }
        let sample = verdict_at(i);
        if sample
            .cmp(&verdict)
            .then_with(|| {
                compare_soa_stress(stress[i], limits.at(i), stress[worst], limits.at(worst))
            })
            .is_gt()
        {
            (worst, verdict) = (i, sample);
        }
    }
    Ok((worst, verdict))
}

#[cfg(test)]
mod tests {
    use super::super::SoaPowerDerating;
    use super::*;

    fn limit(parameter: SoAParameter, max_value: f64) -> SoALimit {
        SoALimit {
            duration_mode: Default::default(),
            minimum_duration_s: None,
            current_envelope: None,
            power_derating: None,
            voltage_basis: Default::default(),
            parameter,
            max_value,
            unit: "V".to_owned(),
            description: "Maximum drain-source voltage".to_owned(),
        }
    }

    #[test]
    fn a_limit_keeps_its_worst_sample_and_counts_every_one() {
        let rule = limit(SoAParameter::Vds, 10.0);
        let judged = evaluate_soa_limit(
            "M1",
            &rule,
            SoaThresholds::default(),
            (
                &[0.0, 1.0, 2.0, 3.0],
                &[5.0, 9.5, 12.5, 12.5],
                SoaLimitTrace::Constant(10.0),
            ),
            || false,
        )
        .expect("finite samples");
        assert_eq!(judged.sample_count, 4);
        assert_eq!(judged.limit_value, 10.0);
        assert_eq!((judged.worst_actual_value, judged.worst_time), (12.5, 2.0));
        assert_eq!(judged.verdict, SoARuleVerdict::Critical);

        for (time, stress) in [
            (&[0.0, 1.0][..], &[1.0][..]),
            (&[][..], &[][..]),
            (&[0.0][..], &[f64::NAN][..]),
            (&[0.0][..], &[-1.0][..]),
        ] {
            let traces = (time, stress, SoaLimitTrace::Constant(10.0));
            let judged = evaluate_soa_limit("M1", &rule, Default::default(), traces, || false);
            assert!(matches!(judged, Err(SoaDurationScanError::InvalidInput(_))));
        }
        let traces = (&[0.0][..], &[1.0][..], SoaLimitTrace::Constant(10.0));
        let judged = evaluate_soa_limit("M1", &rule, Default::default(), traces, || true);
        assert!(matches!(judged, Err(SoaDurationScanError::Aborted)));
    }

    #[test]
    fn a_device_holds_one_whole_limit_to_a_quantity() {
        let twice = SoADefinition {
            limits: vec![
                limit(SoAParameter::Vds, 10.0),
                limit(SoAParameter::Vds, 1.0),
            ],
        };
        assert!(twice.validate("M1").is_err());
        let one = SoADefinition {
            limits: vec![limit(SoAParameter::Vds, 10.0)],
        };
        assert_eq!(one.validate("M1"), Ok(()));
        assert!(one.validate(" ").is_err());
        assert!(SoADefinition::default().validate("M1").is_err());
    }

    /// A derated limit falls with the temperature: the worst sample is the
    /// one that uses most of what is left, a power at a limit of zero most of
    /// all.
    #[test]
    fn a_derated_limit_is_worst_where_most_of_it_is_used() {
        let mut rule = limit(SoAParameter::Pdiss, 1.0);
        rule.power_derating = Some(SoaPowerDerating {
            reference_temperature_kelvin: 300.0,
            watts_per_kelvin: 0.01,
        });
        assert!(rule.at(None, None).is_err());
        assert!(rule.at(Some(0.0), None).is_err());
        let allowed: Vec<f64> = [290.0, 350.0, 400.0]
            .into_iter()
            .map(|kelvin| rule.at(Some(kelvin), None).expect("a temperature"))
            .collect();
        assert_eq!(allowed, [1.0, 0.5, 0.0]);
        let judged = evaluate_soa_limit(
            "Q1",
            &rule,
            SoaThresholds {
                warning_fraction: Some(0.95),
                critical_fraction: Some(1.5),
            },
            (
                &[0.0, 1.0, 2.0],
                &[0.8, 0.5, 0.2],
                SoaLimitTrace::Samples(&allowed),
            ),
            || false,
        )
        .expect("finite samples");
        assert_eq!((judged.worst_actual_value, judged.worst_time), (0.2, 2.0));
        assert_eq!(judged.limit_value, 0.0);
        assert_eq!(judged.verdict, SoARuleVerdict::Critical);
    }

    #[test]
    fn stress_is_compared_by_how_much_of_its_limit_it_uses() {
        assert!(compare_soa_stress(f64::MAX, 1e-308, 1.0, 0.0).is_lt());
        assert!(compare_soa_stress(f64::MAX, 1e-308, f64::MAX / 2.0, 1e-310).is_lt());
        assert!(compare_soa_stress(1e-200, 1e308, 1e-300, 1e100).is_lt());
    }

    /// A limit that allows excursions of up to two seconds: the first one,
    /// though higher, is short enough, so the second is the worst.
    #[test]
    fn a_short_excursion_is_not_the_worst_of_a_limit_that_allows_it() {
        let time = [0., 1., 2., 3., 4., 5., 6.];
        let stress = [0., 4., 0., 2., 2., 2., 0.];
        for warning_fraction in [Some(0.9), None] {
            let thresholds = SoaThresholds {
                warning_fraction,
                ..Default::default()
            };
            let mut rule = limit(SoAParameter::Vds, 1.0);
            let traces = (&time[..], &stress[..], SoaLimitTrace::Constant(1.0));
            let plain = evaluate_soa_limit("M1", &rule, thresholds, traces, || false).unwrap();
            assert_eq!((plain.worst_actual_value, plain.worst_time), (4.0, 1.0));
            assert_eq!(plain.duration, None);
            rule.minimum_duration_s = Some(2.0);
            let judged = evaluate_soa_limit("M1", &rule, thresholds, traces, || false).unwrap();
            assert_eq!((judged.worst_actual_value, judged.worst_time), (2.0, 3.0));
            assert_eq!(judged.verdict, SoARuleVerdict::Critical);
            let evidence = judged.duration.expect("it allows excursions");
            assert_eq!(evidence.qualified_excursions, 1);
            assert_eq!(evidence.rejected_excursions, 1);
        }
    }
}
