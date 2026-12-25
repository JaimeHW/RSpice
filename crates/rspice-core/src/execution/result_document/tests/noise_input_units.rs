//! Input-referred noise follows the resolved source quantity through publication.

use crate::analysis::noise::NoiseInputQuantity;
use crate::constants::K_BOLTZMANN;
use crate::engine::{Engine, PeriodicNoiseResult, SimulationConfig};
use crate::execution::{AnalysisInstanceId, AnalysisKind, AnalysisResultDocument, SignalUnit};
use crate::netlist::Netlist;

#[test]
fn noise_document_accounts_for_physical_gain_and_marks_capped_referral() {
    use super::{ResultDocumentError, ResultPayload, SeriesValues, instance, noise_points};
    use crate::engine::{FrequencyDataColumn, FrequencyDataResult, FrequencyDataTarget};

    let mut points = noise_points();
    for point in &mut points {
        point.input_quantity = Some(NoiseInputQuantity::Current);
    }
    points[0].input_gain_magnitude = 0.0;
    points[0].input_gain_squared = 0.0;
    points[0].input_referred_density = 0.0;
    points[0].contributions[0].input_contribution = 0.0;
    points[1].input_gain_magnitude = 1e-12;
    points[1].input_gain_squared = 1e-20;
    let referred = points[1].output_noise_density / points[1].input_gain_squared;
    points[1].input_referred_density = referred;
    let table = FrequencyDataResult {
        table_name: "sweep".into(),
        columns: vec![FrequencyDataColumn {
            name: "FREQ".into(),
            target: FrequencyDataTarget::Frequency,
            values: points.iter().map(|point| point.frequency).collect(),
        }],
        requested_rows: points.len(),
        points,
        parameters: Default::default(),
        finish: None,
    };
    // Two rows with one axis, complex V and I, five total columns, and
    // three contribution columns. Completion retains the requested row count.
    let count = 2 * (1 + 4 + 5 + 3) + 1;
    let project = |budget| {
        AnalysisResultDocument::from_noise_table_with_limits_and_abort(
            instance(AnalysisKind::Noise),
            &table,
            &crate::ResourceLimits::default().with(|l| l.max_result_values = budget),
            &crate::NoAbort,
        )
    };
    assert!(matches!(
        project(count - 1),
        Err(ResultDocumentError::ResourceLimit(error)) if error.requested == count
    ));
    let document = project(count).unwrap().build().unwrap();
    assert_eq!(document.total_value_count(), count);
    let signal = |name: &str| {
        document
            .signals()
            .iter()
            .find(|signal| signal.descriptor().canonical_name() == name)
            .unwrap()
    };
    assert_eq!(
        signal("input_gain_magnitude").descriptor().unit(),
        &SignalUnit::Ohm
    );
    for (name, samples) in [
        ("inoise_spectrum", vec![None, Some(referred)]),
        ("input_gain_squared", vec![Some(0.0), Some(1e-20)]),
        ("input_gain_magnitude", vec![Some(0.0), Some(1e-12)]),
        ("input_referral_capped", vec![Some(0.0), Some(1.0)]),
    ] {
        assert_eq!(signal(name).values(), &SeriesValues::Real { samples });
    }
    let ResultPayload::Noise(payload) = document.payload() else {
        panic!("noise payload");
    };
    assert_eq!(payload.contributions[0].input_contribution[0], None);
    assert_eq!(payload.contributions[0].output_contribution[0], Some(4e-18));
}

#[test]
fn noise_input_units_follow_resolved_hierarchical_current_sources() {
    let netlist = Netlist::parse(
        "current-referred resistor noise\n\
         .subckt load out\nIref 0 out dc 0 ac 1\nR1 out 0 1k\n.ends\n\
         X1 out load\n.end\n",
    )
    .unwrap();
    let engine = Engine::new(SimulationConfig::default());
    let input_name = engine
        .build_circuit(&netlist)
        .unwrap()
        .current_sources
        .names[0]
        .clone();
    let frequencies = [1e3, 1e4];
    let ordinary = engine
        .run_noise_named_with_input_source_and_abort(
            &netlist,
            "out",
            None,
            &input_name,
            &frequencies,
            300.15,
            &crate::abort_signal::NoAbort,
        )
        .unwrap();
    let expected_current = 4.0 * K_BOLTZMANN * 300.15 / 1e3;
    for point in &ordinary {
        assert_eq!(point.input_quantity, Some(NoiseInputQuantity::Current));
        assert!((point.input_referred_density / expected_current - 1.0).abs() < 1e-10);
        assert!((point.output_noise_density / (expected_current * 1e6) - 1.0).abs() < 1e-10);
    }
    let integrated =
        crate::analysis::IntegratedNoise::new(ordinary.clone()).total_input_referred_noise();
    assert!(
        (integrated.powi(2) / (expected_current * 9e3) - 1.0).abs() < 1e-10,
        "current RMS {integrated:e}, expected {}",
        (expected_current * 9e3).sqrt()
    );
    let document = AnalysisResultDocument::from_noise(
        AnalysisInstanceId::new(AnalysisKind::Noise, 0),
        &ordinary,
    )
    .unwrap()
    .build()
    .unwrap();
    assert!(
        document
            .signals()
            .iter()
            .any(|signal| { signal.descriptor().unit() == &SignalUnit::Custom("A^2/Hz".into()) })
    );
    assert!(
        document
            .signals()
            .iter()
            .any(|signal| { signal.descriptor().unit() == &SignalUnit::Custom("ohm^2".into()) })
    );
    let mut periodic = engine
        .run_pnoise(
            &netlist,
            1e6,
            &frequencies,
            "out",
            None,
            Some(&input_name),
            0,
        )
        .unwrap();
    assert_eq!(periodic.input_quantity, Some(NoiseInputQuantity::Current));
    for density in periodic.input_noise.as_ref().unwrap() {
        assert!((density / expected_current - 1.0).abs() < 1e-10);
    }
    periodic.integrated_input_noise = Some((expected_current * 9e3).sqrt());
    let document = AnalysisResultDocument::from_pnoise(
        AnalysisInstanceId::new(AnalysisKind::PNoise, 0),
        &PeriodicNoiseResult::Driven {
            output: "V(out)".into(),
            result: periodic,
        },
    )
    .unwrap()
    .build()
    .unwrap();
    assert!(
        document
            .signals()
            .iter()
            .any(|signal| { signal.descriptor().unit() == &SignalUnit::Custom("A^2/Hz".into()) })
    );
    assert!(
        document
            .scalars()
            .iter()
            .any(|scalar| scalar.unit() == Some(&SignalUnit::Ampere))
    );

    let mut inconsistent = ordinary;
    inconsistent[1].input_quantity = Some(NoiseInputQuantity::Voltage);
    assert!(
        AnalysisResultDocument::from_noise(
            AnalysisInstanceId::new(AnalysisKind::Noise, 0),
            &inconsistent,
        )
        .is_err()
    );
}
