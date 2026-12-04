//! QPSP with its second tone silent reduces to HBSP: the mixed-mode matrix,
//! the noise waves and the noise parameters, through both services.
use super::*;
use crate::engine_services::test_entry::{ctx, parse};
use crate::engine_services::{
    HbRunConfig, HbToneRunConfig, PspRunConfig,
    run_hb_analysis_with_dc_seed_on_materialized_with_context,
    run_hbsp_analysis_from_hb_on_materialized_with_context,
    run_qpss_analysis_with_dc_seed_on_materialized_with_context,
};
use rspice_core::abort_signal::NoAbort;
use rspice_core::analysis::s_param::PeriodicPortNoiseReference;
use rspice_core::engine::QpssConfig;
use rspice_core::netlist::{AnalysisCommand, Netlist};
use rspice_core::{Complex64, Value};
use rspice_simulation_contract::config::FrequencySweep;

const F1: Value = 1e6;
const OFFSET: Value = 0.13e6;
const SOLVED: i32 = 2;

/// Two port pairs joined through a multiplier pumped by one carrier, with
/// noisy resistors on both sides and a cross term that converts modes.
const DECK: &str = "QPSP reduction
P1 a 0 portnum=1 z0=50
P2 b 0 portnum=2 z0=50
P3 c 0 portnum=3 z0=50
P4 d 0 portnum=4 z0=50
RA a 0 50
RB b 0 75
CB b 0 1n
RAB a b 200
V1 lo 0 SIN(0 1 1MEG)
B1 0 c I=0.01*V(a)*V(lo)
B2 0 d I=0.004*V(b)*V(lo)+0.002*V(a)
RC c 0 50
RD d 0 100
CD d 0 2n
.end
";

fn hbsp() -> crate::engine_services::PspData {
    let netlist = parse(DECK);
    let point = run_hb_analysis_with_dc_seed_on_materialized_with_context(
        &netlist,
        &HbRunConfig {
            tones: vec![HbToneRunConfig::new(F1, 2 * SOLVED as usize)],
            reltol: 1e-10,
            ..HbRunConfig::default()
        },
        None,
        ctx(&NoAbort),
    )
    .unwrap()
    .operating_point;
    run_hbsp_analysis_from_hb_on_materialized_with_context(
        &netlist,
        &PspRunConfig {
            start_freq: OFFSET,
            stop_freq: OFFSET,
            points_per_unit: 1,
            sweep: FrequencySweep::Linear,
            ports: Vec::new(),
            max_sideband: SOLVED as usize,
            mixed_mode: true,
            noise_parameters: true,
            noise_reference: Some(PeriodicPortNoiseReference {
                input_port: 1,
                output_port: 3,
                input_sideband: 0,
                output_sideband: 1,
                image_sideband: Some(-1),
                ..Default::default()
            }),
            reltol: 1e-10,
            abstol: 1e-15,
        },
        point.as_ref(),
        ctx(&NoAbort),
    )
    .unwrap()
}

fn qpsp() -> rspice_core::engine::QpspAnalysisResult {
    let netlist = parse(DECK);
    let mut config = QpssConfig::new(vec![F1, std::f64::consts::SQRT_2 * F1], vec![2, 1]);
    config.solver.relative_tolerance = 1e-11;
    config.solver.current_absolute_tolerance = 1e-15;
    config.solver.voltage_absolute_tolerance = 1e-12;
    let point = run_qpss_analysis_with_dc_seed_on_materialized_with_context(
        &netlist,
        config,
        None,
        ctx(&NoAbort),
    )
    .unwrap()
    .operating_point;
    let card = Netlist::parse(&format!(
        "card\nR1 a 0 50\n.QPSP LIST=({OFFSET}) LATTICES=((-2,0),(-1,0),(0,0),(1,0),(2,0)) \
         MIXEDMODE=YES DONOISE=YES NOISEIN=1 NOISEOUT=3 NOISEOUTLATTICE=(1,0) \
         IMAGELATTICE=(-1,0)\n.end\n"
    ))
    .unwrap();
    let AnalysisCommand::Qpsp(card) = &card.analyses[0] else {
        panic!("a .QPSP card")
    };
    run_qpsp_analysis_from_qpss_on_materialized_with_context(
        &netlist,
        card,
        point.as_ref(),
        ctx(&NoAbort),
    )
    .unwrap()
}

