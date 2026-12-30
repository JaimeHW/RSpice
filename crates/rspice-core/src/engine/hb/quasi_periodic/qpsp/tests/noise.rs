//! Port noise and mixed mode: against HBSP with the second tone silent, and
//! against the closed forms of thermal networks the pumps do not reach.
use super::*;
use crate::analysis::s_param::PeriodicPortNoiseReference;

fn noisy(mut request: QpspRequest, reference: Option<QpspNoiseReference>) -> QpspRequest {
    request.noise_correlations = true;
    request.noise_reference = reference;
    request
}

/// HBSP with its intrinsic noise waves, on the same circuit.
fn hbsp_with_noise(
    deck: &str,
    harmonics: usize,
    sidebands: i32,
    offset: Value,
) -> PspAnalysisResult {
    let netlist = Netlist::parse(deck).unwrap();
    let engine = Engine::default();
    let point = engine
        .run_hb(
            &netlist,
            HbConfig::new(F1)
                .with_harmonics(harmonics)
                .with_oversample(4)
                .with_tolerance(1e-12),
        )
        .unwrap();
    engine
        .prepare_psp_from_hb_with_noise_and_abort(
            &netlist,
            PacConfig::new()
                .with_sweep(offset, offset, 1)
                .with_sweep_type(PacSweepType::Linear)
                .with_sidebands(-sidebands, sidebands)
                .with_tolerances(1e-9, 1e-15),
            &point.operating_point,
            true,
            &NoAbort,
        )
        .unwrap()
        .run_with_abort(&NoAbort)
        .unwrap()
}

/// The largest error between two values, relative to `scale`.
fn relative(value: Complex64, expected: Complex64, scale: Value) -> Value {
    (value - expected).norm() / scale
}

/// QPSP's noise waves and noise parameters with a silent second tone
/// against HBSP's, sideband for sideband on the `reported` ones; returns the
/// largest relative differences of the correlations and of the parameters.
/// Both read the terminations' noise at every solved sideband into the
/// parameters.
fn compare_noise_with_hbsp(
    deck: &str,
    solved: usize,
    reported: i32,
    terminations_at_ports: bool,
) -> (Value, Value) {
    let offset = 0.13e6;
    let periodic = hbsp_with_noise(deck, 2 * solved, reported, offset);
    let hb_bands = 2 * reported as usize + 1;
    let tuples = (-reported..=reported).map(|k| [k, 0]).collect::<Vec<_>>();
    let (netlist, engine, point) = steady(deck, [solved, 1], None);
    let result = qpsp(
        &netlist,
        &engine,
        &point,
        noisy(
            request(&[offset], listed(&tuples)),
            Some(QpspNoiseReference {
                input_port: 1,
                output_port: 2,
                input_lattice: None,
                output_lattice: Some(vec![1, 0]),
                image_lattice: Some(vec![-1, 0]),
                terminations_at_ports,
                ..Default::default()
            }),
        ),
    );
    let correlation = &periodic.noise.as_ref().unwrap()[0].wave_correlation;
    let channel = |port: usize, k: i32| port * hb_bands + (k + reported) as usize;
    let scale = (0..2 * hb_bands)
        .map(|index| correlation[index][index].norm())
        .fold(0.0, Value::max);
    assert!(scale > 0.0);
    let mut worst_correlation: Value = 0.0;
    for output in 0..2 {
        for input in 0..2 {
            for (output_band, k) in (-reported..=reported).enumerate() {
                for (input_band, m) in (-reported..=reported).enumerate() {
                    let expected = correlation[channel(output, k)][channel(input, m)];
                    let value = result
                        .noise_correlation(0, output, output_band, input, input_band)
                        .unwrap();
                    worst_correlation = worst_correlation.max(relative(value, expected, scale));
                }
            }
        }
    }
    let expected = periodic
        .derive_noise_parameters_with_abort(
            &PeriodicPortNoiseReference {
                input_port: 1,
                output_port: 2,
                input_sideband: 0,
                output_sideband: 1,
                image_sideband: Some(-1),
                terminations_at_ports,
                ..Default::default()
            },
            crate::constants::K_BOLTZMANN,
            &NoAbort,
        )
        .unwrap()[0];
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
    worst_parameter = worst_parameter.max(relative(
        value.optimum_source_reflection,
        single.optimum_source_reflection,
        single.optimum_source_reflection.norm().max(1e-3),
    ));
    (worst_correlation, worst_parameter)
}

#[test]
fn with_one_tone_driven_qpsp_noise_matches_hbsp_noise() {
    // An ideal multiplier between two noisy resistors is exact in both solves.
    let matched = "one-LO multiplier
P1 a 0 portnum=1 z0=50
RA a 0 50
V1 c1 0 SIN(0 1 1000000)
B1 0 b I=0.01*V(a)*V(c1)
RB b 0 50
CB b 0 1n
P2 b 0 portnum=2 z0=50
.end
";
    for (reported, at_ports) in [(2, false), (2, true), (1, false), (1, true)] {
        let (correlations, parameters) = compare_noise_with_hbsp(matched, 2, reported, at_ports);
        eprintln!(
            "QPSP against HBSP, matched, {reported} reported: correlations {correlations:e}, \
             parameters {parameters:e}"
        );
        assert!(
            correlations < 1e-9 && parameters < 1e-9,
            "matched, {reported} reported: correlations {correlations:e}, parameters {parameters:e}"
        );
    }
    // Port 1 terminated in half its reference: each noise wave is carried
    // through the mismatch with the conversion terms of S', as PSP carries it.
    let mismatched = "one-LO multiplier off its reference
.subckt generator a b params: number=1 reference=50
P1 a b portnum={number} z0={reference}
.ends
X1 a 0 generator M=2 number=1 reference=50
RA a 0 50
CA a 0 2n
V1 c1 0 SIN(0 1 1000000)
B1 0 b I=0.01*V(a)*V(c1)
RB b 0 50
CB b 0 1n
P2 b 0 portnum=2 z0=50
.end
";
    for (reported, at_ports) in [(2, false), (2, true), (1, false), (1, true)] {
        let (correlations, parameters) = compare_noise_with_hbsp(mismatched, 2, reported, at_ports);
        eprintln!(
            "QPSP against HBSP, mismatched, {reported} reported: correlations {correlations:e}, \
             parameters {parameters:e}"
        );
        assert!(
            correlations < 1e-9 && parameters < 1e-9,
            "mismatched, {reported} reported: correlations {correlations:e}, parameters {parameters:e}"
        );
    }
}

#[test]
fn a_series_resistor_has_a_three_decibel_noise_figure_at_every_sideband() {
    let deck = format!(
        "series resistor
P1 a 0 portnum=1 z0=50
R1 a b 50
P2 b 0 portnum=2 z0=50
{}.end
",
        pumps()
    );
    let (netlist, engine, point) = steady(&deck, [1, 1], None);
    let temperature = engine.config.temperature;
    let thermal = crate::constants::K_BOLTZMANN * temperature;
    let lattices = qpsp(
        &netlist,
        &engine,
        &point,
        request(&[1e3], QpspLattices::All),
    )
    .lattices;
    assert_eq!(lattices.len(), 9);
    for tuple in lattices {
        let result = qpsp(
            &netlist,
            &engine,
            &point,
            noisy(
                request(&[0.37e6], QpspLattices::Listed(vec![tuple.clone()])),
                Some(QpspNoiseReference {
                    input_lattice: Some(tuple.clone()),
                    output_lattice: Some(tuple.clone()),
                    reference_temperature_kelvin: temperature,
                    termination_temperature_kelvin: temperature,
                    ..Default::default()
                }),
            ),
        );
        let parameters = result.noise_parameters.as_ref().unwrap()[0];
        let figure = 10.0 * parameters.noise_factor.log10();
        assert!(
            (parameters.noise_factor - 2.0).abs() < 1e-9,
            "{tuple:?}: F = {}",
            parameters.noise_factor
        );
        assert!(
            (figure - 3.010_299_956_639_812).abs() < 1e-8,
            "{tuple:?}: {figure} dB"
        );
        assert!(
            (parameters.noise_resistance_ohm - 50.0).abs() < 1e-7,
            "{tuple:?}: Rn = {}",
            parameters.noise_resistance_ohm
        );
        // The resistor's own waves leave both ports anti-correlated.
        let own = result.noise_correlation(0, 0, 0, 0, 0).unwrap() / thermal;
        let cross = result.noise_correlation(0, 1, 0, 0, 0).unwrap() / thermal;
        assert!(
            (own - 4.0 / 9.0).norm() < 1e-9,
            "{tuple:?}: Cw1_1 = {own} kT"
        );
        assert!(
            (cross + 4.0 / 9.0).norm() < 1e-9,
            "{tuple:?}: Cw2_1 = {cross} kT"
        );
    }
}