/// The report position of a mixed-mode wave: d1, c1, d2, c2, … from zero.
fn position(mode: u8, pair: usize) -> usize {
    2 * (pair - 1) + usize::from(mode == b'c')
}

#[test]
fn with_its_second_tone_silent_qpsp_reports_hbsps_mixed_mode_matrix_and_port_noise() {
    let periodic = hbsp();
    let result = qpsp();
    let band = |k: i32| result.lattice_index(&[k, 0]).expect("a reported sideband");
    let largest = |values: &mut dyn Iterator<Item = Complex64>| {
        values.map(Complex64::norm).fold(0.0, Value::max)
    };

    let scattering = periodic
        .paths
        .iter()
        .filter(|path| path.base_name.starts_with('S'))
        .collect::<Vec<_>>();
    assert_eq!(scattering.len(), 16 * 25);
    let scale = largest(&mut scattering.iter().map(|path| path.values[0]));
    let mut worst_scattering: Value = 0.0;
    for path in &scattering {
        let modes = path.base_name.as_bytes();
        let value = result.coefficient(
            0,
            position(modes[1], path.output_port),
            band(path.output_sideband),
            position(modes[2], path.input_port),
            band(path.input_sideband),
        );
        worst_scattering = worst_scattering.max((value - path.values[0]).norm() / scale);
    }

    let noise = periodic.noise.as_ref().unwrap();
    let scale = largest(&mut noise.paths.iter().map(|path| path.values[0]));
    let mut worst_correlation: Value = 0.0;
    for path in &noise.paths {
        let value = result
            .noise_correlation(
                0,
                path.output_port - 1,
                band(path.output_sideband),
                path.input_port - 1,
                band(path.input_sideband),
            )
            .unwrap();
        assert_eq!(
            result
                .noise_trace_name(
                    path.output_port - 1,
                    band(path.output_sideband),
                    path.input_port - 1,
                    band(path.input_sideband),
                )
                .split('[')
                .next(),
            Some(path.base_name.as_str())
        );
        worst_correlation = worst_correlation.max((value - path.values[0]).norm() / scale);
    }

    let expected = noise.parameters.as_ref().unwrap()[0];
    let value = result.noise_parameters.as_ref().unwrap()[0];
    let single = expected.single_sideband;
    let mut worst_parameter: Value = 0.0;
    for (value, expected) in [
        (value.noise_factor, single.noise_factor),
        (value.minimum_noise_factor, single.minimum_noise_factor),
        (value.noise_resistance_ohm, single.noise_resistance),
        (
            value.double_sideband_noise_factor.unwrap(),
            expected.double_sideband_noise_factor.unwrap(),
        ),
    ] {
        worst_parameter = worst_parameter.max((value - expected).abs() / expected.abs());
    }
    worst_parameter = worst_parameter.max(
        (value.optimum_source_reflection - single.optimum_source_reflection).norm()
            / single.optimum_source_reflection.norm().max(1e-3),
    );
    eprintln!(
        "QPSP against HBSP, mixed mode: scattering {worst_scattering:e}, noise waves \
         {worst_correlation:e}, noise parameters {worst_parameter:e} (F = {}, NF = {} dB)",
        value.noise_factor,
        10.0 * value.noise_factor.log10()
    );
    assert!(worst_scattering < 1e-9, "scattering {worst_scattering:e}");
    assert!(
        worst_correlation < 1e-9,
        "noise waves {worst_correlation:e}"
    );
    assert!(
        worst_parameter < 1e-9,
        "noise parameters {worst_parameter:e}"
    );
    // The cross term converts modes, so the check is not of zeros.
    assert!(result.coefficient(0, 2, band(1), 1, band(0)).norm() > 1e-4);
}