#[test]
fn a_balanced_pair_of_series_resistors_reads_its_closed_form_in_mixed_mode() {
    let deck = format!(
        "balanced thermal network
P1 a 0 portnum=1 z0=50
P2 b 0 portnum=2 z0=50
P3 c 0 portnum=3 z0=50
P4 d 0 portnum=4 z0=50
R1 a c 50
R2 b d 50
{}.end
",
        pumps()
    );
    let (netlist, engine, point) = steady(&deck, [1, 1], None);
    let temperature = engine.config.temperature;
    let thermal = crate::constants::K_BOLTZMANN * temperature;
    let mut mixed = noisy(
        request(&[0.37e6], listed(&[[0, 0], [1, -1]])),
        Some(QpspNoiseReference {
            input_port: 1,
            output_port: 3,
            input_lattice: Some(vec![1, -1]),
            output_lattice: Some(vec![1, -1]),
            reference_temperature_kelvin: temperature,
            ..Default::default()
        }),
    );
    mixed.mixed_mode = true;
    let result = qpsp(&netlist, &engine, &point, mixed);
    assert_eq!(result.trace_name(2, 0, 0, 0), "Sdd21");
    assert_eq!(result.trace_name(3, 1, 0, 0), "Scd21[k=(1,-1),m=(0,0)]");
    assert_eq!(result.noise_trace_name(0, 0, 2, 0), "Cwdd1_2");
    // d1, c1, d2, c2: each mode crosses its own line pair as a single-ended
    // 50 ohm series resistor between 50 ohm ports does, and no mode converts.
    for band in 0..2 {
        for output in 0..4 {
            for input in 0..4 {
                let same_mode = output % 2 == input % 2;
                let expected = match (same_mode, output / 2 == input / 2) {
                    (false, _) => 0.0,
                    (true, true) => 1.0 / 3.0,
                    (true, false) => 2.0 / 3.0,
                };
                let value = result.coefficient(0, output, band, input, band);
                assert!(
                    (value - expected).norm() < 1e-10,
                    "{}: {value}, expected {expected}",
                    result.trace_name(output, band, input, band)
                );
                for other in (0..2).filter(|other| *other != band) {
                    assert!(result.coefficient(0, output, other, input, band).norm() < 1e-12);
                }
            }
        }
    }
    let parameters = result.noise_parameters.as_ref().unwrap()[0];
    assert!((parameters.noise_factor - 2.0).abs() < 1e-9);
    // Rn is read against the differential reference, twice the port's.
    assert!((parameters.noise_resistance_ohm - 100.0).abs() < 1e-7);
    let band = result.lattice_index(&[1, -1]).unwrap();
    let correlation = |output: usize, input: usize| {
        result
            .noise_correlation(0, output, band, input, band)
            .unwrap()
            / thermal
    };
    assert!((correlation(0, 2) + 4.0 / 9.0).norm() < 1e-9, "Cwdd1_2");
    assert!((correlation(0, 0) - 4.0 / 9.0).norm() < 1e-9, "Cwdd1_1");
    assert!(correlation(0, 3).norm() < 1e-10, "Cwdc1_2");
}

/// With each termination at its own port's temperature the load is silent
/// on every sideband: against one temperature on every other channel, the
/// noise factor loses exactly the share of the load's other sidebands that
/// the scattering matrix carries to the output.
#[test]
fn terminations_at_their_ports_leave_the_load_out_on_every_sideband() {
    let deck = format!(
        "pumped load
P1 a 0 portnum=1 z0=50
RA a 0 50
{}B1 0 b I=0.01*V(a)*(1+V(c1))
B2 0 b I=0.005*V(b)*V(c2)
RB b 0 50
P2 b 0 portnum=2 z0=50
.end
",
        pumps()
    );
    let (netlist, engine, point) = steady(&deck, [1, 1], None);
    let temperature = engine.config.temperature;
    let reference = |terminations_at_ports| QpspNoiseReference {
        reference_temperature_kelvin: temperature,
        termination_temperature_kelvin: temperature,
        terminations_at_ports,
        ..Default::default()
    };
    let run = |terminations_at_ports| {
        qpsp(
            &netlist,
            &engine,
            &point,
            noisy(
                request(&[0.37e6], QpspLattices::All),
                Some(reference(terminations_at_ports)),
            ),
        )
    };
    let uniform = run(false);
    let at_ports = run(true);
    let bands = uniform.lattices.len();
    let channels = uniform.channels();
    let zero = uniform
        .lattices
        .iter()
        .position(|tuple| tuple.iter().all(|index| *index == 0))
        .unwrap();
    let entry = |output: usize, input: usize| uniform.scattering[0][output * channels + input];
    let (input, output) = (zero, bands + zero);
    let load = (0..bands)
        .filter(|band| *band != zero)
        .map(|band| entry(output, bands + band).norm_sqr())
        .sum::<Value>()
        / entry(output, input).norm_sqr();
    assert!(
        load > 1e-6,
        "the pump converts the load's other sidebands: {load}"
    );
    let factor =
        |result: &QpspAnalysisResult| result.noise_parameters.as_ref().unwrap()[0].noise_factor;
    let (uniform, at_ports) = (factor(&uniform), factor(&at_ports));
    assert!(
        ((uniform - at_ports) - load).abs() <= 1e-9 * uniform,
        "F {uniform} with every channel at {temperature} K, {at_ports} with the load silent; \
         the load's share is {load}"
    );
    let mut mixed = noisy(
        request(&[0.37e6], QpspLattices::Zero),
        Some(reference(true)),
    );
    mixed.mixed_mode = true;
    let refused = engine
        .run_qpsp_from_qpss_with_abort(&netlist, mixed, &point, &NoAbort)
        .unwrap_err()
        .to_string();
    assert!(
        refused.contains("TUNUSED=PORTS reads each port's own termination"),
        "{refused}"
    );
}

#[test]
fn qpsp_noise_and_mixed_mode_refuse_with_what_to_change() {
    let deck = format!(
        "two-LO multiplier
P1 a 0 portnum=1 z0=50
RA a 0 50
{}B1 0 b I=0.01*V(a)*V(c1)*V(c2)
RB b 0 50
P2 b 0 portnum=2 z0=50
.end
",
        pumps()
    );
    let (netlist, engine, point) = steady(&deck, [1, 1], None);
    let base = || request(&[1e3], QpspLattices::Zero);
    let reference = |change: fn(&mut QpspNoiseReference)| {
        let mut reference = QpspNoiseReference::default();
        change(&mut reference);
        noisy(base(), Some(reference))
    };
    let mut without_correlations = reference(|_| {});
    without_correlations.noise_correlations = false;
    let mut odd = base();
    odd.mixed_mode = true;
    odd.ports = vec![1];
    for (request, expected) in [
        (
            without_correlations,
            "QPSP: noise parameters are derived from the noise correlations; set DONOISE=YES, \
             or remove NOISEIN= and NOISEOUT=",
        ),
        (
            odd,
            "QPSP: MIXEDMODE=YES pairs the reported ports in report order, and PORTS= lists 1; \
             list an even number of ports",
        ),
        (
            reference(|reference| reference.input_lattice = Some(vec![2, 0])),
            "QPSP: the noise input sideband (2,0) lies outside the harmonics the .QPSS before \
             it keeps (HARMS=(1,1)); raise them on the .QPSS card or remove the sideband",
        ),
        (
            reference(|reference| reference.output_port = 3),
            "QPSP: NOISEOUT=3 is past the 2 reported ports; give a report position from 1 to 2",
        ),
        (
            reference(|reference| {
                reference.output_port = 1;
                reference.output_lattice = Some(vec![0, 0]);
            }),
            "QPSP: the noise input and output are the same channel; give NOISEOUT= another \
             port or NOISEOUTLATTICE= another sideband",
        ),
        (
            reference(|reference| reference.image_lattice = Some(vec![0, 0])),
            "QPSP: IMAGELATTICE= is the input's own sideband; give the image another sideband",
        ),
    ] {
        assert_eq!(refusal(&netlist, &engine, &point, request), expected);
    }
    let mut mixed = base();
    mixed.mixed_mode = true;
    let (netlist, engine, point) = steady(
        &deck.replace("P2 b 0 portnum=2 z0=50", "P2 b 0 portnum=2 z0=75"),
        [1, 1],
        None,
    );
    assert_eq!(
        refusal(&netlist, &engine, &point, mixed.clone()),
        "QPSP: MIXEDMODE=YES pairs port 1 with port 2, whose references differ (50 and 75 \
         ohms); give the two ports one z0"
    );
    let (netlist, engine, point) = steady(
        &deck.replace(".end", "P3 b 0 portnum=3 z0=50\n.end"),
        [1, 1],
        None,
    );
    assert_eq!(
        refusal(&netlist, &engine, &point, mixed),
        "QPSP: MIXEDMODE=YES pairs the reported ports in report order, and the run reports 3 \
         ports; report an even number in PORTS="
    );
}
