//! The functional parts of the embedded functional library, checked against
//! their own parameters.
//!
//! Each part resolves by name with no include. Every check is analytic: the
//! deck sets a parameter and the test measures the behaviour that parameter
//! names. Where LTspice has an equivalent part, a few scalars from an
//! LTspice 26.1.1 batch run of the same deck are pinned beside the analytic
//! value; QSPICE has no netlist form of a generic op-amp to vote with.

use rspice_core::NoAbort;
use rspice_core::engine::{Engine, SimulationConfig, TransientResult};
use rspice_core::netlist::Netlist;
use rspice_core::notice::{EngineNotice, NoticeCollector};

fn parse(deck: &str) -> Netlist {
    Netlist::parse(deck).unwrap_or_else(|error| panic!("deck parses: {error}\n{deck}"))
}

fn assert_close(label: &str, actual: f64, expected: f64, tolerance: f64) {
    assert!(
        (actual - expected).abs() <= tolerance,
        "{label}: {actual:.9e} vs {expected:.9e} (tolerance {tolerance:e})"
    );
}

fn op_voltages(deck: &str, nodes: &[&str]) -> Vec<f64> {
    let op = Engine::default()
        .run_dc_op(&parse(deck))
        .unwrap_or_else(|error| panic!("operating point solves: {error}\n{deck}"));
    nodes
        .iter()
        .map(|node| {
            op.try_voltage_named(node)
                .unwrap_or_else(|| panic!("no voltage for {node}"))
        })
        .collect()
}

fn op_currents(deck: &str, sources: &[&str]) -> Vec<f64> {
    let op = Engine::default()
        .run_dc_op(&parse(deck))
        .unwrap_or_else(|error| panic!("operating point solves: {error}\n{deck}"));
    sources
        .iter()
        .map(|source| {
            op.branch_current_named(source)
                .unwrap_or_else(|| panic!("no current for {source}"))
        })
        .collect()
}

/// The time `node` first crosses `level` rising, interpolated.
fn rising_crossing(time: &[f64], wave: &[f64], level: f64) -> f64 {
    let index = wave
        .windows(2)
        .position(|pair| pair[0] < level && pair[1] >= level)
        .unwrap_or_else(|| panic!("never rises through {level}"));
    let fraction = (level - wave[index]) / (wave[index + 1] - wave[index]);
    time[index] + fraction * (time[index + 1] - time[index])
}

/// The time `node` first crosses `level` falling, interpolated.
fn falling_crossing(time: &[f64], wave: &[f64], level: f64) -> f64 {
    let inverted = wave.iter().map(|value| -value).collect::<Vec<_>>();
    rising_crossing(time, &inverted, -level)
}

/// The value of `wave` at `at`, interpolated.
fn value_at(time: &[f64], wave: &[f64], at: f64) -> f64 {
    let index = time
        .windows(2)
        .position(|pair| pair[0] <= at && at <= pair[1])
        .unwrap_or_else(|| panic!("{at} is outside the run"));
    let fraction = (at - time[index]) / (time[index + 1] - time[index]);
    wave[index] + fraction * (wave[index + 1] - wave[index])
}

fn transient(deck: &str, stop: f64, step: f64) -> TransientResult {
    Engine::default()
        .run_tran(&parse(deck), stop, step)
        .unwrap_or_else(|error| panic!("transient solves: {error}\n{deck}"))
}

fn waveform<'a>(tran: &'a TransientResult, node: &str) -> &'a [f64] {
    tran.try_voltage_waveform_named(node)
        .unwrap_or_else(|| panic!("no waveform for {node}"))
}

const SUPPLIES: &str = "VP vp 0 5\nVN vn 0 -5\n";

#[test]
fn op_amp_open_loop_response_is_its_gain_and_gain_bandwidth() {
    // Open loop for AC, closed at DC through a 1 GOhm / 1 F servo.
    let deck = "* op-amp open loop
VP vp 0 15
VN vn 0 -15
VIN in 0 0 AC 1
X1 in fb vp vn out RSPICE_FN_OPAMP AVOL=200k GBW=10Meg
RF out fb 1G
CF fb 0 1
.end
";
    let frequencies = [1.0, 10.0, 1e6, 1e7];
    let ac = Engine::default()
        .run_ac(&parse(deck), &frequencies)
        .expect("AC solves");
    let out = |index: usize| {
        let point = &ac[index];
        let node = point
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("out"))
            .expect("out solved");
        point.voltages[node]
    };
    // H(f) = AVOL / (1 + j f AVOL / GBW).
    for (index, frequency) in frequencies.iter().enumerate() {
        let pole = 1e7 / 2e5;
        let expected = 2e5 / (1.0 + (frequency / pole).powi(2)).sqrt();
        assert_close("|H|", out(index).norm(), expected, 2e-3 * expected);
    }
    // LTspice 26.1.1 batch, UniversalOpAmp2 with equal parameters: 105.836 dB
    // and -11.31 degrees at 10 Hz, -90.00 degrees at 1 MHz, unity gain at
    // 9.988 MHz.
    assert_close("dB at 10 Hz", 20.0 * out(1).norm().log10(), 105.836, 0.02);
    assert_close("phase at 10 Hz", out(1).arg().to_degrees(), -11.31, 0.05);
    assert_close("phase at 1 MHz", out(2).arg().to_degrees(), -90.0, 0.05);
    assert_close("|H(GBW)|", out(3).norm(), 1.0, 2e-3);
}

#[test]
fn op_amp_slews_at_its_slew_rate() {
    let deck = format!(
        "* op-amp slew
{SUPPLIES}VIN in 0 PULSE(-2 2 1u 1n 1n 5u 10u)
X1 in out vp vn out RSPICE_FN_OPAMP SLEW=10Meg
RL out 0 10k
.end
"
    );
    let tran = Engine::default()
        .run_tran(&parse(&deck), 3e-6, 1e-9)
        .expect("transient solves");
    let wave = tran.try_voltage_waveform_named("out").expect("out solved");
    let rising = rising_crossing(&tran.time, wave, 1.0) - rising_crossing(&tran.time, wave, -1.0);
    // LTspice 26.1.1 batch, UniversalOpAmp2 Slew=10Meg: 9.931 V/us over the
    // same crossings.
    assert_close("slew rate", 2.0 / rising, 10e6, 0.01 * 10e6);
}

#[test]
fn op_amp_output_swing_stops_its_headroom_inside_the_supply_pins() {
    // Open loop, overdriven both ways, lightly loaded: the output sits at the
    // clamp less the drop across ROUT.
    let deck = |vp: f64, headroom: f64| {
        format!(
            "* op-amp swing
VP vp 0 {vp}
VN vn 0 -5
VH hi 0 1
VL lo 0 -1
XH hi 0 vp vn outh RSPICE_FN_OPAMP HEADROOM={headroom}
XL lo 0 vp vn outl RSPICE_FN_OPAMP HEADROOM={headroom}
RH outh 0 1Meg
RL outl 0 1Meg
.end
"
        )
    };
    for (vp, headroom) in [(5.0, 0.5), (5.0, 0.0), (12.0, 1.2)] {
        let [high, low] = op_voltages(&deck(vp, headroom), &["outh", "outl"])[..] else {
            unreachable!()
        };
        let top = vp - headroom;
        let bottom = -5.0 + headroom;
        assert_close("high clip", high, top * (1.0 - 50e-6), 1e-4);
        assert_close("low clip", low, bottom * (1.0 - 50e-6), 1e-4);
    }
}

#[test]
fn op_amp_output_current_stops_at_its_limits_and_comes_from_its_supply_pins() {
    let deck = format!(
        "* op-amp current limit
{SUPPLIES}VS in 0 2
X1 in out vp vn out RSPICE_FN_OPAMP ISRC=20m ISNK=30m IQ=1m
RL out 0 10
.end
"
    );
    let [out] = op_voltages(&deck, &["out"])[..] else {
        unreachable!()
    };
    assert_close("sourced current", out / 10.0, 20e-3, 0.005 * 20e-3);
    let [vp, vn] = op_currents(&deck, &["VP", "VN"])[..] else {
        unreachable!()
    };
    // Sourced current leaves V+; V- returns only the quiescent current.
    assert_close("V+ current", -vp, 1e-3 + out / 10.0, 1e-6);
    assert_close("V- current", vn, 1e-3, 1e-6);

    let sink = deck.replace("VS in 0 2", "VS in 0 -2");
    let [out] = op_voltages(&sink, &["out"])[..] else {
        unreachable!()
    };
    // The limit is the asymptote of a hyperbolic tangent: with the internal
    // node at the rail this load reaches 99.6 % of it.
    assert_close("sunk current", out / 10.0, -30e-3, 0.005 * 30e-3);
    // LTspice 26.1.1 batch, UniversalOpAmp2 Ilimit=25m into 10 Ohm: 24.9995 mA.
    let [vp, vn] = op_currents(&sink, &["VP", "VN"])[..] else {
        unreachable!()
    };
    assert_close("V+ current while sinking", -vp, 1e-3, 1e-6);
    assert_close("V- current while sinking", vn, 1e-3 - out / 10.0, 1e-6);
}

#[test]
fn op_amp_input_offset_and_bias_currents_are_its_parameters() {
    let deck = format!(
        "* op-amp offsets
{SUPPLIES}VS in 0 0.5
X1 in out1 vp vn out1 RSPICE_FN_OPAMP VOS=1m
RB in2 0 1Meg
X2 in2 out2 vp vn out2 RSPICE_FN_OPAMP IB=100n IOS=20n
.end
"
    );
    let [out1, out2] = op_voltages(&deck, &["out1", "out2"])[..] else {
        unreachable!()
    };
    // LTspice 26.1.1 batch, UniversalOpAmp2 Vos=1m follower: +1.000 mV.
    assert_close("follower with offset", out1, 0.501, 1e-5);
    // IN+ draws IB + IOS/2 through 1 MOhm.
    assert_close("bias drop", out2, -110e-9 * 1e6, 1e-5);
}

#[test]
fn op_amp_noise_densities_are_its_parameters() {
    let noise = |deck: &str, frequencies: &[f64]| -> Vec<f64> {
        Engine::default()
            .run_noise_named_with_input_source_and_abort(
                &parse(deck),
                "out",
                None,
                "VIN",
                frequencies,
                300.15,
                &NoAbort,
            )
            .expect("noise solves")
            .iter()
            .map(|point| point.output_noise_density.sqrt())
            .collect()
    };
    // A follower driven from a stiff source shows en alone, with its corner.
    let follower = "* op-amp en
VP vp 0 15
VN vn 0 -15
VIN in 0 0 AC 1
X1 in out vp vn out RSPICE_FN_OPAMP EN=10n ENK=100 IN=0
.end
";
    for (density, frequency) in noise(follower, &[10.0, 1e4])
        .into_iter()
        .zip([10.0_f64, 1e4])
    {
        let expected = 10e-9 * (1.0 + 100.0 / frequency).sqrt();
        assert_close("en", density, expected, 2e-3 * expected);
    }
    // LTspice 26.1.1 batch, UniversalOpAmp2 with equal parameters: gain 10,
    // 10 kOhm source, en 10n/100 Hz, in 1p/100 Hz.
    let amplifier = "* op-amp noise
VP vp 0 15
VN vn 0 -15
VIN src 0 0 AC 1
RS src inp 10k
X1 inp fb vp vn out RSPICE_FN_OPAMP AVOL=200k EN=10n ENK=100 IN=1p INK=100
RF out fb 9k
RG fb 0 1k
.end
";
    for (density, expected) in noise(amplifier, &[10.0, 1e3, 1e5]).into_iter().zip([
        5.086_580e-7,
        2.052_627e-7,
        1.989_207e-7,
    ]) {
        assert_close("output noise", density, expected, 3e-3 * expected);
    }
}

/// A two-section RC low-pass on a mid-supply bias, buffered by the op-amp as
/// a follower: the circuit a user builds first with the shelf's part.
const FOLLOWER_FILTER: &str = "* op-amp follower filter
VDD vdd 0 DC 3.3
VIN in 0 SIN(0 0.1 1k) AC 1
CIN in bias 1u
RB1 vdd bias 100k
RB2 bias 0 100k
R1 bias net7 {rser}
C1 net7 0 {cfilt}
R2 net7 net9 {rser}
C2 net9 0 {cfilt}
XU1 net9 out vdd 0 out RSPICE_FN_OPAMP
RL out 0 {rload}
.param rser=1.6k cfilt=10n rload=10k
.end
";

#[test]
fn op_amp_follower_filter_operating_point_is_a_direct_newton_solve() {
    // The direct solve alone, with no GMIN or source stepping to fall back on.
    let mut direct_only = SimulationConfig::default();
    let aids = &mut direct_only.convergence_config;
    aids.gmin_stepping = false;
    aids.source_stepping = false;
    aids.pseudo_transient = false;
    aids.arc_length = false;
    let op = Engine::new(direct_only)
        .run_dc_op(&parse(FOLLOWER_FILTER))
        .unwrap_or_else(|error| panic!("the direct Newton solve converges: {error}"));
    // LTspice 26.1.1 batch: "Direct Newton iteration succeeded in finding
    // operating point", V(out) = 1.649991708524 (the gain error of AVOL=200k
    // under the 1.65 V bias).
    let out = op.try_voltage_named("out").expect("out solved");
    assert_close("V(out)", out, 1.649_991_708_524, 1e-9);

    // A transient's own operating point records no aid either.
    let collector = NoticeCollector::new();
    let _installed = collector.install();
    transient(FOLLOWER_FILTER, 1e-4, 1e-6);
    let aids = collector
        .take()
        .into_iter()
        .filter_map(|recorded| match recorded.notice {
            EngineNotice::ConvergenceAid(aid) => Some(aid),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(aids.is_empty(), "the operating point needed {aids:?}");
}

#[test]
fn op_amp_follower_filter_reaches_its_periodic_steady_state() {
    // The op-amp's OTA stages are memoryless, so the shooting period map
    // carries them with nothing to capture.
    let result = Engine::default()
        .run_pss(
            &parse(FOLLOWER_FILTER),
            rspice_core::analysis::PssConfig::new(1e3).with_harmonics(20),
        )
        .unwrap_or_else(|error| panic!("PSS solves: {error}"))
        .result;
    let out = 1 + result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("out"))
        .expect("out solved");
    let harmonics = result.harmonics(out, 3);
    // LTspice 26.1.1 batch, the same deck with the library's subcircuit:
    // operating point V(out) = 1.649991709; AC at 1 kHz 0.9485153 at
    // -16.50674 degrees; the last period of a 400 ms transient, .FOUR
    // 9.485e-2 fundamental and harmonics below 4e-10. The bounds are the
    // default shooting grid's own error, which an ideal follower shows too.
    assert_close("DC", result.dc(out), 1.649_991_709, 1e-5);
    assert_close("fundamental", harmonics[1].magnitude, 0.094_851_53, 1e-6);
    assert_close(
        "phase",
        harmonics[1].sine_referenced_phase(),
        -16.506_74,
        2e-3,
    );
    for harmonic in &harmonics[2..] {
        assert!(
            harmonic.magnitude < 1e-6,
            "harmonic {} is {:e}",
            harmonic.harmonic_number,
            harmonic.magnitude
        );
    }
}

/// The inverting amplifier's periodic steady state, solved on `extra`
/// beside it, checked against LTspice.
fn check_inverting_amplifier_steady_state(extra: &str) -> rspice_core::engine::PssAnalysisResult {
    // Nothing reactive reaches the output: the shooting's consistency solve
    // at t = 0 finds it behind the feedback resistors, where a guess at zero
    // drives the output stage from one current limit to the other.
    let deck = format!(
        "* inverting amplifier
VSUP sup 0 5
VMID mid 0 2.5
VT tone mid SIN(0 0.05 1k) AC 1
RI tone n1 10k
RF n1 out 100k
RL out mid 10k
X1 mid n1 sup 0 out RSPICE_FN_OPAMP
{extra}.end
"
    );
    let analysis = Engine::default()
        .run_pss(
            &parse(&deck),
            rspice_core::analysis::PssConfig::new(1e3).with_harmonics(5),
        )
        .unwrap_or_else(|error| panic!("PSS solves: {error}"));
    let result = &analysis.result;
    let out = 1 + result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("out"))
        .expect("out solved");
    let harmonics = result.harmonics(out, 3);
    // LTspice 26.1.1 batch, the same deck with the library's subcircuit:
    // operating point V(out) = 2.499862503; AC at 1 kHz
    // -9.999435985 + j0.011059329, so 0.05 V gives 0.4999721050 at
    // 179.9366312 degrees.
    assert_close("DC", result.dc(out), 2.499_862_503, 1e-7);
    assert_close("fundamental", harmonics[1].magnitude, 0.499_972_105, 1e-7);
    assert_close(
        "phase",
        harmonics[1].sine_referenced_phase(),
        179.936_631_2,
        1e-4,
    );
    for harmonic in &harmonics[2..] {
        assert!(
            harmonic.magnitude < 1e-6,
            "harmonic {} is {:e}",
            harmonic.harmonic_number,
            harmonic.magnitude
        );
    }
    analysis
}

#[test]
fn op_amp_inverting_amplifier_reaches_its_periodic_steady_state() {
    check_inverting_amplifier_steady_state("");
}

#[test]
fn op_amp_inverting_amplifier_reads_its_harmonics_off_an_event_orbit() {
    // An isolated switch that never moves takes event shooting, whose orbit
    // lies on the stabilization's own uneven steps: its spectrum is the
    // waveform's, not the grid's.
    let analysis = check_inverting_amplifier_steady_state(
        "S9 x 0 xc 0 idle\nRX x 0 1k\nVXC xc 0 DC 0\n.model idle sw vt=0.5 ron=1 roff=1meg\n",
    );
    assert!(!analysis.mesh.is_empty(), "event shooting solves the orbit");
    // The op-amp's OTA stages keep no state and their partials are their
    // currents' exact derivatives, so the orbit's monodromy is the period
    // map's variational recurrence, confirmed against the map.
    assert!(analysis.recurrence_confirmed);
}

#[test]
fn op_amp_follower_filter_harmonic_balance_is_its_ac_response_on_its_bias() {
    // The OTA stages are sampled at the collocation points like any
    // nonlinear device; at 0.1 V the follower stays linear, so the orbit is
    // the operating point plus the AC response at the tone.
    let netlist = parse(FOLLOWER_FILTER);
    let hb = Engine::default()
        .run_hb(
            &netlist,
            rspice_core::analysis::harmonic_balance::HbConfig::new(1e3).with_harmonics(20),
        )
        .unwrap_or_else(|error| panic!("HB solves: {error}"));
    let out = hb
        .result
        .spectral_voltages
        .iter()
        .find(|voltage| voltage.node_name.eq_ignore_ascii_case("out"))
        .expect("out solved");
    // LTspice 26.1.1 batch: operating point V(out) = 1.649991708524, AC at
    // 1 kHz V(out) = 0.9094235152 - 0.2694998705j per volt; the spectrum is
    // cosine-referenced, the tone a 0.1 V sine.
    let expected = 0.1
        * num_complex::Complex64::new(0.909_423_515_2, -0.269_499_870_5)
        * num_complex::Complex64::new(0.0, -1.0);
    assert_close("DC", out.coefficients[0].re, 1.649_991_708_524, 1e-9);
    assert_close("fundamental re", out.coefficients[1].re, expected.re, 1e-9);
    assert_close("fundamental im", out.coefficients[1].im, expected.im, 1e-9);
    for (harmonic, coefficient) in out.coefficients.iter().enumerate().skip(2) {
        assert!(
            coefficient.norm() < 1e-9,
            "harmonic {harmonic} is {:e}",
            coefficient.norm()
        );
    }

    // Periodic AC about the orbit: no conversion between sidebands, and the
    // through response is the AC response at the offset. LTspice 26.1.1 AC
    // at 10 kHz: V(out) = 7.940593261e-4 - 0.3304661783j per volt.
    use rspice_core::analysis::{PacConfig, PacSweepType};
    let pac = Engine::default()
        .run_pac(
            &netlist,
            PacConfig::new()
                .with_fundamental(1e3)
                .with_sweep(1e4, 1e4, 1)
                .with_sweep_type(PacSweepType::Linear)
                .with_sidebands(-1, 1)
                .with_input_source("vin")
                .with_output_node("out"),
        )
        .unwrap_or_else(|error| panic!("PAC solves: {error}"));
    let through = pac
        .result
        .conversion_matrix
        .get(0, 0, 0)
        .expect("sideband 0");
    assert_close("PAC re", through.re, 7.940_593_261e-4, 1e-9);
    assert_close("PAC im", through.im, -0.330_466_178_3, 1e-9);
    for sideband in [-1, 1] {
        let converted = pac
            .result
            .conversion_matrix
            .get(0, sideband, 0)
            .expect("sideband");
        assert!(converted.norm() < 1e-9, "sideband {sideband}: {converted}");
    }
}

#[test]
fn op_amp_follower_filter_periodic_noise_is_its_noise_on_its_bias() {
    // The orbit is the operating point plus a linear response, so nothing
    // modulates the noise: each offset's output noise is the stationary
    // noise at that frequency, the op-amp's input voltage noise and its
    // flicker corner included.
    let pnoise = Engine::default()
        .run_pnoise(
            &parse(FOLLOWER_FILTER),
            1e3,
            &[10.0, 100.0, 2.5e3],
            "out",
            None,
            Some("vin"),
            3,
        )
        .unwrap_or_else(|error| panic!("PNoise solves: {error}"));
    // LTspice 26.1.1 batch `.noise V(out) VIN` on the same deck, output
    // noise in V/sqrt(Hz); of it, the OTA's input voltage noise alone is
    // 3.3166e-8 at 10 Hz (10n * sqrt(1 + 100/10)).
    for (density, expected) in
        pnoise
            .output_noise
            .iter()
            .zip([3.500_246_8e-8, 1.588_294_0e-8, 1.188_041_3e-8])
    {
        assert_close("output noise", density.sqrt(), expected, 1e-4 * expected);
    }
}

#[test]
fn op_amp_follower_filter_envelope_continues_from_its_carrier() {
    // A slow source on its own branch, frozen for the carrier and released
    // at slow time zero: the continuation starts on the carrier's orbit.
    let deck = FOLLOWER_FILTER.replace(
        ".end",
        "VSLOW slow 0 PWL(0 0 1m 0.1)\nRSLOW slow 0 1k\n.end",
    );
    let result = Engine::default()
        .run_envelope_with_abort(
            &parse(&deck),
            rspice_core::analysis::harmonic_balance::HbConfig::new(1e3).with_harmonics(8),
            &["VSLOW".into()],
            2e-3,
            1e-5,
            &NoAbort,
        )
        .unwrap_or_else(|error| panic!("envelope solves: {error}"));
    let transient = result.continued_transient();
    let out = waveform(transient, "out");
    // The orbit at phase zero, from the same LTspice operating point and AC
    // response: 1.649991709 + 0.1 * Re((0.9094235 - 0.2694999j) * -j).
    let start = 1.649_991_709 - 0.1 * 0.269_499_870_5;
    assert_close("V(out) at slow time zero", out[0], start, 1e-6);
    assert_close(
        "V(out) two periods on",
        *out.last().expect("rows"),
        start,
        2e-5,
    );
}

#[test]
fn every_functional_subcircuit_parses_and_its_default_instance_solves() {
    // Each part with its defaults, its positive supply pin at 5 V, its
    // negative or ground pin at ground and every other pin loaded to ground.
    let library = parse(rspice_core_base::builtin_lib::FUNCTIONAL_LIB);
    assert!(!library.subcircuits.is_empty());
    for subcircuit in &library.subcircuits {
        let mut deck = format!("* {} defaults\nVSUP sup 0 5\n", subcircuit.name);
        let mut probed = Vec::new();
        let mut nodes = Vec::new();
        for port in &subcircuit.ports {
            match port.to_ascii_uppercase().as_str() {
                "VP" | "VCC" => nodes.push("sup".to_owned()),
                "VN" | "GND" | "VSS" => nodes.push("0".to_owned()),
                _ => {
                    let node = format!("n_{port}");
                    deck.push_str(&format!("R_{port} {node} 0 100k\n"));
                    nodes.push(node.clone());
                    probed.push(node);
                }
            }
        }
        deck.push_str(&format!(
            "X1 {} {}\n.end\n",
            nodes.join(" "),
            subcircuit.name
        ));
        let probes = probed.iter().map(String::as_str).collect::<Vec<_>>();
        for (node, voltage) in probes.iter().zip(op_voltages(&deck, &probes)) {
            assert!(
                voltage.is_finite() && voltage.abs() <= 5.0 + 1e-6,
                "{} {node}: {voltage}",
                subcircuit.name
            );
        }
    }
}

const LOGIC_SUPPLIES: &str = "VP vp 0 5\nVN vn 0 0\n";

#[test]
fn comparator_trips_half_its_hysteresis_either_side_of_its_offset() {
    // A 20 mV/us ramp through a 1 V reference, up and back down. The output
    // moves TPD plus half an edge, 1.5 ns, after the input crosses.
    let deck = format!(
        "* comparator thresholds
{LOGIC_SUPPLIES}VIN in 0 PWL(0 0.9 10u 1.1 20u 0.9)
VR ref 0 1
X1 in ref vp vn out RSPICE_FN_COMPARATOR HYST=20m TPD=1n TRISE=1n TFALL=1n
RL out 0 100k
X2 in ref vp vn shifted RSPICE_FN_COMPARATOR HYST=20m VOS=5m TPD=1n TRISE=1n TFALL=1n
RL2 shifted 0 100k
.end
"
    );
    let tran = transient(&deck, 20e-6, 10e-9);
    let input = waveform(&tran, "in");
    for (node, offset) in [("out", 0.0), ("shifted", 5e-3)] {
        let output = waveform(&tran, node);
        let rise = rising_crossing(&tran.time, output, 2.5) - 1.5e-9;
        let fall = falling_crossing(&tran.time, output, 2.5) - 1.5e-9;
        let rising = value_at(&tran.time, input, rise);
        let falling = value_at(&tran.time, input, fall);
        assert_close("rising threshold", rising, 1.01 - offset, 0.2e-3);
        assert_close("falling threshold", falling, 0.99 - offset, 0.2e-3);
    }
}

#[test]
fn comparator_output_moves_its_propagation_delay_after_the_input_and_slews_its_edge_times() {
    // The input steps through the 1.0005 V rising threshold 0.05 ns into its
    // 0.1 ns edge at 1 us, and back down through 0.9995 V just after 6 us.
    let deck = format!(
        "* comparator delay
{LOGIC_SUPPLIES}VIN in 0 PULSE(0.9 1.1 1u 0.1n 0.1n 5u 10u)
VR ref 0 1
X1 in ref vp vn out RSPICE_FN_COMPARATOR TPD=100n TRISE=10n TFALL=20n
RL out 0 100k
.end
"
    );
    let tran = transient(&deck, 8e-6, 1e-9);
    let out = waveform(&tran, "out");
    let crossed_up = 1e-6 + 0.050_25e-9;
    let crossed_down = 6.0001e-6 + 0.050_25e-9;
    // The edge starts TPD after the crossing and is half done TRISE/2 later.
    let at = |level| rising_crossing(&tran.time, out, level);
    assert_close("rising delay", at(2.5) - crossed_up, 100e-9 + 5e-9, 0.2e-9);
    assert_close("10-90% rise", at(4.5) - at(0.5), 0.8 * 10e-9, 0.2e-9);
    let at = |level| falling_crossing(&tran.time, out, level);
    assert_close(
        "falling delay",
        at(2.5) - crossed_down,
        100e-9 + 10e-9,
        0.2e-9,
    );
    assert_close("90-10% fall", at(0.5) - at(4.5), 0.8 * 20e-9, 0.2e-9);
    // High is V+ divided between ROUT and the load.
    let high = out.iter().copied().fold(f64::MIN, f64::max);
    assert_close("output high", high, 5.0 * 100e3 / (100e3 + 50.0), 1e-6);
}

#[test]
fn comparator_open_collector_output_only_sinks() {
    // A 10 kOhm pull-up to its own 12 V rail: high is the pull-up rail, not
    // V+. Low, the stage sinks the pull-up current through ROUT up to its
    // limit: I = ISNK*tanh(V/(ROUT*ISNK)).
    let deck = |input: f64| {
        format!(
            "* open-collector comparator
{LOGIC_SUPPLIES}VPU pu 0 12
VIN in 0 {input}
VR ref 0 1
X1 in ref vp vn out RSPICE_FN_COMPARATOR OC=1
RPU pu out 10k
.end
"
        )
    };
    let high = op_voltages(&deck(1.1), &["out"])[0];
    assert_close("released", high, 12.0, 1e-6);
    let low = op_voltages(&deck(0.9), &["out"])[0];
    let sunk = (12.0 - low) / 10e3;
    assert_close(
        "sink law",
        sunk,
        20e-3 * (low / (50.0 * 20e-3)).tanh(),
        1e-9,
    );
    assert!((0.05..0.07).contains(&low), "low {low}");
    // V+ carries the quiescent current alone; the sunk current returns to V-.
    let currents = op_currents(&deck(0.9), &["vp", "vn"]);
    assert_close("I(V+)", -currents[0], 500e-6, 1e-9);
    assert_close("I(V-)", currents[1], 500e-6 + sunk, 1e-9);
}

/// An OTA with 100 uA into IABC between +-5 V supplies, its output held at
/// ground by a 0 V source or left open, as `output` says.
fn ota_deck(input: f64, parameters: &str, output: &str) -> String {
    format!(
        "* ota
{SUPPLIES}IB vp iabc 100u
VIN in 0 {input}
X1 in 0 iabc vp vn out RSPICE_FN_OTA {parameters}
{output}
.end
"
    )
}

#[test]
fn ota_output_current_is_its_bias_current_times_tanh_of_the_input_over_its_linear_range() {
    for input in [-0.2, -0.05, 1e-3, 0.05, 0.2] {
        let current = op_currents(&ota_deck(input, "", "VO out 0 0"), &["vo"])[0];
        let expected = 100e-6 * (input / 51.7e-3).tanh();
        assert_close("I(OUT)", current, expected, 1e-12 + 1e-6 * expected.abs());
    }
    // Small-signal transconductance IABC/VLIN, here 1 mS.
    let current = op_currents(&ota_deck(1e-4, "VLIN=0.1", "VO out 0 0"), &["vo"])[0];
    assert_close("gm", current / 1e-4, 1e-3, 1e-6);
    // VOS cancels an equal and opposite input.
    let current = op_currents(&ota_deck(-10e-3, "VOS=10m", "VO out 0 0"), &["vo"])[0];
    assert_close("offset", current, 0.0, 1e-12);
}

#[test]
fn ota_output_stops_its_headroom_inside_the_supply_pins() {
    // Open, the 100 uA output current would drive ROUT to 1 kV; the clamp
    // holds it HEADROOM inside each supply pin, plus 100 uA across 1 Ohm.
    for (parameters, headroom) in [("", 1.0), ("HEADROOM=0.25", 0.25)] {
        let high = op_voltages(&ota_deck(0.2, parameters, ""), &["out"])[0];
        assert_close("high", high, 5.0 - headroom, 0.2e-3);
        let low = op_voltages(&ota_deck(-0.2, parameters, ""), &["out"])[0];
        assert_close("low", low, -5.0 + headroom, 0.2e-3);
    }
}

#[test]
fn ota_output_held_past_its_headroom_only_drives_away_from_that_supply_pin() {
    // At a supply pin, a volt past the headroom, nothing is left of the
    // current toward that pin but what ROUT takes; the current away from it
    // is the whole one.
    let full = 100e-6 * (0.2_f64 / 51.7e-3).tanh();
    for (input, held, driven) in [
        (0.2, 5.0, 0.0),
        (-0.2, 5.0, -full),
        (0.2, -5.0, full),
        (-0.2, -5.0, 0.0),
    ] {
        let deck = ota_deck(input, "", &format!("VO out 0 {held}"));
        let current = op_currents(&deck, &["vo"])[0];
        assert_close("I(OUT)", current, driven - held / 10e6, 1e-11);
    }
}

#[test]
fn ota_bias_input_sits_above_v_minus_and_its_current_returns_there() {
    // 0.65 V plus 100 uA across 10 Ohm.
    let deck = ota_deck(0.2, "", "VO out 0 0");
    let bias = op_voltages(&deck, &["iabc"])[0];
    assert_close("IABC", bias, -5.0 + 0.65 + 100e-6 * 10.0, 1e-6);
    // The bias current and the sourced output current come from V+ (the
    // bias through IB); V- returns the bias current and the quiescent one.
    let sourced = 100e-6 * (0.2_f64 / 51.7e-3).tanh();
    let currents = op_currents(&deck, &["vp", "vn"]);
    assert_close("I(V+)", -currents[0], 1e-3 + 100e-6 + sourced, 1e-9);
    assert_close("I(V-)", currents[1], 1e-3 + 100e-6, 1e-9);
}

#[test]
fn ota_input_bias_currents_and_noise_are_its_parameters() {
    // Each input returns to ground through 10 kOhm: IN+ draws IB + IOS/2,
    // IN- draws IB - IOS/2, and RIN joins them.
    let deck = format!(
        "* ota input stage
{SUPPLIES}IB vp iabc 100u
RP inp 0 10k
RN inn 0 10k
X1 inp inn iabc vp vn out RSPICE_FN_OTA IB=1u IOS=0.2u RIN=1Meg
VO out 0 0
.end
"
    );
    let [inp, inn] = op_voltages(&deck, &["inp", "inn"])[..] else {
        unreachable!()
    };
    assert_close("V(IN+)", inp, -10.980_392e-3, 1e-8);
    assert_close("V(IN-)", inn, -9.019_608e-3, 1e-8);

    let noise = |deck: &str, frequencies: &[f64]| -> Vec<f64> {
        Engine::default()
            .run_noise_named_with_input_source_and_abort(
                &parse(deck),
                "out",
                None,
                "VIN",
                frequencies,
                300.15,
                &NoAbort,
            )
            .expect("noise solves")
            .iter()
            .map(|point| point.output_noise_density.sqrt())
            .collect()
    };
    // 100 uA of bias into a noiseless 1 kOhm load beside ROUT: the noise at
    // the output is the input's times IABC/VLIN times the load.
    let gain = 100e-6 / 51.7e-3 * (1e3 * 10e6 / (1e3 + 10e6));
    let ota = |source: &str, parameters: &str| {
        format!(
            "* ota noise
{SUPPLIES}IB vp iabc 100u
{source}
X1 inp 0 iabc vp vn out RSPICE_FN_OTA {parameters}
RL out 0 1k NOISY=0
.end
"
        )
    };
    // Driven from a stiff source, the input carries EN alone, with its corner.
    let stiff = ota("VIN inp 0 0 AC 1", "ENK=100");
    for (density, frequency) in noise(&stiff, &[10.0, 1e4]).into_iter().zip([10.0_f64, 1e4]) {
        let expected = 7e-9 * (1.0 + 100.0 / frequency).sqrt() * gain;
        assert_close("en", density, expected, 2e-3 * expected);
    }
    // IN flows through a noiseless 10 kOhm source resistance.
    let resistive = ota("VIN src 0 0 AC 1\nRS src inp 10k NOISY=0", "EN=0 IN=1p");
    let density = noise(&resistive, &[1e4])[0];
    let expected = 1e-12 * 10e3 * gain;
    assert_close("in", density, expected, 2e-3 * expected);
}

#[test]
fn gates_follow_their_truth_tables_at_their_levels_for_two_to_five_inputs() {
    // Every input combination on every gate drawn with two to five inputs,
    // the inputs it leaves off tied to ground; both levels on the inverter
    // and the buffer. Unloaded, the output sits at its level. XOR is high
    // when an odd number of inputs are, as ngspice's d_xor is, and XNOR is
    // its complement.
    type Truth = fn(&[bool]) -> bool;
    let gates: [(&str, Truth); 6] = [
        ("RSPICE_FN_AND", |inputs| inputs.iter().all(|&high| high)),
        ("RSPICE_FN_NAND", |inputs| !inputs.iter().all(|&high| high)),
        ("RSPICE_FN_OR", |inputs| inputs.iter().any(|&high| high)),
        ("RSPICE_FN_NOR", |inputs| !inputs.iter().any(|&high| high)),
        ("RSPICE_FN_XOR", |inputs| {
            inputs.iter().filter(|&&high| high).count() % 2 == 1
        }),
        ("RSPICE_FN_XNOR", |inputs| {
            inputs.iter().filter(|&&high| high).count() % 2 == 0
        }),
    ];
    let level = |high: bool| if high { 3.3 } else { 0.0 };
    let names = ["a", "b", "c", "d", "e"];
    for count in 2..=5 {
        for pattern in 0..1_u32 << count {
            let inputs = (0..count)
                .map(|bit| pattern & (1 << bit) != 0)
                .collect::<Vec<_>>();
            let mut deck = String::from("* gates\n");
            for (name, &high) in names.iter().zip(&inputs) {
                deck.push_str(&format!("V{name} {name} 0 {}\n", level(high)));
            }
            let pins = (0..5)
                .map(|pin| if pin < count { names[pin] } else { "0" })
                .collect::<Vec<_>>()
                .join(" ");
            for (index, (gate, _)) in gates.iter().enumerate() {
                deck.push_str(&format!("X{index} {pins} y{index} {gate} VHIGH=3.3\n"));
            }
            deck.push_str(
                "XI a yi RSPICE_FN_INV VHIGH=3.3\nXB a yb RSPICE_FN_BUF VHIGH=3.3\n.end\n",
            );
            let nodes = ["y0", "y1", "y2", "y3", "y4", "y5", "yi", "yb"];
            let outputs = op_voltages(&deck, &nodes);
            let expected = gates
                .iter()
                .map(|(_, truth)| truth(&inputs))
                .chain([!inputs[0], inputs[0]]);
            for ((node, output), high) in nodes.iter().zip(outputs).zip(expected) {
                assert_close(&format!("{node} for {inputs:?}"), output, level(high), 1e-9);
            }
        }
    }
}

#[test]
fn an_input_is_high_from_the_midpoint_of_the_levels() {
    // VHIGH=3.3, VLOW=0.3: the threshold is 1.8 V.
    let deck = |input: f64| {
        format!("* threshold\nVA a 0 {input}\nX1 a y RSPICE_FN_BUF VHIGH=3.3 VLOW=0.3\n.end\n")
    };
    assert_close("below", op_voltages(&deck(1.79), &["y"])[0], 0.3, 1e-9);
    assert_close("at", op_voltages(&deck(1.8), &["y"])[0], 3.3, 1e-9);
}

#[test]
fn a_logic_input_is_high_from_its_threshold_when_one_is_given() {
    // VTH=1.2 V with VHIGH=5: just below it reads low and at it high, on
    // every combinational part, a two-input gate's inputs tied together, and
    // on the tri-state buffer's data input while it is enabled.
    type Logic = fn(bool) -> bool;
    let parts: [(&str, &str, Logic); 9] = [
        ("RSPICE_FN_INV", "a", |high| !high),
        ("RSPICE_FN_BUF", "a", |high| high),
        ("RSPICE_FN_AND", "a a 0 0 0", |high| high),
        ("RSPICE_FN_NAND", "a a 0 0 0", |high| !high),
        ("RSPICE_FN_OR", "a a 0 0 0", |high| high),
        ("RSPICE_FN_NOR", "a a 0 0 0", |high| !high),
        ("RSPICE_FN_XOR", "a 0 0 0 0", |high| high),
        ("RSPICE_FN_XNOR", "a 0 0 0 0", |high| !high),
        ("RSPICE_FN_TRISTATE", "a en", |high| high),
    ];
    for (input, high) in [(1.19, false), (1.2, true)] {
        let mut deck = format!("* threshold\nVA a 0 {input}\nVE en 0 5\n");
        for (index, (part, pins, _)) in parts.iter().enumerate() {
            deck.push_str(&format!("X{index} {pins} y{index} {part} VTH=1.2\n"));
        }
        deck.push_str(".end\n");
        let nodes = (0..parts.len())
            .map(|index| format!("y{index}"))
            .collect::<Vec<_>>();
        let names = nodes.iter().map(String::as_str).collect::<Vec<_>>();
        for ((part, _, truth), output) in parts.iter().zip(op_voltages(&deck, &names)) {
            let expected = if truth(high) { 5.0 } else { 0.0 };
            // The tri-state buffer drives through its 50 Ohm beside 1 GOhm.
            let tolerance = 5.0 * 50.0 / 1e9 * 1.01;
            assert_close(&format!("{part} at {input} V"), output, expected, tolerance);
        }
    }
}

#[test]
fn open_drain_and_open_source_outputs_let_go_of_the_level_they_do_not_drive() {
    // A 1 kOhm pull-up to 5 V and a 1 kOhm pull-down: an output that lets go
    // leaves 1 GOhm to its level, and one that drives sits behind 50 Ohm.
    let divider = |level: f64, rout: f64, pull: f64, resistor: f64| {
        (level / rout + pull / resistor) / (1.0 / rout + 1.0 / resistor)
    };
    for (part, inverting) in [("RSPICE_FN_BUF", false), ("RSPICE_FN_INV", true)] {
        for input in [0.0, 5.0] {
            let drives_high = (input > 2.5) != inverting;
            let deck = format!(
                "* open outputs\nVA a 0 {input}\nVP p 0 5\n\
                 X1 a yd {part} OUTPUT=1\nRU yd p 1k\n\
                 X2 a ys {part} OUTPUT=2\nRD ys 0 1k\n.end\n"
            );
            let [drain, source] = op_voltages(&deck, &["yd", "ys"])[..] else {
                unreachable!()
            };
            let (drain_rout, source_rout) = if drives_high {
                (1e9, 50.0)
            } else {
                (50.0, 1e9)
            };
            let level = if drives_high { 5.0 } else { 0.0 };
            assert_close(
                &format!("{part} open drain at {input} V"),
                drain,
                divider(level, drain_rout, 5.0, 1e3),
                1e-9,
            );
            assert_close(
                &format!("{part} open source at {input} V"),
                source,
                divider(level, source_rout, 0.0, 1e3),
                1e-9,
            );
        }
    }
}

#[test]
fn tri_state_buffer_drives_while_enabled_at_either_enable_level_and_lets_go_otherwise() {
    // The output loaded by 1 kOhm to 2.5 V. Enabled it drives the input's
    // level behind 50 Ohm; disabled only 1 GOhm to ground is left.
    let enabled = |level: f64| (level / 50.0 + 2.5 / 1e3) / (1.0 / 50.0 + 1.0 / 1e3 + 1e-9);
    let disabled = (2.5 / 1e3) / (1.0 / 1e3 + 1e-9);
    for (enable_level, enable, active) in [
        (1, 5.0, true),
        (1, 0.0, false),
        (0, 0.0, true),
        (0, 5.0, false),
        // An active-low enable is read reflected about the threshold.
        (0, 2.49, true),
        (0, 2.51, false),
    ] {
        for input in [0.0, 5.0] {
            let deck = format!(
                "* tri-state\nVA a 0 {input}\nVE en 0 {enable}\nVL l 0 2.5\n\
                 X1 a en y RSPICE_FN_TRISTATE ENLEVEL={enable_level}\nRL y l 1k\n.end\n"
            );
            let expected = if active { enabled(input) } else { disabled };
            assert_close(
                &format!("ENLEVEL={enable_level}, EN at {enable} V, A at {input} V"),
                op_voltages(&deck, &["y"])[0],
                expected,
                1e-9,
            );
        }
    }
}

#[test]
fn a_tri_state_output_released_as_its_data_changes_just_goes_to_its_pull_up() {
    // Data and the enable switch at the same instant, each output pulled up
    // by 1 kOhm to 5 V. Driven high as its data falls, Y stays at 5 V; driven
    // low as its data rises, Z only rises. Both end where 1 GOhm to ground
    // leaves them. The bound is the solver's own: RELTOL 1e-3 of 5 V plus
    // VNTOL 1 uV.
    let deck = "* tri-state release
VE en 0 PULSE(5 0 1u 1n 1n 1u 4u)
VA a 0 PULSE(5 0 1u 1n 1n 1u 4u)
VB b 0 PULSE(0 5 1u 1n 1n 1u 4u)
VH h 0 5
X1 a en y RSPICE_FN_TRISTATE
RY y h 1k
X2 b en z RSPICE_FN_TRISTATE
RZ z h 1k
.end
";
    let tolerance = 1e-3 * 5.0 + 1e-6;
    let released = (5.0 / 1e3) / (1.0 / 1e3 + 1e-9);
    let tran = transient(deck, 1.5e-6, 1e-9);
    let y = waveform(&tran, "y");
    let least = y.iter().copied().fold(f64::MAX, f64::min);
    assert!(least > released - tolerance, "Y fell to {least} V");
    let z = waveform(&tran, "z");
    for (index, pair) in z.windows(2).enumerate() {
        assert!(
            pair[1] > pair[0] - tolerance,
            "Z fell from {} V to {} V at {} s",
            pair[0],
            pair[1],
            tran.time[index + 1]
        );
    }
    assert_close("Z released", z[z.len() - 1], released, tolerance);
    assert_close("Y released", y[y.len() - 1], released, tolerance);
}

#[test]
fn a_gate_output_moves_its_delay_after_the_input_and_slews_its_edge_times() {
    // A 0.1 ns input edge at 1 us crosses 2.5 V 0.05 ns in. A 5 ns pulse is
    // shorter than the 10 ns delay and never reaches the output. The edge
    // reaches the five-input XOR and XNOR through the first stage of their
    // chains, and they answer it with the buffer's delay.
    let deck = "* gate timing
VA a 0 PULSE(0 5 1u 0.1n 0.1n 1u 4u)
VG g 0 PULSE(0 5 1u 0.1n 0.1n 5n 4u)
VH h 0 5
X1 a y RSPICE_FN_BUF
X2 a yn RSPICE_FN_INV TFALL=20n
X3 g yg RSPICE_FN_BUF
X4 a h h h h yx RSPICE_FN_XOR
X5 a h h h h yxn RSPICE_FN_XNOR
.end
";
    let tran = transient(deck, 3e-6, 1e-9);
    let crossed = 1e-6 + 0.05e-9;
    let y = waveform(&tran, "y");
    let at = |level| rising_crossing(&tran.time, y, level);
    assert_close("buffer delay", at(2.5) - crossed, 10e-9 + 2.5e-9, 0.2e-9);
    assert_close("10-90% rise", at(4.5) - at(0.5), 0.8 * 5e-9, 0.2e-9);
    // Five inputs high is an odd number.
    let xor = rising_crossing(&tran.time, waveform(&tran, "yx"), 2.5);
    assert_close("XOR delay", xor - crossed, 10e-9 + 2.5e-9, 0.2e-9);
    let xnor = falling_crossing(&tran.time, waveform(&tran, "yxn"), 2.5);
    assert_close("XNOR delay", xnor - crossed, 10e-9 + 2.5e-9, 0.2e-9);
    let yn = waveform(&tran, "yn");
    let at = |level| falling_crossing(&tran.time, yn, level);
    assert_close("inverter delay", at(2.5) - crossed, 10e-9 + 10e-9, 0.2e-9);
    assert_close("90-10% fall", at(0.5) - at(4.5), 0.8 * 20e-9, 0.2e-9);
    let glitch = waveform(&tran, "yg")
        .iter()
        .copied()
        .fold(f64::MIN, f64::max);
    assert_close("suppressed pulse", glitch, 0.0, 1e-6);
}

#[test]
fn schmitt_triggers_switch_half_their_hysteresis_either_side_of_their_threshold() {
    // A 0.5 V/us ramp up and back down; the output moves TD plus half an
    // edge, 1.5 ns, after the input crosses.
    let deck = "* schmitt
VR r 0 PWL(0 0 10u 5 20u 0)
X1 r ys RSPICE_FN_SCHMITT_BUF TD=1n TRISE=1n TFALL=1n
X2 r yi RSPICE_FN_SCHMITT_INV TD=1n TRISE=1n TFALL=1n VT=2 HYST=1
.end
";
    let tran = transient(deck, 20e-6, 10e-9);
    let ramp = waveform(&tran, "r");
    let input_at = |time: f64| value_at(&tran.time, ramp, time - 1.5e-9);
    let ys = waveform(&tran, "ys");
    assert_close(
        "buffer up",
        input_at(rising_crossing(&tran.time, ys, 2.5)),
        2.75,
        1e-3,
    );
    assert_close(
        "buffer down",
        input_at(falling_crossing(&tran.time, ys, 2.5)),
        2.25,
        1e-3,
    );
    let yi = waveform(&tran, "yi");
    assert_close(
        "inverter up",
        input_at(falling_crossing(&tran.time, yi, 2.5)),
        2.5,
        1e-3,
    );
    assert_close(
        "inverter down",
        input_at(rising_crossing(&tran.time, yi, 2.5)),
        1.5,
        1e-3,
    );
}

/// A Schmitt inverter driven through 10 kOhm by a 2 V, 10 kHz sine about
/// 2.5 V, its output filtered by 10 kOhm and 1 nF and fed back to its input
/// through 100 kOhm: where it trips depends on where it tripped before.
const SCHMITT_SINE: &str = "* sine-driven Schmitt trigger with feedback
VS src 0 SIN(2.5 2 10k)
RS src in 10k
RF f in 100k
CIN in 0 100p
X1 in y RSPICE_FN_SCHMITT_INV
R1 y f 10k
C1 f 0 1n
.end
";

/// When `wave` falls and when it rises through `level` in the period from
/// `from`, after `from`, interpolated.
fn edges_in_period(time: &[f64], wave: &[f64], level: f64, from: f64, period: f64) -> (f64, f64) {
    let (mut falls, mut rises) = (None, None);
    for index in 1..time.len() {
        let (before, after) = (wave[index - 1] - level, wave[index] - level);
        if (before < 0.0) == (after < 0.0) {
            continue;
        }
        let at = time[index - 1] + before / (before - after) * (time[index] - time[index - 1]);
        if (from..from + period).contains(&at) {
            let edge = if after < before {
                &mut falls
            } else {
                &mut rises
            };
            edge.get_or_insert(at - from);
        }
    }
    (
        falls.expect("the output falls once a period"),
        rises.expect("the output rises once a period"),
    )
}

/// Event shooting carries the Schmitt trigger's state and its output edges
/// through the period, and its orbit is where fifty periods of transient
/// settle, to the transient's own error.
#[test]
fn schmitt_trigger_driven_by_a_sine_reaches_the_steady_state_of_a_long_transient() {
    let period = 1e-4;
    let analysis = Engine::default()
        .run_pss(
            &parse(SCHMITT_SINE),
            rspice_core::analysis::PssConfig::new(1e4).with_tstab(5.0 * period),
        )
        .unwrap_or_else(|error| panic!("PSS solves: {error}"));
    let result = &analysis.result;
    let y = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("y"))
        .expect("y solved");
    let orbit = edges_in_period(
        &result.time,
        &result.waveforms[y].values,
        2.5,
        result.time[0],
        period,
    );
    // Fifty periods of transient: the edges of its last period and of the
    // one before it.
    let settled = |step: f64| {
        let tran = transient(SCHMITT_SINE, 50.0 * period, step);
        let y = waveform(&tran, "y");
        let edges = |from: f64| edges_in_period(&tran.time, y, 2.5, from, period);
        (edges(49.0 * period), edges(48.0 * period))
    };
    let ((coarse, _), (fine, earlier)) = (settled(5e-7), settled(2.5e-7));
    // The transient's error at the finer step is at most the change halving
    // made, as it falls at least as fast as the step: halving again to
    // 1.25e-7 and 6.25e-8 shrank that change 3.1 and then 4.4 times, the
    // trapezoid's second order. What the last period still moved by is its
    // distance from the settled orbit.
    for (edge, orbit, coarse, fine, earlier) in [
        ("falls", orbit.0, coarse.0, fine.0, earlier.0),
        ("rises", orbit.1, coarse.1, fine.1, earlier.1),
    ] {
        let bound = (coarse - fine).abs() + (fine - earlier).abs();
        assert!(
            (orbit - fine).abs() <= bound,
            "the output {edge} {orbit:.9e} s into the PSS period and {fine:.9e} s into the \
             transient's ({coarse:.9e} s at twice the step): {:e} s apart, more than {bound:e} s",
            (orbit - fine).abs()
        );
    }
}

/// The mean of `wave` over the period from `from`, by the trapezoid between
/// its points and where the period cuts them.
fn mean_in_period(time: &[f64], wave: &[f64], from: f64, period: f64) -> f64 {
    let to = from + period;
    let at = |index: usize, t: f64| {
        wave[index - 1]
            + (wave[index] - wave[index - 1]) * (t - time[index - 1])
                / (time[index] - time[index - 1])
    };
    let mut area = 0.0;
    for index in 1..time.len() {
        let (lo, hi) = (time[index - 1].max(from), time[index].min(to));
        if hi > lo {
            area += 0.5 * (at(index, lo) + at(index, hi)) * (hi - lo);
        }
    }
    area / period
}

/// A buck under peak current control: a 100 kHz clock sets an SR flip-flop
/// that closes the switch, and a comparator on the sensed inductor current
/// resets it at 2 A.
const CURRENT_MODE_BUCK: &str = "* current-mode buck
VIN in 0 12
VCC vcc 0 5
VCLK clk 0 PULSE(0 5 0 1n 1n 100n 10u)
VCTL vc 0 1.0
S1 in s1 q 0 swmod
.model swmod sw vt=2.5 ron=10m roff=10meg
RSENSE s1 sw 10m
ECS cs 0 s1 sw 50
D1 0 sw dmod
.model dmod d is=1e-12 rs=5m
L1 sw out 47u
C1 out 0 22u
RL out 0 2
X1 cs vc vcc 0 rst RSPICE_FN_COMPARATOR
A1 clk rst 0 0 0 0 q 0 SRFLOP VHIGH=5 VLOW=0
.end
";

/// Event shooting carries the comparator and the flip-flop through the
/// buck's period, and the orbit's mean output is where a hundred periods of
/// transient settle, to the transient's own error.
#[test]
fn a_current_mode_buck_reaches_the_steady_state_of_a_long_transient() {
    let period = 1e-5;
    let analysis = Engine::default()
        .run_pss(
            &parse(CURRENT_MODE_BUCK),
            rspice_core::analysis::PssConfig::new(1e5).with_tstab(20.0 * period),
        )
        .unwrap_or_else(|error| panic!("PSS solves: {error}"));
    let result = &analysis.result;
    let out = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("out"))
        .expect("out solved");
    let orbit = mean_in_period(
        &result.time,
        &result.waveforms[out].values,
        result.time[0],
        period,
    );
    // A hundred periods of transient: the mean output over its last period
    // and over the one before it.
    let settled = |step: f64| {
        let tran = transient(CURRENT_MODE_BUCK, 100.0 * period, step);
        let out = waveform(&tran, "out");
        let mean = |from: f64| mean_in_period(&tran.time, out, from, period);
        (mean(99.0 * period), mean(98.0 * period))
    };
    let ((coarse, _), (fine, earlier)) = (settled(5e-8), settled(2.5e-8));
    // The transient's error at the finer step is at most the change halving
    // made, as it falls at least as fast as the step: halving on to 1.25e-8
    // and 6.25e-9 shrank that change 2.1 and then 4.9 times. The output
    // settles by e in 41 us, and after a hundred periods the last one still
    // moves by about 3e-11 V, which the bound takes as its distance from the
    // settled orbit.
    let bound = (coarse - fine).abs() + (fine - earlier).abs();
    assert!(
        (orbit - fine).abs() <= bound,
        "the mean output is {orbit:.9} V over the PSS period and {fine:.9} V over the \
         transient's ({coarse:.9} V at twice the step): {:e} V apart, more than {bound:e} V",
        (orbit - fine).abs()
    );
}

/// A charge-pump PLL locked to a 100 kHz reference: a phase detector pumps
/// 400 uA into 100 pF beside 3.9 kOhm and 8 nF, 250 kOhm bleeds the filter,
/// and its voltage tunes a modulator from 80 kHz at 0 V to 120 kHz at 1 V.
const MODULATOR_PLL: &str = "* charge-pump PLL with a modulator VCO
VREF ref 0 PULSE(0 1 0 10n 10n 4.99u 10u)
A1 ref vco 0 0 0 0 ctl 0 PHASEDET IOUT=400u
CP ctl 0 100p
RZ ctl z 3.9k
CZ z 0 8n
RL ctl 0 250k
A2 ctl 0 0 0 0 vco 0 0 MODULATOR mark=120k space=80k
RV vco 0 1k
.options reltol=1e-6
.end
";

/// How far the VCO's rising edge lags the reference's in the period from
/// `from`, both through 0.5 V, reduced to within half a period.
fn pll_lag(time: &[f64], reference: &[f64], vco: &[f64], from: f64, period: f64) -> f64 {
    let ref_rise = edges_in_period(time, reference, 0.5, from, period).1;
    let vco_rise = edges_in_period(time, vco, 0.5, from, period).1;
    let lag = (vco_rise - ref_rise).rem_euclid(period);
    if lag > period / 2.0 {
        lag - period
    } else {
        lag
    }
}

/// Event shooting locks the PLL: the modulator's phase is an angle the loop
/// pulls back, and the detector's pump stops where the oscillator crosses.
///
/// Locked, the modulator turns once a period. Its phase is the trapezoid of
/// its frequency over the orbit's points, so the trapezoid mean of the
/// control is 0.5 V but for the angle's closure over 2π·40 kHz·T: TOL of a
/// phase that runs under 4π. The pump's charge is what the bleed draws,
/// 250 kOhm beside the detector's 10 GOhm, so the pump runs T·mean·G/IOUT
/// but for the charge the two capacitors' closures leave, VNTOL each. The
/// orbit meets both. Sixty periods of transient settle on it to the change
/// halving their step made, their last period's motion, and the orbit's own
/// closure, which moves its lag by the capacitors' charge and the mean's
/// closure through the bleed.
#[test]
fn a_charge_pump_pll_with_a_modulator_locks_where_its_charge_balances() {
    let period = 1e-5;
    let config = rspice_core::analysis::PssConfig::new(1e5).with_tstab(40.0 * period);
    let (tolerance, abstol) = (config.tolerance, config.abstol);
    let analysis = Engine::default()
        .run_pss(&parse(MODULATOR_PLL), config)
        .unwrap_or_else(|error| panic!("PSS solves: {error}"));
    let result = &analysis.result;
    let node = |name: &str| {
        let index = result
            .node_names
            .iter()
            .position(|candidate| candidate.eq_ignore_ascii_case(name))
            .unwrap_or_else(|| panic!("{name} solved"));
        &result.waveforms[index].values
    };
    let t0 = result.time[0];
    let lag = pll_lag(&result.time, node("ref"), node("vco"), t0, period);
    let mean = mean_in_period(&result.time, node("ctl"), t0, period);
    let (iout, cp, cz, vntol) = (400e-6, 100e-12, 8e-9, 1e-6);
    let bleed = 1.0 / 250e3 + 1.0 / 1e10;
    let sweep = std::f64::consts::TAU * 40e3;
    let mean_closure = (tolerance * 2.0 * std::f64::consts::TAU).max(abstol) / (sweep * period);
    let charge_closure = (cp + cz) * vntol / iout;
    let balanced = period * mean * bleed / iout;
    eprintln!("pll: lag {lag:.9e} s against {balanced:.9e} s balanced, mean control {mean:.9} V");
    assert!(
        (mean - 0.5).abs() <= mean_closure,
        "the mean control is {mean:.9} V, not 0.5 V within {mean_closure:e} V"
    );
    assert!(
        (lag - balanced).abs() <= charge_closure,
        "the pump runs {lag:.9e} s, not the {balanced:.9e} s its charge balances, within \
         {charge_closure:e} s"
    );
    // Sixty periods of transient: the lag and mean of their last period and
    // of the one before it.
    let settled = |step: f64| {
        let tran = transient(MODULATOR_PLL, 60.0 * period, step);
        let (reference, vco, ctl) = (
            waveform(&tran, "ref"),
            waveform(&tran, "vco"),
            waveform(&tran, "ctl"),
        );
        let at = |k: f64| {
            (
                pll_lag(&tran.time, reference, vco, k * period, period),
                mean_in_period(&tran.time, ctl, k * period, period),
            )
        };
        (at(59.0), at(58.0))
    };
    let ((coarse, _), (fine, earlier)) = (settled(5e-9), settled(2.5e-9));
    let lag_closure = charge_closure + bleed * period * mean_closure / iout;
    for (quantity, orbit, coarse, fine, earlier, closure) in [
        ("lag", lag, coarse.0, fine.0, earlier.0, lag_closure),
        (
            "mean control",
            mean,
            coarse.1,
            fine.1,
            earlier.1,
            mean_closure,
        ),
    ] {
        let bound = (coarse - fine).abs() + (fine - earlier).abs() + closure;
        assert!(
            (orbit - fine).abs() <= bound,
            "the {quantity} is {orbit:.9e} over the PSS period and {fine:.9e} over the \
             transient's ({coarse:.9e} at twice the step): {:e} apart, more than {bound:e}",
            (orbit - fine).abs()
        );
    }
}

/// A 555 monostable a 10 kHz pulse train retriggers: each trigger starts an
/// output pulse that ends when 10 kOhm has charged 4.7 nF to the threshold.
const MONOSTABLE_555: &str = "* 555 monostable retriggered by a pulse train
VCC vcc 0 5
VTRIG trig 0 PULSE(5 0 0 10n 10n 1u 100u)
RA vcc thr 10k
CT thr 0 4.7n
X1 trig thr vcc out thr ctrl vcc 0 RSPICE_FN_555
CC ctrl 0 10n
RLOAD out 0 10k
.end
";

/// Event shooting carries the 555's comparators, latch and discharge
/// through the period, and the orbit's output pulse ends, and averages,
/// where five periods of transient settle, to the transient's own error.
#[test]
fn a_555_monostable_reaches_the_steady_state_of_a_long_transient() {
    let period = 1e-4;
    let analysis = Engine::default()
        .run_pss(
            &parse(MONOSTABLE_555),
            rspice_core::analysis::PssConfig::new(1e4).with_tstab(5.0 * period),
        )
        .unwrap_or_else(|error| panic!("PSS solves: {error}"));
    let result = &analysis.result;
    let out = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("out"))
        .expect("out solved");
    let (time, values) = (&result.time, &result.waveforms[out].values);
    let orbit = (
        edges_in_period(time, values, 2.5, time[0], period).0,
        mean_in_period(time, values, time[0], period),
    );
    // Five periods of transient: the pulse's end and the mean output over
    // its last period and over the one before it.
    let settled = |step: f64| {
        let tran = transient(MONOSTABLE_555, 5.0 * period, step);
        let out = waveform(&tran, "out");
        let read = |from: f64| {
            (
                edges_in_period(&tran.time, out, 2.5, from, period).0,
                mean_in_period(&tran.time, out, from, period),
            )
        };
        (read(4.0 * period), read(3.0 * period))
    };
    let ((coarse, _), (fine, earlier)) = (settled(1e-6), settled(5e-7));
    // The transient's error at the finer step is at most the change halving
    // made, as it falls at least as fast as the step: halving on to 2.5e-7
    // shrank the pulse end's change and the mean's 3.7 times, the
    // trapezoid's second order. What the last period still moved by is its
    // distance from the settled orbit.
    for (what, unit, orbit, coarse, fine, earlier) in [
        ("pulse ends", "s", orbit.0, coarse.0, fine.0, earlier.0),
        ("mean output is", "V", orbit.1, coarse.1, fine.1, earlier.1),
    ] {
        let bound = (coarse - fine).abs() + (fine - earlier).abs();
        assert!(
            (orbit - fine).abs() <= bound,
            "the {what} {orbit:.9e} {unit} in the PSS period and {fine:.9e} {unit} in the \
             transient's ({coarse:.9e} {unit} at twice the step): {:e} {unit} apart, more \
             than {bound:e} {unit}",
            (orbit - fine).abs()
        );
    }
}

/// An SR latch the clock sets every 10 us, which an RC behind it resets
/// through a Schmitt trigger: the RC charges toward 1 V until the trigger
/// trips at 0.55 V, and the trigger's edge, 20 ns later and half through its
/// 5 ns rise, resets the latch, so the RC falls until the next clock.
const LATCH_RC: &str = "* SR latch reset through an RC and a Schmitt trigger
VCLK clk 0 PULSE(0 1 0 1n 1n 100n 10u)
A1 clk rst 0 0 0 0 q 0 SRFLOP VHIGH=1 VLOW=0
R1 q c 10k
C1 c 0 1n
A2 c 0 0 0 0 0 rst 0 SCHMITT VT=0.5 VH=0.05 VHIGH=1 VLOW=0 TD=20n TRISE=5n
.end
";

/// Event shooting certifies the latch's orbit, and its least and greatest
/// RC voltages are the closed form's within the tolerance the orbit is
/// certified to: the run's relative tolerance of the value and its voltage
/// tolerance.
#[test]
fn a_latch_an_rc_resets_through_a_schmitt_trigger_meets_its_closed_form() {
    let analysis = Engine::default()
        .run_pss(
            &parse(LATCH_RC),
            rspice_core::analysis::PssConfig::new(1e5).with_tstab(5e-5),
        )
        .unwrap_or_else(|error| panic!("PSS solves: {error}"));
    let result = &analysis.result;
    let c = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("c"))
        .expect("c solved");
    let values = &result.waveforms[c].values;
    let least = values.iter().copied().fold(f64::INFINITY, f64::min);
    let greatest = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    // The latch sets halfway up the clock's 1 ns edge, and the RC, through
    // the latch's 1 Ohm output, charges as tau = 10.001 us from V0 until it
    // trips at 0.55 V; the latch resets d = 22.5 ns later, at the peak
    // 1 - 0.45 e^(-d/tau), and the RC falls as tau to the next set, V0.
    let (tau, period, set, delay): (f64, f64, f64, f64) = (10.001e-6, 1e-5, 0.5e-9, 22.5e-9);
    let peak = 1.0 - 0.45 * (-delay / tau).exp();
    let mut v0: f64 = 0.3;
    for _ in 0..200 {
        let reset = set + tau * ((1.0 - v0) / 0.45).ln() + delay;
        v0 = peak * (-(period + set - reset) / tau).exp();
    }
    let (reltol, vntol): (f64, f64) = (1e-3, 1e-6);
    for (what, orbit, expected) in [("least", least, v0), ("greatest", greatest, peak)] {
        let bound = reltol * expected.abs() + vntol;
        assert!(
            (orbit - expected).abs() <= bound,
            "the RC's {what} voltage is {orbit:.9} V on the orbit and {expected:.9} V in closed \
             form, more than {bound:e} V apart"
        );
    }
}

/// The least and greatest values node `name` takes on a PSS orbit.
fn orbit_range(analysis: &rspice_core::engine::PssAnalysisResult, name: &str) -> (f64, f64) {
    let result = &analysis.result;
    let node = result
        .node_names
        .iter()
        .position(|node| node.eq_ignore_ascii_case(name))
        .unwrap_or_else(|| panic!("{name} solved"));
    let values = &result.waveforms[node].values;
    values.iter().fold(
        (f64::INFINITY, f64::NEG_INFINITY),
        |(least, most), &value| (least.min(value), most.max(value)),
    )
}

/// `orbit`, a value event shooting certified, is `expected` within the
/// tolerance it is certified to: the run's relative tolerance of the value
/// and its voltage tolerance.
fn assert_certified(what: &str, orbit: f64, expected: f64) {
    let (reltol, vntol): (f64, f64) = (1e-3, 1e-6);
    let bound = reltol * expected.abs() + vntol;
    assert!(
        (orbit - expected).abs() <= bound,
        "{what} is {orbit:.9} V on the orbit and {expected:.9} V in closed form, more than \
         {bound:e} V apart"
    );
}

/// A phase detector whose B input rises 1 us after its A input, every 10 us,
/// pumping 100 uA into 10 kOhm and 1 nF for that microsecond.
const PHASE_DETECTOR_RC: &str = "* phase detector pumping an RC
VA a 0 PULSE(0 1 0 1n 1n 4u 10u)
VB b 0 PULSE(0 1 1u 1n 1n 4u 10u)
A1 a b 0 0 0 0 out 0 PHASEDET IOUT=100u
R1 out 0 10k
C1 out 0 1n
.end
";

/// Event shooting carries the phase detector's state through the period:
/// the RC's least and greatest voltages are the closed form's.
#[test]
fn a_phase_detector_pumping_an_rc_meets_its_closed_form() {
    let analysis = Engine::default()
        .run_pss(
            &parse(PHASE_DETECTOR_RC),
            rspice_core::analysis::PssConfig::new(1e5).with_tstab(5e-5),
        )
        .unwrap_or_else(|error| panic!("PSS solves: {error}"));
    let (least, greatest) = orbit_range(&analysis, "out");
    // Each input trips halfway up its 1 ns edge, so the pump runs for 1 us
    // a period into R1 beside the detector's 1e10 Ohm output; between
    // pulses the RC falls back to where the next pulse starts.
    let (period, width, current): (f64, f64, f64) = (1e-5, 1e-6, 100e-6);
    let resistance = 1.0 / (1.0 / 10e3 + 1.0 / 1e10);
    let tau = resistance * 1e-9;
    let (on, off) = ((-width / tau).exp(), (-(period - width) / tau).exp());
    let pumped = current * resistance;
    // v1 = I·R + (v0 − I·R)·on, v0 = v1·off.
    let start = pumped * (1.0 - on) * off / (1.0 - on * off);
    let end = start / off;
    assert_certified("the RC's least voltage", least, start);
    assert_certified("the RC's greatest voltage", greatest, end);
}

/// A sample-and-hold whose clock samples a 10 kHz sine twice a period, an
/// eighth and five eighths of the way through it, holding each through its
/// 1 kOhm output on 10 nF.
const SAMPLE_HOLD_RC: &str = "* sample-and-hold sampling a sine twice a period
VS in 0 SIN(0 1 10k)
VCLK clk 0 PULSE(0 1 12.5u 1n 1n 10u 50u)
A1 in 0 clk 0 0 0 out 0 SAMPLEHOLD
C1 out 0 10n
.end
";

/// Event shooting carries the held value through the period: the held
/// samples, and the output's least and greatest voltages, are the closed
/// form's.
#[test]
fn a_sample_and_hold_sampling_a_sine_meets_its_closed_form() {
    let analysis = Engine::default()
        .run_pss(
            &parse(SAMPLE_HOLD_RC),
            rspice_core::analysis::PssConfig::new(1e4).with_tstab(5e-4),
        )
        .unwrap_or_else(|error| panic!("PSS solves: {error}"));
    let (least, greatest) = orbit_range(&analysis, "out");
    // The clock trips halfway up its 1 ns edge, 12.5 us and 62.5 us into
    // each 100 us period, and the output relaxes toward each sample as
    // tau = 1 kOhm x 10 nF for half a period.
    let (frequency, period, tau): (f64, f64, f64) = (1e4, 1e-4, 1e-5);
    let first = 12.5e-6 + 0.5e-9;
    let samples =
        [first, first + period / 2.0].map(|time| (std::f64::consts::TAU * frequency * time).sin());
    let decay = (-(period / 2.0) / tau).exp();
    // o1 = h0 + (o0 − h0)·d at the second sample, o0 = h1 + (o1 − h1)·d at
    // the next first one.
    let at_first =
        (samples[1] * (1.0 - decay) + samples[0] * (1.0 - decay) * decay) / (1.0 - decay * decay);
    let at_second = samples[0] + (at_first - samples[0]) * decay;
    assert_certified(
        "the output's greatest voltage",
        greatest,
        at_second.max(at_first),
    );
    assert_certified("the output's least voltage", least, at_second.min(at_first));
}

/// The times `wave` rises through `level`, interpolated.
fn rising_crossings(time: &[f64], wave: &[f64], level: f64) -> Vec<f64> {
    wave.windows(2)
        .enumerate()
        .filter(|(_, pair)| pair[0] < level && pair[1] >= level)
        .map(|(index, pair)| {
            let fraction = (level - pair[0]) / (pair[1] - pair[0]);
            time[index] + fraction * (time[index + 1] - time[index])
        })
        .collect()
}

/// The values the 555's Process preset fills in for a CMOS part; the
/// subcircuit's own defaults are the bipolar part.
const CMOS_555: &str = "DROP=0 ROUT=50 ISRC=10m ISNK=100m TEDGE=20n IQ=100u RDIV=100k";

#[test]
fn timer_555_astable_runs_at_its_textbook_frequency_and_duty_cycle_in_both_processes() {
    // RA=1k, RB=10k, C=10n: f = 1.44/((RA+2RB)C) = 6857 Hz, high for
    // (RA+RB)/(RA+2RB) = 52.4% of each period. The discharge transistor's
    // saturation stretches the low time by about 2%.
    for (tech, params) in [("Bipolar", ""), ("CMOS", CMOS_555)] {
        let deck = format!(
            "* 555 astable
VCC vcc 0 5
RA vcc dis 1k
RB dis thr 10k
C1 thr 0 10n
X1 thr thr vcc out dis ctl vcc 0 RSPICE_FN_555 {params}
CC ctl 0 10n
RL out 0 10k
.end
"
        );
        let tran = transient(&deck, 1.5e-3, 10e-9);
        let out = waveform(&tran, "out");
        let rises = rising_crossings(&tran.time, out, 1.5);
        assert!(rises.len() >= 8, "{tech}: {} cycles", rises.len());
        let first = rises[2];
        let last = rises[rises.len() - 1];
        let period = (last - first) / (rises.len() - 3) as f64;
        let frequency = 1.0 / period;
        let analytic = 1.44 / ((1e3 + 2.0 * 10e3) * 10e-9);
        assert!(
            (frequency / analytic - 1.0).abs() < 0.03,
            "{tech}: {frequency} Hz vs {analytic} Hz"
        );
        let settled = tran.time.iter().position(|&t| t >= first).unwrap();
        let fall = falling_crossing(&tran.time[settled..], &out[settled..], 1.5);
        let duty = (fall - first) / period;
        assert!((duty - 11.0 / 21.0).abs() < 0.015, "{tech}: duty {duty}");
        // The capacitor swings between a third and two thirds of VCC.
        let cap = &waveform(&tran, "thr")[settled..];
        let top = cap.iter().copied().fold(f64::MIN, f64::max);
        let bottom = cap.iter().copied().fold(f64::MAX, f64::min);
        assert_close("upper threshold", top, 5.0 * 2.0 / 3.0, 5e-3);
        assert_close("lower threshold", bottom, 5.0 / 3.0, 5e-3);
    }
}

#[test]
fn timer_555_runs_with_its_gnd_on_any_net_in_both_processes() {
    // One astable with GND on a 1 V source and VCC at 6 V, beside the same
    // astable on ground with VCC at 5 V, in one run: every node of the first
    // sits 1 V above the second's. The bound is the solver's own: RELTOL 1e-3
    // of the level plus VNTOL 1 uV.
    for (tech, params) in [("Bipolar", ""), ("CMOS", CMOS_555)] {
        let deck = format!(
            "* 555 off ground
VG g 0 1
VCA vcca 0 6
RAA vcca disa 1k
RBA disa thra 10k
CA thra g 1n
XA thra thra vcca outa disa ctla vcca g RSPICE_FN_555 {params}
CCA ctla g 1n
RLA outa g 10k
VCB vccb 0 5
RAB vccb disb 1k
RBB disb thrb 10k
CB thrb 0 1n
XB thrb thrb vccb outb disb ctlb vccb 0 RSPICE_FN_555 {params}
CCB ctlb 0 1n
RLB outb 0 10k
.end
"
        );
        let tran = transient(&deck, 0.2e-3, 10e-9);
        let rises = rising_crossings(&tran.time, waveform(&tran, "outb"), 1.5);
        assert!(rises.len() >= 10, "{tech}: {} cycles", rises.len());
        for node in ["out", "dis", "thr", "ctl"] {
            let raised = waveform(&tran, &format!("{node}a"));
            let grounded = waveform(&tran, &format!("{node}b"));
            for (step, (raised, grounded)) in raised.iter().zip(grounded).enumerate() {
                let shifted = raised - 1.0;
                assert!(
                    (shifted - grounded).abs() <= 1e-3 * shifted.abs().max(grounded.abs()) + 1e-6,
                    "{tech} {node}: {shifted} V above 1 V against {grounded} V at {} s",
                    tran.time[step]
                );
            }
        }
    }
}

/// The mean time between the rises of `node` through `level`, the first one
/// left out.
fn mean_period(deck: &str, stop: f64, step: f64, node: &str, level: f64) -> f64 {
    let tran = transient(deck, stop, step);
    let rises = rising_crossings(&tran.time, waveform(&tran, node), level);
    assert!(rises.len() >= 4, "{node} rose at {rises:?} only\n{deck}");
    (rises[rises.len() - 1] - rises[1]) / (rises.len() - 2) as f64
}

#[test]
fn a_comparator_that_charges_its_own_input_oscillates_from_the_start() {
    // The output divides the supply to a third and two thirds of itself, so
    // the capacitor takes R4*C1*ln(2) each way. The output's 50 Ohm, and the
    // delay and half an edge at each end, add less than a hundredth.
    let deck = "* comparator oscillator\nVP p 0 5\nX1 a b p 0 o RSPICE_FN_COMPARATOR\n\
                R1 p a 10k\nR2 a 0 10k\nR3 o a 10k\nR4 o b 10k\nC1 b 0 10n\n.end\n";
    let expected = 2.0 * 1e-4 * 2.0_f64.ln();
    let period = mean_period(deck, 1e-3, 1e-6, "b", 2.5);
    assert_close("period", period, expected, 0.01 * expected);
}

#[test]
fn logic_that_drives_its_own_input_runs_with_edges_of_no_time() {
    let timer = |edge: &str| {
        let deck = format!(
            "* 555 astable\nV1 v 0 5\nRA v d 1k\nRB d t 10k\nC1 t 0 10n\n\
             X1 t t v o d c v 0 RSPICE_FN_555 TEDGE={edge}\nC2 c 0 10n\nRL o 0 1k\n.end\n"
        );
        mean_period(&deck, 1e-3, 1e-6, "o", 1.5)
    };
    // An edge of 100 ns turns the discharge on and off that much later, at
    // most.
    assert_close("555", timer("0"), timer("100n"), 2e-7);

    // The capacitor swings between 2.25 V and 2.75 V about half the supply.
    let deck = "* Schmitt oscillator\nX1 a o RSPICE_FN_SCHMITT_INV TD=0 TRISE=0 TFALL=0\n\
                R1 o a 10k\nC1 a 0 1n\n.end\n";
    let expected = 2.0 * 1e-5 * (2.75_f64 / 2.25).ln();
    let period = mean_period(deck, 5e-5, 1e-8, "a", 2.5);
    assert_close("Schmitt", period, expected, 0.01 * expected);
}

#[test]
fn timing_parts_run_with_resistances_of_zero() {
    let timer = |ohms: &str| {
        let deck = format!(
            "* 555 astable\nV1 v 0 12\nRA v d 1k\nRB d t 10k\nC1 t 0 10n\n\
             X1 t t v o d c v 0 RSPICE_FN_555 RDIS={ohms} TEDGE=1n\nC2 c 0 10n\nRL o 0 1k\n.end\n"
        );
        mean_period(&deck, 1e-3, 1e-6, "o", 6.0)
    };
    // The 12 mA through RA leave 0.12 mV across 10 mOhm, which stretch the
    // discharge from 8 V to 4 V by RB*C1*(0.12 mV/4 V - 0.12 mV/8 V) = 1.5 ns.
    // The pin lets go within the edge of 1 ns, the later the less it resists.
    assert_close("555", timer("0"), timer("10m"), 2.5e-9);

    let deck = "* ideal outputs\nV1 c 0 0\nX1 c s q t RSPICE_FN_VCO ROUT=0\nX2 q 0 d \
                RSPICE_FN_COUNTER VHIGH=1 VTH=0 ROUT=0\nX3 q d p RSPICE_FN_PHASEDET ROUT=0\n\
                R1 s 0 1k\nR2 q 0 1k\nR3 t 0 1k\nR4 d 0 1k\n.end\n";
    let tran = transient(deck, 4e-3, 1e-5);
    // Each stands at its level but for 1 mOhm beside its load.
    for (node, high) in [("s", 1.0), ("q", 1.0), ("t", 1.0), ("d", 1.0)] {
        let top = waveform(&tran, node)
            .iter()
            .copied()
            .fold(f64::MIN, f64::max);
        assert!((0.99..=high + 1e-6).contains(&top), "{node} reaches {top}");
    }
}

#[test]
fn sample_and_hold_has_a_transfer_function_while_it_holds() {
    let deck = "* held\nV1 in 0 1\nV2 s 0 0\nX1 in s o RSPICE_FN_SAMPLEHOLD\nR1 o 0 1k\n.end\n";
    let result = Engine::default()
        .run_transfer_function_with_abort(&parse(deck), "o", None, false, "V1", &NoAbort)
        .unwrap_or_else(|error| panic!("a transfer function: {error}"));
    assert_close("gain", result.gain, 0.0, 1e-9);
}

#[test]
fn timer_555_monostable_pulse_is_one_point_one_rc_in_both_processes() {
    // R=10k, C=10n: a 1 us trigger at 20 us starts a 110 us pulse.
    for (tech, params) in [("Bipolar", ""), ("CMOS", CMOS_555)] {
        let deck = format!(
            "* 555 monostable
VCC vcc 0 5
VTR trig 0 PULSE(5 0 20u 10n 10n 1u 1)
R1 vcc cap 10k
C1 cap 0 10n
X1 trig cap vcc out cap ctl vcc 0 RSPICE_FN_555 {params}
CC ctl 0 10n
RL out 0 10k
.end
"
        );
        let tran = transient(&deck, 200e-6, 10e-9);
        let out = waveform(&tran, "out");
        let start = tran.time.iter().position(|&t| t >= 10e-6).unwrap();
        let rise = rising_crossing(&tran.time[start..], &out[start..], 1.5);
        let fall = falling_crossing(&tran.time[start..], &out[start..], 1.5);
        assert!((rise - 20e-6).abs() < 0.2e-6, "{tech}: triggered at {rise}");
        let width = fall - rise;
        assert!(
            (width / 110e-6 - 1.0).abs() < 0.01,
            "{tech}: pulse {width} s"
        );
    }
}

#[test]
fn timer_555_reset_holds_the_output_low() {
    let deck = "* 555 reset
VCC vcc 0 5
VRS rst 0 0.3
RA vcc dis 1k
RB dis thr 10k
C1 thr 0 10n
X1 thr thr rst out dis ctl vcc 0 RSPICE_FN_555
RL out 0 10k
.end
";
    // The latch keeps its power-on state through the operating point and
    // takes the reset at the first step.
    let tran = transient(deck, 200e-6, 10e-9);
    let start = tran.time.iter().position(|&t| t >= 1e-6).unwrap();
    let high = waveform(&tran, "out")[start..]
        .iter()
        .copied()
        .fold(f64::MIN, f64::max);
    assert!(high < 0.1, "output reached {high} under reset");
}

#[test]
fn phase_detector_pumps_its_current_for_the_lead_between_the_edges() {
    // A leads B by 0.2 us every 1 us: each cycle sources 100 uA for 0.2 us
    // into 1 nF, 20 mV; within the first lead the ramp is 0.1 V/us.
    let deck = "* phase detector
VA a 0 PULSE(0 5 1u 1n 1n 0.5u 1u)
VB b 0 PULSE(0 5 1.2u 1n 1n 0.5u 1u)
X1 a b pd RSPICE_FN_PHASEDET
CP pd 0 1n
X2 b a pdn RSPICE_FN_PHASEDET VLOW=-5
CN pdn 0 1n
.end
";
    let tran = transient(deck, 4.9e-6, 1e-9);
    let pd = waveform(&tran, "pd");
    assert_close(
        "first lead",
        value_at(&tran.time, pd, 1.15e-6),
        0.1495e-1,
        0.05e-3,
    );
    assert_close(
        "four cycles",
        value_at(&tran.time, pd, 4.9e-6),
        0.08,
        0.2e-3,
    );
    // B leading pumps the other way.
    let pdn = waveform(&tran, "pdn");
    assert_close("lagging", value_at(&tran.time, pdn, 4.9e-6), -0.08, 0.2e-3);
}

#[test]
fn counter_divides_its_clock_by_n_with_its_duty_cycle() {
    // A 1 MHz clock; each output rises once per N edges and stays high for
    // round(DUTY*N) of them.
    let deck = "* counter
VC clk 0 PULSE(0 5 1u 1n 1n 0.5u 1u)
VR rst 0 0
X2 clk rst q2 RSPICE_FN_COUNTER
X3 clk rst q3 RSPICE_FN_COUNTER N=3
X4 clk rst q4 RSPICE_FN_COUNTER N=4 DUTY=0.25
.end
";
    let tran = transient(deck, 14e-6, 1e-9);
    for (node, n, high_counts) in [("q2", 2.0, 1.0), ("q3", 3.0, 2.0), ("q4", 4.0, 1.0)] {
        let out = waveform(&tran, node);
        let rises = rising_crossings(&tran.time, out, 2.5);
        let period = rises[2] - rises[1];
        assert_close(node, period, n * 1e-6, 1e-9);
        let start = tran.time.iter().position(|&t| t >= rises[1]).unwrap();
        let fall = falling_crossing(&tran.time[start..], &out[start..], 2.5);
        assert_close(node, fall - rises[1], high_counts * 1e-6, 1e-9);
    }
}

/// Each instance's output at each time, settled to its level: high or low
/// at 5 V or 0 V within the stage's exponential tail.
fn assert_states(tran: &TransientResult, cases: &[(&str, &[(f64, bool)])]) {
    for (node, states) in cases {
        let wave = waveform(tran, node);
        for &(at, high) in *states {
            let expected = if high { 5.0 } else { 0.0 };
            assert_close(
                &format!("{node} at {at:e} s"),
                value_at(&tran.time, wave, at),
                expected,
                1e-6,
            );
        }
    }
}

#[test]
fn d_flip_flop_takes_d_on_the_rising_clock_and_presets_and_clears_at_either_level() {
    // Rising clock edges at 1, 2, 3, 4 and 5 us; D is high for the edges at
    // 2 and 3 us. X1 and X2 only clock, with preset and clear held inactive
    // at either level. X3 and X4 are cleared from 2.2 to 2.4 us and preset
    // from 4.2 to 4.4 us, active high and active low. Each change lands
    // 10 ns after its cause and slews 5 ns, so every sample is at least
    // 85 ns past one.
    let deck = "* d flip-flop
VC clk 0 PULSE(0 5 1u 1n 1n 0.5u 1u)
VD d 0 PWL(0 0 1.7u 0 1.701u 5 3.7u 5 3.701u 0)
VLO lo 0 0
VHI hi 0 5
VCH clrh 0 PULSE(0 5 2.2u 1n 1n 0.2u 10u)
VPH preh 0 PULSE(0 5 4.2u 1n 1n 0.2u 10u)
VCL clrl 0 PULSE(5 0 2.2u 1n 1n 0.2u 10u)
VPL prel 0 PULSE(5 0 4.2u 1n 1n 0.2u 10u)
X1 d clk lo lo q1 qb1 RSPICE_FN_DFF
X2 d clk hi hi q2 qb2 RSPICE_FN_DFF PCLEVEL=0
X3 d clk preh clrh q3 qb3 RSPICE_FN_DFF
X4 d clk prel clrl q4 qb4 RSPICE_FN_DFF PCLEVEL=0
.end
";
    let tran = transient(deck, 6e-6, 1e-9);
    let clocked: &[(f64, bool)] = &[
        (0.5e-6, false),
        (1.5e-6, false),
        (2.5e-6, true),
        (3.5e-6, true),
        (4.5e-6, false),
        (5.5e-6, false),
    ];
    let asynchronous: &[(f64, bool)] = &[
        (1.5e-6, false),
        (2.1e-6, true),
        (2.3e-6, false),
        (2.6e-6, false),
        (3.5e-6, true),
        (4.1e-6, false),
        (4.3e-6, true),
        (4.6e-6, true),
        (5.5e-6, false),
    ];
    let complement = |states: &[(f64, bool)]| {
        states
            .iter()
            .map(|&(at, high)| (at, !high))
            .collect::<Vec<_>>()
    };
    let (clocked_b, asynchronous_b) = (complement(clocked), complement(asynchronous));
    assert_states(
        &tran,
        &[
            ("q1", clocked),
            ("q2", clocked),
            ("qb1", &clocked_b),
            ("qb2", &clocked_b),
            ("q3", asynchronous),
            ("q4", asynchronous),
            ("qb3", &asynchronous_b),
            ("qb4", &asynchronous_b),
        ],
    );
}

#[test]
fn d_flip_flop_preset_and_clear_together_drive_both_outputs_high_and_the_last_released_decides() {
    // As a 74HC74's (active low) and a CD4013's (active high) outputs do.
    // The clock's edge at 2 us takes Q high, and the next is at 3 us. X1 and
    // X2 have preset and clear active together from 2.2 to 2.4 us, active
    // high and active low, and released at the same instant they leave Q
    // low. X3 is cleared from 2.2 to 2.4 us and preset from 2.3 to 2.5 us,
    // so clear is released first and leaves Q high; X4 is preset first and
    // cleared second, and is left low. Each change lands 10 ns after its
    // cause and slews 5 ns, and every sample is at least 49 ns past a cause.
    let deck = "* d flip-flop, preset and clear together
VC clk 0 PULSE(0 5 1u 1n 1n 0.5u 1u)
VD d 0 PWL(0 0 1.7u 0 1.701u 5 3.7u 5 3.701u 0)
VFH first 0 PULSE(0 5 2.2u 1n 1n 0.2u 10u)
VSH second 0 PULSE(0 5 2.3u 1n 1n 0.2u 10u)
VFL firstl 0 PULSE(5 0 2.2u 1n 1n 0.2u 10u)
X1 d clk first first q1 qb1 RSPICE_FN_DFF
X2 d clk firstl firstl q2 qb2 RSPICE_FN_DFF PCLEVEL=0
X3 d clk second first q3 qb3 RSPICE_FN_DFF
X4 d clk first second q4 qb4 RSPICE_FN_DFF
.end
";
    let tran = transient(deck, 3e-6, 1e-9);
    let together: &[(f64, bool)] = &[(2.1e-6, true), (2.3e-6, true), (2.6e-6, false)];
    let together_b: &[(f64, bool)] = &[(2.1e-6, false), (2.3e-6, true), (2.6e-6, true)];
    let at = [2.1e-6, 2.25e-6, 2.35e-6, 2.45e-6, 2.6e-6];
    let states = |levels: [bool; 5]| at.into_iter().zip(levels).collect::<Vec<_>>();
    assert_states(
        &tran,
        &[
            ("q1", together),
            ("qb1", together_b),
            ("q2", together),
            ("qb2", together_b),
            ("q3", &states([true, false, true, true, true])),
            ("qb3", &states([false, true, true, false, false])),
            ("q4", &states([true, true, true, false, false])),
            ("qb4", &states([false, false, true, true, true])),
        ],
    );
}

#[test]
fn d_flip_flop_and_latch_start_in_their_initial_state_and_read_their_threshold() {
    // IC=1 starts Q high through the operating point and the first clock
    // edge, with D low, takes it low. With VTH=1.2 a clock and D or S that
    // only reach 1.3 V are read high; at the default 2.5 V threshold the
    // same signals are never read. A latch holds its initial state through
    // the operating point and takes its inputs from the first step.
    let deck = "* initial state and threshold
VC clk 0 PULSE(0 1.3 1u 1n 1n 0.5u 1u)
VD d 0 1.3
VZ z 0 0
X1 z clk z z q1 qb1 RSPICE_FN_DFF IC=1 VTH=1.2
X2 d clk z z q2 qb2 RSPICE_FN_DFF VTH=1.2
X3 d clk z z q3 qb3 RSPICE_FN_DFF
X4 z z q4 qb4 RSPICE_FN_SRLATCH IC=1
X5 d z q5 qb5 RSPICE_FN_SRLATCH VTH=1.2
X6 d z q6 qb6 RSPICE_FN_SRLATCH
.end
";
    let tran = transient(deck, 2e-6, 1e-9);
    assert_states(
        &tran,
        &[
            ("q1", &[(0.5e-6, true), (1.5e-6, false)]),
            ("q2", &[(0.5e-6, false), (1.5e-6, true)]),
            ("q3", &[(0.5e-6, false), (1.5e-6, false)]),
            ("q4", &[(0.5e-6, true), (1.5e-6, true)]),
            ("q5", &[(0.5e-6, true)]),
            ("q6", &[(0.5e-6, false)]),
        ],
    );
}

#[test]
fn sr_latch_sets_resets_holds_and_resets_with_both_inputs_high() {
    // S alone sets Q, R alone resets it, neither holds it, and with both
    // high R wins, from either state. S is high from 1 to 1.2 us, 3 to 3.2,
    // 4 to 4.2 and 5 to 5.4 us; R from 2 to 2.2, 3 to 3.2 and 5.2 to 5.3 us.
    let deck = "* sr latch
VS s 0 PWL(0 0 1u 0 1.001u 5 1.2u 5 1.201u 0 3u 0 3.001u 5 3.2u 5 3.201u 0
+ 4u 0 4.001u 5 4.2u 5 4.201u 0 5u 0 5.001u 5 5.4u 5 5.401u 0)
VR r 0 PWL(0 0 2u 0 2.001u 5 2.2u 5 2.201u 0 3u 0 3.001u 5 3.2u 5 3.201u 0
+ 5.2u 0 5.201u 5 5.3u 5 5.301u 0)
X1 s r q qb RSPICE_FN_SRLATCH
.end
";
    let tran = transient(deck, 6e-6, 1e-9);
    let states: &[(f64, bool)] = &[
        (0.5e-6, false),
        (1.1e-6, true),
        (1.5e-6, true),
        (2.1e-6, false),
        (2.5e-6, false),
        (3.1e-6, false),
        (3.5e-6, false),
        (4.1e-6, true),
        (4.5e-6, true),
        (5.1e-6, true),
        (5.25e-6, false),
        (5.37e-6, true),
        (5.6e-6, true),
    ];
    let complement = states
        .iter()
        .map(|&(at, high)| (at, !high))
        .collect::<Vec<_>>();
    assert_states(&tran, &[("q", states), ("qb", &complement)]);
}

/// A logic family a flip-flop or one-shot transient runs in: the card
/// parameters that set it and the levels, threshold, timing and pulse width
/// they give.
#[derive(Clone, Copy)]
struct Family {
    name: &'static str,
    card: &'static str,
    vhigh: f64,
    vlow: f64,
    vth: f64,
    td: f64,
    trise: f64,
    tfall: f64,
    /// Whether preset and clear act while high.
    active_high: bool,
    /// The one-shot's pulse width, and the card that sets it.
    pw: f64,
    pw_card: &'static str,
}

/// The two families each flip-flop and one-shot transient runs in, as the
/// 555's run in both its processes: the parts' own defaults, and a 3.3 V
/// family with its low level off ground, its threshold off the midpoint,
/// faster and unequal edges, active-low preset and clear and a shorter pulse.
const FAMILIES: [Family; 2] = [
    Family {
        name: "defaults",
        card: "",
        vhigh: 5.0,
        vlow: 0.0,
        vth: 2.5,
        td: 10e-9,
        trise: 5e-9,
        tfall: 5e-9,
        active_high: true,
        pw: 1e-6,
        pw_card: "",
    },
    Family {
        name: "3.3 V",
        card: "VHIGH=3.3 VLOW=0.1 VTH=1.2 TD=4n TRISE=2n TFALL=3n",
        vhigh: 3.3,
        vlow: 0.1,
        vth: 1.2,
        td: 4e-9,
        trise: 2e-9,
        tfall: 3e-9,
        active_high: false,
        pw: 0.7e-6,
        pw_card: "PW=0.7u",
    },
];

impl Family {
    fn level(&self, high: bool) -> f64 {
        if high { self.vhigh } else { self.vlow }
    }

    /// The level of a preset or clear pin that is active or not.
    fn pin(&self, active: bool) -> f64 {
        self.level(active == self.active_high)
    }

    /// The card setting the active level of a part's preset and clear, or
    /// its clear, named `name`.
    fn level_card(&self, name: &str) -> String {
        format!("{} {name}={}", self.card, u8::from(self.active_high))
    }

    /// [`Family::level_card`] with no delay and no edges.
    fn untimed_card(&self, name: &str) -> String {
        let timed = ["TD=", "TRISE=", "TFALL="];
        let card = self.level_card(name);
        let kept = card
            .split_whitespace()
            .filter(|word| !timed.iter().any(|setting| word.starts_with(setting)));
        format!(
            "{} TD=0 TRISE=0 TFALL=0",
            kept.collect::<Vec<_>>().join(" ")
        )
    }

    /// Half way between the output levels, where an edge is timed.
    fn middle(&self) -> f64 {
        0.5 * (self.vhigh + self.vlow)
    }

    /// When a source rising from the low level to the high one over `ramp`
    /// from `start` reaches the threshold.
    fn rising_to_threshold(&self, start: f64, ramp: f64) -> f64 {
        start + ramp * (self.vth - self.vlow) / (self.vhigh - self.vlow)
    }

    /// When a source falling from the high level to the low one over `ramp`
    /// from `start` reaches the threshold.
    fn falling_to_threshold(&self, start: f64, ramp: f64) -> f64 {
        start + ramp * (self.vhigh - self.vth) / (self.vhigh - self.vlow)
    }

    /// When a preset or clear source turning active over `ramp` from `start`
    /// reaches the threshold: an active-low pin is read reflected about it.
    fn active_from(&self, start: f64, ramp: f64) -> f64 {
        if self.active_high {
            self.rising_to_threshold(start, ramp)
        } else {
            self.falling_to_threshold(start, ramp)
        }
    }

    /// A PWL source at the level `first` names from time zero, stepping to
    /// each later level over 1 ns from its time.
    fn steps(&self, first: bool, changes: &[(f64, bool)]) -> String {
        let mut text = format!("PWL(0 {}", self.level(first));
        let mut level = first;
        for &(at, high) in changes {
            text.push_str(&format!(
                " {at:e} {} {:e} {}",
                self.level(level),
                at + 1e-9,
                self.level(high)
            ));
            level = high;
        }
        text.push(')');
        text
    }
}

/// `node` at each time, settled to the voltage `level` gives its state:
/// within the solver's 1 uV of it once the edge's exponential tail is gone.
fn assert_levels(
    tran: &TransientResult,
    family: &Family,
    node: &str,
    states: &[(f64, bool)],
    level: impl Fn(bool) -> f64,
) {
    let wave = waveform(tran, node);
    for &(at, high) in states {
        assert_close(
            &format!("{}: {node} at {at:e} s", family.name),
            value_at(&tran.time, wave, at),
            level(high),
            1e-6,
        );
    }
}

fn complement(states: &[(f64, bool)]) -> Vec<(f64, bool)> {
    states.iter().map(|&(at, high)| (at, !high)).collect()
}

/// The JK flip-flop's next state: J and K both high toggle Q, J alone sets
/// it, K alone resets it, and both low hold it.
fn jk_next(j: bool, k: bool, q: bool) -> bool {
    match (j, k) {
        (false, false) => q,
        (true, false) => true,
        (false, true) => false,
        (true, true) => !q,
    }
}

/// Rising clock edges at 1, 2, ... us, the inputs changing a quarter of a
/// period before each edge from the first's: the levels each instance in
/// `starts` holds half a period after each edge, by `next`, and before the
/// first.
fn clocked_states<T: Copy>(
    inputs: &[T],
    starts: &[bool],
    next: impl Fn(T, bool) -> bool,
) -> Vec<Vec<(f64, bool)>> {
    starts
        .iter()
        .map(|&start| {
            let mut q = start;
            let mut states = vec![(0.5e-6, q)];
            for (edge, &input) in inputs.iter().enumerate() {
                q = next(input, q);
                states.push((edge as f64 * 1e-6 + 1.5e-6, q));
            }
            states
        })
        .collect()
}

/// The changes of one input over [`clocked_states`]' edges.
fn clocked_changes<T: Copy>(inputs: &[T], pick: impl Fn(T) -> bool) -> Vec<(f64, bool)> {
    inputs
        .iter()
        .enumerate()
        .skip(1)
        .map(|(edge, &input)| (edge as f64 * 1e-6 + 0.75e-6, pick(input)))
        .collect()
}

/// J and K at eight clock edges, which take a JK flip-flop that starts low
/// through every row of its table: each J and K from each state.
const JK_INPUTS: [(bool, bool); 8] = [
    (false, false),
    (true, false),
    (false, false),
    (true, false),
    (true, true),
    (false, true),
    (true, true),
    (false, true),
];

/// T at six clock edges, which take a T flip-flop that starts low through
/// every row of its table: T low and high from each state.
const T_INPUTS: [bool; 6] = [false, true, false, true, true, false];

#[test]
fn jk_and_t_inputs_take_their_flip_flops_through_every_row() {
    let mut rows = std::collections::BTreeSet::new();
    let mut q = false;
    for &(j, k) in &JK_INPUTS {
        rows.insert((j, k, q));
        q = jk_next(j, k, q);
    }
    assert_eq!(rows.len(), 8);
    let mut rows = std::collections::BTreeSet::new();
    let mut q = false;
    for &t in &T_INPUTS {
        rows.insert((t, q));
        q ^= t;
    }
    assert_eq!(rows.len(), 4);
}

#[test]
fn jk_flip_flop_takes_every_row_of_its_next_state_table_in_both_families() {
    // Rising clock edges at 1 to 8 us, J and K at them as JK_INPUTS: X1
    // starts low, X2 high. X3 is X1 with 10 Ohm on each output, which
    // divides its levels by six: a load on Q or QB never reaches the state
    // the flip-flop reads, so it keeps X1's states.
    let inputs = JK_INPUTS;
    for family in FAMILIES {
        let card = family.level_card("PCLEVEL");
        let deck = format!(
            "* jk flip-flop table
VC clk 0 PULSE({vl} {vh} 1u 1n 1n 0.5u 1u)
VJ j 0 {j}
VK k 0 {k}
VI idle 0 {idle}
X1 j clk k idle idle q1 qb1 RSPICE_FN_JKFF {card}
X2 j clk k idle idle q2 qb2 RSPICE_FN_JKFF {card} IC=1
X3 j clk k idle idle q3 qb3 RSPICE_FN_JKFF {card}
RQ3 q3 0 10
RQB3 qb3 0 10
.end
",
            vl = family.vlow,
            vh = family.vhigh,
            j = family.steps(false, &clocked_changes(&inputs, |(j, _)| j)),
            k = family.steps(false, &clocked_changes(&inputs, |(_, k)| k)),
            idle = family.pin(false),
        );
        let tran = transient(&deck, 9e-6, 10e-9);
        let states = clocked_states(&inputs, &[false, true], |(j, k), q| jk_next(j, k, q));
        let level = |high| family.level(high);
        let divided = |high| family.level(high) / 6.0;
        assert_levels(&tran, &family, "q1", &states[0], level);
        assert_levels(&tran, &family, "qb1", &complement(&states[0]), level);
        assert_levels(&tran, &family, "q2", &states[1], level);
        assert_levels(&tran, &family, "qb2", &complement(&states[1]), level);
        assert_levels(&tran, &family, "q3", &states[0], divided);
        assert_levels(&tran, &family, "qb3", &complement(&states[0]), divided);
    }
}

#[test]
fn t_flip_flop_takes_every_row_of_its_next_state_table_in_both_families() {
    // Rising clock edges at 1 to 6 us, T at them as T_INPUTS: X1 starts low,
    // X2 high, and X3 is X1 loaded with 10 Ohm on each output.
    let inputs = T_INPUTS;
    for family in FAMILIES {
        let card = family.level_card("PCLEVEL");
        let deck = format!(
            "* t flip-flop table
VC clk 0 PULSE({vl} {vh} 1u 1n 1n 0.5u 1u)
VT t 0 {t}
VI idle 0 {idle}
X1 t clk idle idle q1 qb1 RSPICE_FN_TFF {card}
X2 t clk idle idle q2 qb2 RSPICE_FN_TFF {card} IC=1
X3 t clk idle idle q3 qb3 RSPICE_FN_TFF {card}
RQ3 q3 0 10
RQB3 qb3 0 10
.end
",
            vl = family.vlow,
            vh = family.vhigh,
            t = family.steps(false, &clocked_changes(&inputs, |t| t)),
            idle = family.pin(false),
        );
        let tran = transient(&deck, 7e-6, 10e-9);
        let states = clocked_states(&inputs, &[false, true], |t, q| q ^ t);
        let level = |high| family.level(high);
        let divided = |high| family.level(high) / 6.0;
        assert_levels(&tran, &family, "q1", &states[0], level);
        assert_levels(&tran, &family, "qb1", &complement(&states[0]), level);
        assert_levels(&tran, &family, "q2", &states[1], level);
        assert_levels(&tran, &family, "qb2", &complement(&states[1]), level);
        assert_levels(&tran, &family, "q3", &states[0], divided);
        assert_levels(&tran, &family, "qb3", &complement(&states[0]), divided);
    }
}

#[test]
fn jk_and_t_flip_flops_with_no_delay_or_edges_take_every_row_of_their_tables() {
    // TD, TRISE and TFALL all 0: the new state reaches the gates that form D
    // in the very solve whose clock edge takes D, so the flip-flop must take
    // the D from before the edge, never the D its own new state makes.
    // Rising clock edges at 1 us on, J and K as JK_INPUTS and T as T_INPUTS,
    // from low (X1, X3) and from high (X2, X4). X5 (J high, K low) and X6 (T
    // high) are clocked from time zero, so their first edge comes under a
    // nanosecond after the operating point, while each latch still holds the
    // state IC names.
    for family in FAMILIES {
        let card = family.untimed_card("PCLEVEL");
        let deck = format!(
            "* jk and t flip-flops with no delay or edges
VC clk 0 PULSE({vl} {vh} 1u 1n 1n 0.5u 1u)
VC0 clk0 0 PULSE({vl} {vh} 0 1n 1n 0.5u 1u)
VJ j 0 {j}
VK k 0 {k}
VT t 0 {t}
VH hi 0 {vh}
VL lo 0 {vl}
VI idle 0 {idle}
X1 j clk k idle idle q1 qb1 RSPICE_FN_JKFF {card}
X2 j clk k idle idle q2 qb2 RSPICE_FN_JKFF {card} IC=1
X3 t clk idle idle q3 qb3 RSPICE_FN_TFF {card}
X4 t clk idle idle q4 qb4 RSPICE_FN_TFF {card} IC=1
X5 hi clk0 lo idle idle q5 qb5 RSPICE_FN_JKFF {card}
X6 hi clk0 idle idle q6 qb6 RSPICE_FN_TFF {card}
.end
",
            vl = family.vlow,
            vh = family.vhigh,
            j = family.steps(false, &clocked_changes(&JK_INPUTS, |(j, _)| j)),
            k = family.steps(false, &clocked_changes(&JK_INPUTS, |(_, k)| k)),
            t = family.steps(false, &clocked_changes(&T_INPUTS, |t| t)),
            idle = family.pin(false),
        );
        let tran = transient(&deck, 9e-6, 10e-9);
        let level = |high| family.level(high);
        let jk = clocked_states(&JK_INPUTS, &[false, true], |(j, k), q| jk_next(j, k, q));
        let t = clocked_states(&T_INPUTS, &[false, true], |t, q| q ^ t);
        let set = [(0.5e-6, true), (1.5e-6, true), (2.5e-6, true)];
        let toggled = [(0.5e-6, true), (1.5e-6, false), (2.5e-6, true)];
        for (q, qb, states) in [
            ("q1", "qb1", &jk[0][..]),
            ("q2", "qb2", &jk[1][..]),
            ("q3", "qb3", &t[0][..]),
            ("q4", "qb4", &t[1][..]),
            ("q5", "qb5", &set[..]),
            ("q6", "qb6", &toggled[..]),
        ] {
            assert_levels(&tran, &family, q, states, level);
            assert_levels(&tran, &family, qb, &complement(states), level);
        }
    }
}

#[test]
fn jk_and_t_flip_flops_preset_and_clear_over_the_clock_as_the_d_flip_flop_does() {
    // Rising clock edges at 1, 2 and 3 us; the pins marked act are active
    // from 1.8 to 2.4 us, across the edge at 2 us. X1 (JK, set) and X4 (T,
    // toggling) are cleared, and stay low through that edge. X2 (JK, reset)
    // and X5 (T, toggling) are preset and stay high. X3 (JK, toggling) and
    // X6 (T, holding) have both pins active, which drives Q and QB both
    // high, and released together the pins leave Q low. Each takes the edge
    // at 3 us as its inputs say. Every sample is at least 85 ns past a cause.
    let at = [0.5e-6, 1.5e-6, 1.9e-6, 2.1e-6, 2.3e-6, 2.6e-6, 3.5e-6];
    let states = |levels: [bool; 7]| at.into_iter().zip(levels).collect::<Vec<_>>();
    for family in FAMILIES {
        let card = family.level_card("PCLEVEL");
        let deck = format!(
            "* jk and t flip-flop preset and clear
VC clk 0 PULSE({vl} {vh} 1u 1n 1n 0.5u 1u)
VH hi 0 {vh}
VL lo 0 {vl}
VI idle 0 {idle}
VA act 0 PULSE({idle} {active} 1.8u 1n 1n 0.6u 10u)
X1 hi clk lo idle act q1 qb1 RSPICE_FN_JKFF {card}
X2 lo clk hi act idle q2 qb2 RSPICE_FN_JKFF {card}
X3 hi clk hi act act q3 qb3 RSPICE_FN_JKFF {card}
X4 hi clk idle act q4 qb4 RSPICE_FN_TFF {card}
X5 hi clk act idle q5 qb5 RSPICE_FN_TFF {card}
X6 lo clk act act q6 qb6 RSPICE_FN_TFF {card}
.end
",
            vl = family.vlow,
            vh = family.vhigh,
            idle = family.pin(false),
            active = family.pin(true),
        );
        let tran = transient(&deck, 4e-6, 10e-9);
        let level = |high| family.level(high);
        let cleared = states([false, true, false, false, false, false, true]);
        let preset = states([false, false, true, true, true, true, false]);
        let toggled_preset = states([false, true, true, true, true, true, false]);
        for (q, qb, expected) in [
            ("q1", "qb1", &cleared),
            ("q2", "qb2", &preset),
            ("q4", "qb4", &cleared),
            ("q5", "qb5", &toggled_preset),
        ] {
            assert_levels(&tran, &family, q, expected, level);
            assert_levels(&tran, &family, qb, &complement(expected), level);
        }
        let both = [
            ("q3", states([false, true, true, true, true, false, true])),
            ("qb3", states([true, false, true, true, true, true, false])),
            ("q6", states([false, false, true, true, true, false, false])),
            ("qb6", states([true, true, true, true, true, true, true])),
        ];
        for (node, expected) in &both {
            assert_levels(&tran, &family, node, expected, level);
        }
    }
}

/// The most rounding moves a time the run reaches: each accepted step adds
/// at most half an ulp of the time it lands on, under `EPSILON * t`, and
/// the run takes one step per time point after the first.
fn clock_rounding(time: &[f64]) -> f64 {
    time.len() as f64 * f64::EPSILON * time.last().copied().unwrap_or(0.0)
}

#[test]
fn jk_and_t_flip_flop_edges_come_their_delay_and_half_their_edge_after_the_cause() {
    // Clock edges at 1 and 2 us cross the threshold at t1 and t2. X1 (JK)
    // and X2 (T) toggle at both: Q crosses half way TD+TRISE/2 after t1 and
    // TD+TFALL/2 after t2, and QB the other way. X3 (JK, toggling) is
    // cleared and X4 (T, holding low) preset at 1.3 us, between the edges,
    // and moves TD and half its edge after that pin crosses the threshold.
    //
    // Every cause is a source's ramp whose corners are breakpoints, so it is
    // linear across the step that crosses the threshold, and the flip-flop
    // dates the crossing exactly by interpolating across that step. The
    // edge then starts TD later, at a breakpoint, and ramps linearly through
    // the middle and through 10% and 90% of the swing: the ramp settles over
    // only the part of the swing its slope covers in
    // 0.1*TRISE*TFALL/(TRISE+TFALL), at most 6% of it in either family. So
    // every time is exact up to the clock's rounding.
    for family in FAMILIES {
        let card = family.level_card("PCLEVEL");
        let deck = format!(
            "* jk and t flip-flop edges
VC clk 0 PULSE({vl} {vh} 1u 1n 1n 0.5u 1u)
VH hi 0 {vh}
VL lo 0 {vl}
VI idle 0 {idle}
VA act 0 PULSE({idle} {active} 1.3u 1n 1n 0.4u 10u)
X1 hi clk hi idle idle q1 qb1 RSPICE_FN_JKFF {card}
X2 hi clk idle idle q2 qb2 RSPICE_FN_TFF {card}
X3 hi clk hi idle act q3 qb3 RSPICE_FN_JKFF {card}
X4 lo clk act idle q4 qb4 RSPICE_FN_TFF {card}
.end
",
            vl = family.vlow,
            vh = family.vhigh,
            idle = family.pin(false),
            active = family.pin(true),
        );
        let tran = transient(&deck, 2.5e-6, 1e-9);
        let time = &tran.time;
        let t1 = family.rising_to_threshold(1e-6, 1e-9);
        let t2 = family.rising_to_threshold(2e-6, 1e-9);
        let pin = family.active_from(1.3e-6, 1e-9);
        let rise = family.td + 0.5 * family.trise;
        let fall = family.td + 0.5 * family.tfall;
        let middle = family.middle();
        let rounding = clock_rounding(time);
        let check = |what: &str, measured: f64, cause: f64, delay: f64| {
            let label = format!("{}: {what}", family.name);
            assert_close(&label, measured, cause + delay, rounding);
        };
        for (q, qb) in [("q1", "qb1"), ("q2", "qb2")] {
            let (q, qb) = (waveform(&tran, q), waveform(&tran, qb));
            check("Q rises", rising_crossing(time, q, middle), t1, rise);
            check("QB falls", falling_crossing(time, qb, middle), t1, fall);
            check("Q falls", falling_crossing(time, q, middle), t2, fall);
            check("QB rises", rising_crossing(time, qb, middle), t2, rise);
        }
        let q3 = waveform(&tran, "q3");
        check("Q clears", falling_crossing(time, q3, middle), pin, fall);
        let q4 = waveform(&tran, "q4");
        check("Q presets", rising_crossing(time, q4, middle), pin, rise);
        // 10% and 90% of the swing, on one ramp.
        let swing = family.vhigh - family.vlow;
        let (low, high) = (family.vlow + 0.1 * swing, family.vlow + 0.9 * swing);
        let q1 = waveform(&tran, "q1");
        let label = format!("{}: 10-90% rise", family.name);
        let measured = rising_crossing(time, q1, high) - rising_crossing(time, q1, low);
        assert_close(&label, measured, 0.8 * family.trise, rounding);
        let label = format!("{}: 90-10% fall", family.name);
        let measured = falling_crossing(time, q1, low) - falling_crossing(time, q1, high);
        assert_close(&label, measured, 0.8 * family.tfall, rounding);
    }
}

/// The times `wave` falls through `level`, interpolated.
fn falling_crossings(time: &[f64], wave: &[f64], level: f64) -> Vec<f64> {
    let inverted = wave.iter().map(|value| -value).collect::<Vec<_>>();
    rising_crossings(time, &inverted, -level)
}

/// Each of `pulses`, a pulse's start and end, against the crossings of
/// `node` through the middle of the swing: Q rises at each start and falls
/// at each end, QB the other way, and neither moves otherwise. The one-shot
/// dates a trigger by interpolating across the step that crosses the
/// threshold, along a trigger that ramps linearly over that step, and its
/// edges are breakpoints of their own, so its pulses are exact up to the
/// clock's rounding.
fn assert_pulses(
    tran: &TransientResult,
    family: &Family,
    (q, qb): (&str, &str),
    pulses: &[(f64, f64)],
) {
    let middle = family.middle();
    let tolerance = clock_rounding(&tran.time);
    let starts = pulses.iter().map(|pulse| pulse.0).collect::<Vec<_>>();
    let ends = pulses.iter().map(|pulse| pulse.1).collect::<Vec<_>>();
    for (node, rises, falls) in [(q, &starts, &ends), (qb, &ends, &starts)] {
        let wave = waveform(tran, node);
        for (what, measured, expected) in [
            ("rises", rising_crossings(&tran.time, wave, middle), rises),
            ("falls", falling_crossings(&tran.time, wave, middle), falls),
        ] {
            assert_eq!(
                measured.len(),
                expected.len(),
                "{}: {node} {what} at {measured:?}, not {expected:?}",
                family.name
            );
            for (measured, expected) in measured.iter().zip(expected.iter()) {
                assert_close(
                    &format!("{}: {node} {what}", family.name),
                    *measured,
                    *expected,
                    tolerance,
                );
            }
        }
    }
}

#[test]
fn one_shot_pulses_pw_wide_its_delay_after_either_trigger_edge_in_both_families() {
    // Q crosses half way up TD+TRISE/2 after its trigger crosses the
    // threshold and half way down PW after that, however long the trigger
    // lasts: X1's rising trigger is shorter than the pulse and X2's longer,
    // and X3's and X4's falling triggers are a low pulse and the end of a
    // high one. X5 rests high and X6 below the threshold from the start, so
    // neither ever sees the edge it fires on. X7's trigger rises and X8's
    // falls from time zero, straight after the operating point, which holds
    // each at its level before the edge.
    for family in FAMILIES {
        let card = format!("{} {}", family.level_card("CLRLEVEL"), family.pw_card);
        let deck = format!(
            "* one-shot pulse
VT1 t1 0 PULSE({vl} {vh} 1u 1n 1n 0.1u 10u)
VT2 t2 0 PULSE({vl} {vh} 1u 1n 1n 3u 10u)
VT3 t3 0 PULSE({vh} {vl} 1u 1n 1n 0.1u 10u)
VT4 t4 0 PULSE({vl} {vh} 0.5u 1n 1n 0.5u 10u)
VT7 t7 0 PULSE({vl} {vh} 0 1n 1n 0.1u 10u)
VT8 t8 0 PULSE({vh} {vl} 0 1n 1n 0.1u 10u)
VH hi 0 {vh}
VB below 0 {below}
VI idle 0 {idle}
X1 t1 idle q1 qb1 RSPICE_FN_ONESHOT {card}
X2 t2 idle q2 qb2 RSPICE_FN_ONESHOT {card}
X3 t3 idle q3 qb3 RSPICE_FN_ONESHOT {card} EDGE=0
X4 t4 idle q4 qb4 RSPICE_FN_ONESHOT {card} EDGE=0
X5 hi idle q5 qb5 RSPICE_FN_ONESHOT {card}
X6 below idle q6 qb6 RSPICE_FN_ONESHOT {card} EDGE=0
X7 t7 idle q7 qb7 RSPICE_FN_ONESHOT {card}
X8 t8 idle q8 qb8 RSPICE_FN_ONESHOT {card} EDGE=0
.end
",
            vl = family.vlow,
            vh = family.vhigh,
            below = family.vlow - 1.0,
            idle = family.pin(false),
        );
        let tran = transient(&deck, 5e-6, 10e-9);
        let delay = family.td + 0.5 * family.trise;
        let pulse = |trigger: f64| [(trigger + delay, trigger + delay + family.pw)];
        let rising = family.rising_to_threshold(1e-6, 1e-9);
        let falling = family.falling_to_threshold(1e-6, 1e-9);
        let high_ended = family.falling_to_threshold(1.001e-6, 1e-9);
        for (outputs, trigger) in [
            (("q1", "qb1"), rising),
            (("q2", "qb2"), rising),
            (("q3", "qb3"), falling),
            (("q4", "qb4"), high_ended),
            (("q7", "qb7"), family.rising_to_threshold(0.0, 1e-9)),
            (("q8", "qb8"), family.falling_to_threshold(0.0, 1e-9)),
        ] {
            assert_pulses(&tran, &family, outputs, &pulse(trigger));
        }
        for outputs in [("q5", "qb5"), ("q6", "qb6")] {
            assert_pulses(&tran, &family, outputs, &[]);
            let at = [(0.1e-6, false), (1.5e-6, false), (4.5e-6, false)];
            assert_levels(&tran, &family, outputs.0, &at, |high| family.level(high));
        }
    }
}

#[test]
fn a_retriggered_one_shot_ends_pw_after_the_last_trigger_and_one_that_is_not_ignores_it() {
    // Triggers at 1, 1.6 and 4 us, the second inside the first pulse. X1 is
    // retriggerable: its first pulse ends PW after the second trigger's
    // half-way point, as a pulse that trigger started would. X2 is not: it
    // ignores the second trigger, and its first pulse ends PW after the
    // first. Both fire again at 4 us.
    for family in FAMILIES {
        let card = format!("{} {}", family.level_card("CLRLEVEL"), family.pw_card);
        let trigger = family.steps(
            false,
            &[
                (1e-6, true),
                (1.1e-6, false),
                (1.6e-6, true),
                (1.7e-6, false),
                (4e-6, true),
                (4.1e-6, false),
            ],
        );
        let deck = format!(
            "* one-shot retriggered
VT t 0 {trigger}
VI idle 0 {idle}
X1 t idle q1 qb1 RSPICE_FN_ONESHOT {card} RETRIG=1
X2 t idle q2 qb2 RSPICE_FN_ONESHOT {card}
.end
",
            idle = family.pin(false),
        );
        let tran = transient(&deck, 6e-6, 10e-9);
        let delay = family.td + 0.5 * family.trise;
        let [first, second, third] =
            [1e-6, 1.6e-6, 4e-6].map(|start| family.rising_to_threshold(start, 1e-9) + delay);
        assert!(
            second < first + family.pw,
            "the second trigger is inside the pulse"
        );
        let retriggered = [(first, second + family.pw), (third, third + family.pw)];
        let ignored = [(first, first + family.pw), (third, third + family.pw)];
        assert_pulses(&tran, &family, ("q1", "qb1"), &retriggered);
        assert_pulses(&tran, &family, ("q2", "qb2"), &ignored);
    }
}

#[test]
fn one_shot_clear_ends_a_pulse_and_holds_off_triggers_at_either_level() {
    // A trigger at 1 us starts a pulse; CLR is active from 1.5 to 1.7 us and
    // ends it at once. The trigger at 1.55 us comes while CLR is active and
    // is ignored, and the pulse does not resume once CLR lets go. The
    // trigger at 3 us fires as usual. Retriggerable or not, the same.
    for family in FAMILIES {
        let card = format!("{} {}", family.level_card("CLRLEVEL"), family.pw_card);
        let trigger = family.steps(
            false,
            &[
                (1e-6, true),
                (1.1e-6, false),
                (1.55e-6, true),
                (1.6e-6, false),
                (3e-6, true),
                (3.1e-6, false),
            ],
        );
        let deck = format!(
            "* one-shot clear
VT t 0 {trigger}
VC clr 0 PULSE({idle} {active} 1.5u 1n 1n 0.2u 10u)
X1 t clr q1 qb1 RSPICE_FN_ONESHOT {card} RETRIG=1
X2 t clr q2 qb2 RSPICE_FN_ONESHOT {card}
.end
",
            idle = family.pin(false),
            active = family.pin(true),
        );
        let tran = transient(&deck, 5e-6, 10e-9);
        let delay = family.td + 0.5 * family.trise;
        let fired = family.rising_to_threshold(3e-6, 1e-9) + delay;
        let states = [
            (0.9e-6, false),
            (1.4e-6, true),
            (1.6e-6, false),
            (1.8e-6, false),
            (2.9e-6, false),
            (fired + 0.5 * family.pw, true),
            (fired + family.pw + 0.3e-6, false),
        ];
        for (q, qb) in [("q1", "qb1"), ("q2", "qb2")] {
            let level = |high| family.level(high);
            assert_levels(&tran, &family, q, &states, level);
            assert_levels(&tran, &family, qb, &complement(&states), level);
        }
    }
}

#[test]
fn vco_runs_at_its_linear_law_and_starts_at_its_phase() {
    // F0=1 kHz, KV=1 kHz/V: 1.5 kHz at 0.5 V and 0.5 kHz at -0.5 V. Each
    // output starts at its value PHASE degrees into the cycle: the sine at
    // sin(PHASE) and the triangle, which peaks with the sine at RISE=0.5,
    // at the matching point of its ramp.
    let deck = "* vco
VF f 0 0.5
VS sl 0 -0.5
X1 f s1 q1 t1 RSPICE_FN_VCO
X2 sl s2 q2 t2 RSPICE_FN_VCO
.end
";
    let tran = transient(deck, 10e-3, 1e-6);
    for (node, frequency) in [("s1", 1.5e3), ("s2", 0.5e3)] {
        let rises = rising_crossings(&tran.time, waveform(&tran, node), 0.0);
        let cycles = rises.len() - 1;
        let period = (rises[cycles] - rises[0]) / cycles as f64;
        assert_close(node, period, 1.0 / frequency, 1e-9);
    }
    for (phase, sine, triangle) in [
        (0.0, 0.0, 0.0),
        (90.0, 1.0, 1.0),
        (180.0, 0.0, 0.0),
        (-90.0, -1.0, -1.0),
        (30.0, 0.5, 1.0 / 3.0),
    ] {
        let deck = format!("* vco phase\nVF f 0 0\nX1 f s q t RSPICE_FN_VCO PHASE={phase}\n.end\n");
        let [s, t] = op_voltages(&deck, &["s", "t"])[..] else {
            unreachable!()
        };
        assert_close(&format!("sine at {phase} degrees"), s, sine, 1e-12);
        assert_close(&format!("triangle at {phase} degrees"), t, triangle, 1e-12);
    }
}

#[test]
fn potentiometer_divides_at_its_wiper_linearly_or_as_an_audio_taper() {
    // 1 V across A to B. The wiper sits at the share of R from A that the
    // taper gives: POS itself, or (81^POS - 1)/80 for the audio taper, never
    // under 1 mOhm either side.
    for (position, taper, share) in [
        (0.25, 0, 0.25),
        (0.5, 0, 0.5),
        (0.25, 1, 0.025),
        (0.5, 1, 0.1),
        (1.0, 1, 1.0),
    ] {
        let deck = format!(
            "* potentiometer\nVA a 0 1\nX1 a w 0 RSPICE_FN_POT POS={position} TAPER={taper}\n.end\n"
        );
        let upper = f64::max(10e3 * share, 1e-3);
        let lower = f64::max(10e3 * (1.0 - share), 1e-3);
        assert_close(
            &format!("POS={position} TAPER={taper}"),
            op_voltages(&deck, &["w"])[0],
            lower / (upper + lower),
            1e-12,
        );
    }
}

#[test]
fn counter_reset_holds_the_count_at_zero() {
    // Held in reset the output stays at count zero, high, through the clock.
    let deck = "* counter reset
VC clk 0 PULSE(0 5 1u 1n 1n 0.5u 1u)
VR rst 0 5
X1 clk rst q RSPICE_FN_COUNTER N=2
.end
";
    let tran = transient(deck, 6e-6, 1e-9);
    let low = waveform(&tran, "q")
        .iter()
        .copied()
        .fold(f64::MAX, f64::min);
    assert!(low > 4.9, "reset output fell to {low}");
}

#[test]
fn sample_and_hold_tracks_while_sampling_and_holds_the_last_value() {
    // A 100 kHz, 1 V sine; SAMPLE is high from 2.5 us to 3.5 us.
    let deck = "* sample and hold
VS s 0 PULSE(0 5 2.5u 1n 1n 1u 4u)
VI in 0 SIN(0 1 100k)
X1 in s sh RSPICE_FN_SAMPLEHOLD
.end
";
    let tran = transient(deck, 6e-6, 1e-9);
    let sh = waveform(&tran, "sh");
    let input = waveform(&tran, "in");
    assert_close(
        "tracking",
        value_at(&tran.time, sh, 3e-6),
        value_at(&tran.time, input, 3e-6),
        5e-4,
    );
    // Held at the input's value at the falling edge, within the input's
    // 0.37 V/us slope over a step either side.
    let held = value_at(&tran.time, input, 3.5e-6);
    for at in [4e-6, 5e-6, 6e-6] {
        assert_close("holding", value_at(&tran.time, sh, at), held, 1e-3);
    }
}

#[test]
fn sample_and_hold_adds_its_offset_and_droops_at_its_rate_while_holding() {
    // As above, sampling from 2.5 us to 3.5 us and again from 6.5 us, with a
    // 10 mV offset and a 10 mV/us droop.
    let deck = "* sample and hold offset and droop
VS s 0 PULSE(0 5 2.5u 1n 1n 1u 4u)
VI in 0 SIN(0 1 100k)
X1 in s sh RSPICE_FN_SAMPLEHOLD VOS=10m DROOP=10k
.end
";
    let tran = transient(deck, 7e-6, 1e-9);
    let sh = waveform(&tran, "sh");
    let input = waveform(&tran, "in");
    let at = |wave: &[f64], time: f64| value_at(&tran.time, wave, time);
    assert_close("tracking", at(sh, 3e-6), at(input, 3e-6) + 10e-3, 5e-4);
    let held = at(input, 3.5e-6) + 10e-3;
    for time in [4e-6, 5e-6, 6e-6] {
        let drooped = held - 10e3 * (time - 3.5e-6);
        assert_close("drooping", at(sh, time), drooped, 1e-3);
    }
    // Sampling again clears the droop.
    assert_close(
        "tracking again",
        at(sh, 7e-6),
        at(input, 7e-6) + 10e-3,
        5e-4,
    );
}

/// The magnitude of the impedance a crystal with `parameters` presents at
/// each frequency, measured as the voltage an AC unit current develops.
fn crystal_impedance(parameters: &str, frequencies: &[f64]) -> Vec<f64> {
    let deck = format!(
        "* crystal impedance\nI1 0 a AC 1\nRDC a 0 1T\nX1 a 0 RSPICE_FN_CRYSTAL {parameters}\n.end\n"
    );
    Engine::default()
        .run_ac(&parse(&deck), frequencies)
        .expect("AC solves")
        .iter()
        .map(|point| {
            let node = point
                .node_names
                .iter()
                .position(|name| name.eq_ignore_ascii_case("a"))
                .expect("a solved");
            point.voltages[node].norm()
        })
        .collect()
}

/// The frequency within `span` (relative) of `centre` at which the crystal's
/// impedance is least, or greatest, on a grid of `span`/200 steps, and that
/// impedance.
fn crystal_extremum(parameters: &str, centre: f64, span: f64, least: bool) -> (f64, f64) {
    let frequencies = (-200..=200)
        .map(|step| centre * (1.0 + span * f64::from(step) / 200.0))
        .collect::<Vec<_>>();
    let impedance = crystal_impedance(parameters, &frequencies);
    let order = |a: &usize, b: &usize| impedance[*a].total_cmp(&impedance[*b]);
    let index = if least {
        (0..impedance.len()).min_by(order)
    } else {
        (0..impedance.len()).max_by(order)
    }
    .expect("a sweep");
    (frequencies[index], impedance[index])
}

#[test]
fn crystal_resonates_in_series_at_fs_through_its_esr_and_in_parallel_above_it() {
    // fs = 1/(2 pi sqrt(L1 C1)) and fp = fs sqrt(1 + C1/C0), with the
    // impedance at fs equal to ESR; the second case sets C1 through Q.
    // QSPICE batch with gmin=0, the same arm from its own L, C and R on a
    // 5 Hz grid: fs 10.000000 MHz, |Z(fs)| 24.9995 Ohm, fp 10.018735 MHz.
    let watch_c1 = 1.0 / (2.0 * std::f64::consts::PI * 32.768e3 * 50e3 * 35e3);
    for (parameters, fs, esr, c1, c0) in [
        ("", 10e6, 25.0, 15e-15, 4e-12),
        (
            "FS=32.768k ESR=35k C0=1.3p Q=50k",
            32.768e3,
            35e3,
            watch_c1,
            1.3e-12,
        ),
    ] {
        let (series, at_series) = crystal_extremum(parameters, fs, 1e-4, true);
        assert_close("fs", series, fs, 1e-6 * fs);
        assert_close("|Z(fs)|", at_series, esr, 1e-3 * esr);
        let fp = fs * (1.0 + c1 / c0).sqrt();
        let (parallel, _) = crystal_extremum(parameters, fp, 1e-4, false);
        assert_close("fp", parallel, fp, 1e-6 * fp);
    }
}

#[test]
fn an_overtone_crystal_also_resonates_at_its_fundamental() {
    // Marked at its third overtone: the fundamental resonates at FS/3
    // through ESR/9, and the marked mode keeps its own FS and ESR.
    let parameters = "FS=30Meg ESR=40 C0=4p C1=1.6f OVERTONE=3";
    let (fundamental, at_fundamental) = crystal_extremum(parameters, 10e6, 1e-4, true);
    assert_close("fs/3", fundamental, 10e6, 1e-6 * 10e6);
    assert_close("|Z(fs/3)|", at_fundamental, 40.0 / 9.0, 1e-3 * 40.0 / 9.0);
    let (series, at_series) = crystal_extremum(parameters, 30e6, 1e-4, true);
    assert_close("fs", series, 30e6, 1e-6 * 30e6);
    assert_close("|Z(fs)|", at_series, 40.0, 1e-3 * 40.0);
    // A fundamental crystal has no second resonance.
    let (_, below) = crystal_extremum("FS=30Meg ESR=40 C0=4p C1=1.6f", 10e6, 1e-4, true);
    assert!(below > 1e3, "{below}");
}

#[test]
fn varistor_clamps_at_its_breakdown_plus_its_current_through_rclamp_either_way() {
    // V = VBREAK + I RCLAMP beyond breakdown, the same either way; below it
    // no current flows. LTspice 26.1.1 batch, VARISTOR rclamp=5.6 on a
    // 430 V control: 710.0 V at 50 A and -542.0 V at -20 A.
    let deck = "* varistor
I1 0 a 50
RA a 0 1G
X1 a 0 RSPICE_FN_VARISTOR
I2 0 b -20
RB b 0 1G
X2 b 0 RSPICE_FN_VARISTOR
V3 c 0 400
X3 c 0 RSPICE_FN_VARISTOR
I4 0 d 2
RD d 0 1G
X4 d 0 RSPICE_FN_VARISTOR VBREAK=33 RCLAMP=0.5
.end
";
    let voltages = op_voltages(deck, &["a", "b", "d"]);
    assert_close("50 A", voltages[0], 710.0, 1e-3);
    assert_close("-20 A", voltages[1], -542.0, 1e-3);
    assert_close("2 A, 33 V part", voltages[2], 34.0, 1e-4);
    let below = op_currents(deck, &["V3"])[0];
    assert!(below.abs() < 1e-9, "{below}");
}

/// When the default 1 A, 0.5 A²s fuse opens under a 12 V source whose load
/// draws `current` through it from t = 0: where the voltage across it passes
/// half the source.
fn fuse_opening_time(current: f64, expected: f64) -> f64 {
    let load = 12.0 / current - 0.1;
    let deck = format!(
        "* fuse at {current} A
V1 in 0 PULSE(0 12 0 1u 1u 10 20)
RL in a {load}
X1 a 0 RSPICE_FN_FUSE
.end
"
    );
    let tran = transient(&deck, 1.5 * expected, expected / 2000.0);
    rising_crossing(&tran.time, waveform(&tran, "a"), 6.0)
}

#[test]
fn fuse_opens_at_its_melting_i2t_and_its_thermal_law() {
    // The rated current settles the element at 95 % of its melting heat, so
    // it melts after -tau ln(1 - (IRATED/I)^2/0.95), tau = 0.95 I2T/IRATED^2:
    // within a few percent of I2T/I^2 at five and ten times the rating, and
    // 16% slower than it at twice the rating, where the element cools while
    // it heats.
    let tau = 0.95 * 0.5;
    for (overload, adiabatic_tolerance) in [(5.0, 0.03), (10.0, 0.01)] {
        let adiabatic = 0.5 / (overload * overload);
        let opened = fuse_opening_time(overload, adiabatic);
        assert_close(
            "against I2T/I^2",
            opened,
            adiabatic,
            adiabatic_tolerance * adiabatic,
        );
    }
    let thermal = -tau * (1.0f64 - 0.25 / 0.95).ln();
    assert_close(
        "2x rating",
        fuse_opening_time(2.0, thermal),
        thermal,
        0.01 * thermal,
    );
}

#[test]
fn fuse_stays_open_once_blown_and_carries_its_rating_indefinitely() {
    // 3 A blows it near 59 ms; at 0.3 s the source falls to 0.5 A worth, yet
    // the element stays open. Beside it, 0.95 A for ten time constants
    // never melts the element.
    let deck = "* fuse latch
V1 in 0 PWL(0 0 1u 12 0.3 12 0.30001 2)
RL in a 3.9
X1 a 0 RSPICE_FN_FUSE
V2 in2 0 PWL(0 0 1u 12)
RL2 in2 b 12.5315789
X2 b 0 RSPICE_FN_FUSE
.end
";
    let tran = transient(deck, 5.0, 2e-4);
    let a = waveform(&tran, "a");
    let opened = rising_crossing(&tran.time, a, 6.0);
    let thermal = -0.475 * (1.0f64 - 1.0 / (9.0 * 0.95)).ln();
    assert_close("3x rating", opened, thermal, 0.02 * thermal);
    assert_close("open at 1 s", value_at(&tran.time, a, 1.0), 2.0, 1e-6);
    assert_close("open at 5 s", value_at(&tran.time, a, 5.0), 2.0, 1e-6);
    let b = waveform(&tran, "b");
    assert_close("closed at 5 s", value_at(&tran.time, b, 5.0), 0.095, 1e-6);
}

#[test]
fn fuse_carries_its_rated_current_at_50_hz() {
    // The heat ripples by IRATED^2/(2 w), 1.6 mA^2 s here, inside the 2.5
    // that its settled value stays below the melting heat. Eight time
    // constants.
    let deck = "* rated current at 50 Hz
V1 in 0 SIN(0 14.1421356 50)
RL in a 9.9
X1 a 0 RSPICE_FN_FUSE I2T=0.05
.end
";
    let tran = transient(deck, 0.4, 2e-4);
    let a = waveform(&tran, "a");
    let largest = a.iter().fold(0.0f64, |largest, v| largest.max(v.abs()));
    assert_close("across the fuse", largest, 0.1414, 1e-3);
}

#[test]
fn fuse_melts_from_cold_under_an_overload_present_from_the_start() {
    // The source stands before the run, so the operating point carries the
    // overload; the element heats from t = 0 all the same.
    let current: f64 = 12.0 / 1.3;
    let expected = -0.475 * (1.0 - 1.0 / (current * current * 0.95)).ln();
    let deck = "* overload from the start
V1 in 0 12
RL in a 1.2
X1 a 0 RSPICE_FN_FUSE
.end
";
    let tran = transient(deck, 2.0 * expected, expected / 2000.0);
    let opened = rising_crossing(&tran.time, waveform(&tran, "a"), 6.0);
    assert_close("opens", opened, expected, 0.01 * expected);
    // An operating point shows it intact.
    let intact = op_voltages(deck, &["a"])[0];
    assert_close("intact", intact, 12.0 * 0.1 / 1.3, 1e-6);
}

#[test]
fn relay_pulls_in_and_drops_out_at_its_coil_voltages_after_its_operate_and_release_times() {
    // The coil ramps 0 -> 12 V over 1 s and back over the next: with its
    // 1.5 ms L/R lag (18 mV on the ramp) the contacts change over TOP after
    // the coil passes 9 V and TREL after it falls past 1.2 V. A second coil
    // steps to 12 V at 10 ms and off at 50 ms: its current crosses pull-in
    // after -L/R ln(1/4) and drop-out after L/R ln(10).
    let deck = "* relay
VC c 0 PWL(0 0 1 12 2 0)
X1 c 0 0 no nc RSPICE_FN_RELAY
VP p 0 5
RNO p no 1k
RNC p nc 1k
VS s 0 PWL(0 0 10m 0 10.001m 12 50m 12 50.001m 0)
X2 s 0 0 no2 nc2 RSPICE_FN_RELAY
RNO2 p no2 1k
RNC2 p nc2 1k
X3 s 0 0 no3 nc3 RSPICE_FN_RELAY FORM=0
RNO3 p no3 1k
RNC3 p nc3 1k
.end
";
    let tran = transient(deck, 2.0, 1e-4);
    let no = waveform(&tran, "no");
    let closed = falling_crossing(&tran.time, no, 2.5);
    assert_close("pull-in", 12.0 * (closed - 5e-3), 9.018, 0.01);
    let reopened = tran
        .time
        .iter()
        .zip(no)
        .position(|(&time, &v)| time > 1.5 && v > 2.5)
        .map(|index| tran.time[index])
        .expect("drops out");
    assert_close("drop-out", 12.0 * (2.0 - (reopened - 2e-3)), 1.182, 0.01);
    let nc = waveform(&tran, "nc");
    assert_close(
        "NC open while operated",
        value_at(&tran.time, nc, 1.0),
        5.0,
        1e-4,
    );
    assert_close(
        "NC closed at rest",
        value_at(&tran.time, nc, 0.5),
        2.5e-4,
        1e-6,
    );
    // Hysteresis: at 5 V the coil holds the contacts on the way down but
    // not on the way up.
    assert!(value_at(&tran.time, no, 5.0 / 12.0) > 4.9);
    assert!(value_at(&tran.time, no, 2.0 - 5.0 / 12.0) < 1e-3);

    let tau = 0.6 / 400.0;
    let step = transient(
        &deck.replace("VC c 0 PWL(0 0 1 12 2 0)", "VC c 0 0"),
        80e-3,
        2e-6,
    );
    let no2 = waveform(&step, "no2");
    let operate = falling_crossing(&step.time, no2, 2.5) - 10e-3;
    assert_close("operate", operate, -tau * 0.25f64.ln() + 5e-3, 20e-6);
    let release = step
        .time
        .iter()
        .zip(no2)
        .position(|(&time, &v)| time > 50e-3 && v > 2.5)
        .map(|index| step.time[index])
        .expect("releases")
        - 50e-3;
    assert_close("release", release, tau * 10f64.ln() + 2e-3, 20e-6);
    // A make contact never connects NC.
    let nc3 = waveform(&step, "nc3");
    assert!(nc3.iter().all(|&v| v > 5.0 - 1e-5));
}

#[test]
fn optocoupler_collector_current_is_ctr_times_led_current_and_follows_it_with_tau() {
    // 10 mA into the LED from 10 us: the collector, held 10 V above the
    // emitter through 100 Ohm, settles at CTR x 10 mA = 2 mA and reaches
    // 1 - 1/e of it TAU after the step. The LED drops VF at IFT, and a load
    // asking half the photocurrent holds the output at VCESAT.
    let deck = "* optocoupler
IF1 0 a1 PULSE(0 10m 10u 1n 1n 50u 100u)
RA1 a1 0 1Meg
X1 a1 0 c1 0 RSPICE_FN_OPTO
VCC vcc 0 10
RL vcc c1 100
VF2 a2 0 1.15
X2 a2 0 c2 0 RSPICE_FN_OPTO
VC2 c2 0 5
IF3 0 a3 10m
RA3 a3 0 1Meg
X3 a3 0 c3 0 RSPICE_FN_OPTO
IL3 c3 0 -1m
.end
";
    let tran = transient(deck, 60e-6, 10e-9);
    let collector = |at: f64| (10.0 - value_at(&tran.time, waveform(&tran, "c1"), at)) / 100.0;
    assert_close("CTR x IF", collector(59e-6), 2e-3, 2e-6);
    assert_close(
        "response at TAU",
        collector(12e-6) / collector(59e-6),
        1.0 - (-1.0f64).exp(),
        2e-3,
    );
    assert_close(
        "VF at IFT",
        value_at(&tran.time, waveform(&tran, "a1"), 59e-6),
        1.15,
        1e-3,
    );
    let currents = op_currents(deck, &["VC2"]);
    assert_close("CTR x IFT at VF", -currents[0], 2e-3, 2e-6);
    let saturated = op_voltages(deck, &["c3"])[0];
    assert_close("VCESAT at half the photocurrent", saturated, 0.4, 1e-3);
}

/// The ideal diode's current at each voltage across it, over a DC solve of
/// one source per diode.
fn ideal_diode_currents(settings: &str, voltages: &[f64]) -> Vec<f64> {
    let mut deck = String::from("* ideal diode\n");
    let names = (0..voltages.len())
        .map(|at| format!("V{at}"))
        .collect::<Vec<_>>();
    for (at, volts) in voltages.iter().enumerate() {
        deck.push_str(&format!(
            "V{at} a{at} 0 {volts}\nX{at} a{at} 0 RSPICE_FN_IDEAL_DIODE {settings}\n"
        ));
    }
    deck.push_str(".end\n");
    let names = names.iter().map(String::as_str).collect::<Vec<_>>();
    op_currents(&deck, &names).into_iter().map(|i| -i).collect()
}

/// LTspice 26.1.1 and QSPICE give these same currents for the `.model` card
/// of the same values.
#[test]
fn ideal_diode_follows_its_three_straight_lines() {
    let settings = "VFWD=0.7 RON=0.1 ROFF=1Meg VREV=3";
    let currents = ideal_diode_currents(settings, &[2.0, 0.5, -2.0, -5.0]);
    for (current, expected) in
        currents
            .iter()
            .zip([1.3 / 0.1 + 0.7e-6, 0.5e-6, -2.0e-6, -(2.0 / 0.1 + 3.0e-6)])
    {
        assert_close("current", *current, expected, 1e-9 * expected.abs());
    }
    // The default diode conducts from zero volts and never breaks down.
    let currents = ideal_diode_currents("", &[1e-3, -1e3]);
    assert_close("on", currents[0], 1.0, 1e-9);
    assert_close("off", currents[1], -1e-6, 1e-15);
    // A rounded knee meets both lines and carries half their slope between.
    let currents = ideal_diode_currents("VFWD=1 RON=1 EPSILON=0.5", &[1.25, 1.5, 2.0]);
    for (current, expected) in currents.iter().zip([0.0625, 0.25, 0.75]) {
        assert_close("knee", *current, expected, 2e-9);
    }
}

#[test]
fn diac_breaks_over_at_plus_and_minus_vbo_and_folds_back_by_dv() {
    // A source ramping to +40 V and then -40 V through 1 kOhm and a 100 Ohm
    // sense resistor: the diac blocks to +-VBO, leaking IBO there, then
    // conducts at VBO - DV + I RON either way, the leakage beside it.
    let deck = "* diac
V1 s 0 PWL(0 0 1m 40 2m 40 2.001m -40 3m -40)
R1 s a 1k
X1 a b RSPICE_FN_DIAC
RL b 0 100
.end
";
    let tran = transient(deck, 3e-3, 0.2e-6);
    let a = waveform(&tran, "a");
    let b = waveform(&tran, "b");
    let across = a.iter().zip(b).map(|(a, b)| a - b).collect::<Vec<_>>();
    let peak = across.iter().copied().fold(f64::MIN, f64::max);
    let trough = across.iter().copied().fold(f64::MAX, f64::min);
    assert_close("+VBO", peak, 32.0, 0.01);
    assert_close("-VBO", trough, -32.0, 0.01);
    let leak = value_at(&tran.time, b, 0.5e-3) / 100.0;
    let blocking = value_at(&tran.time, &across, 0.5e-3);
    assert_close("leakage", leak, blocking * 50e-6 / 32.0, 1e-9);
    for at in [1.5e-3, 2.5e-3] {
        let current = value_at(&tran.time, b, at) / 100.0;
        let on = value_at(&tran.time, &across, at);
        let conducted = current.abs() - on.abs() * 50e-6 / 32.0;
        assert_close(
            "on state",
            on,
            (32.0 - 5.0 + 10.0 * conducted).copysign(current),
            1e-6,
        );
        assert!(current.abs() > 10e-3, "{current}");
    }
}

#[test]
fn diac_makes_a_relaxation_oscillator_and_stays_on_above_its_holding_current() {
    // 310 V through 470 kOhm gives the diac 0.6 mA, more than IBO and less
    // than IH: it empties the capacitor from VBO to VBO - DV and lets go, and
    // the resistor charges it again. Through 10 kOhm it gets 28 mA and stays
    // on.
    let deck = "* diac oscillator
V1 s 0 310
R1 s a 470k
C1 a 0 100n
X1 a 0 RSPICE_FN_DIAC
R2 s b 10k
C2 b 0 100n
X2 b 0 RSPICE_FN_DIAC
.ic V(a)=0 V(b)=0
.end
";
    let tran = transient(deck, 12e-3, 5e-6);
    let a = waveform(&tran, "a");
    let firings = (1..a.len())
        .filter(|&i| a[i - 1] >= 29.5 && a[i] < 29.5)
        .map(|i| tran.time[i])
        .collect::<Vec<_>>();
    assert!(firings.len() >= 6, "{firings:?}");
    let period = (firings[5] - firings[1]) / 4.0;
    // The resistor and the diac's leakage of VBO/IBO charge the capacitor from
    // VBO - DV + IH RON to VBO, and RON empties it in a few microseconds.
    let leak = 32.0 / 50e-6;
    let (share, low) = (leak / (leak + 470e3), 32.0 - 5.0 + 10e-3 * 10.0);
    let charging = 47e-3 * share * ((310.0 * share - low) / (310.0 * share - 32.0f64)).ln();
    assert_close("period", period, charging, 0.01 * charging);
    let on = value_at(&tran.time, waveform(&tran, "b"), 10e-3);
    let current = (310.0 - on) / 10e3;
    assert_close("on", on, 27.0 + 10.0 * current, 1e-3);
}

/// Off, a thyristor is no source: a knee below zero volts, which VTM, ITM and
/// RT can ask for, would drive current through it at no voltage.
#[test]
fn thyristors_of_a_high_test_current_carry_none_at_zero_volts() {
    for (part, turns) in [("SCR", vec![1.0]), ("TRIAC", vec![1.0, -1.0])] {
        for turn in turns {
            let deck = format!(
                "* {part}\nV0 a0 0 0\nX0 a0 g0 0 RSPICE_FN_{part} ITM=50 VTM=1.6\nI0 0 g0 50m\n\
                 I1 0 a1 {}\nX1 a1 g1 0 RSPICE_FN_{part} ITM=50 VTM=1.6\nIG1 0 g1 50m\n.end\n",
                50.0 * turn
            );
            let at_zero = op_currents(&deck, &["V0"])[0];
            assert!(at_zero.abs() < 1e-6, "{part}: {at_zero} A");
            let on = op_voltages(&deck, &["a1"])[0];
            assert_close(part, on, 1.6 * turn, 1e-3);
        }
    }
}

#[test]
fn thyristors_break_over_beyond_vdrm() {
    // A supply ramping past VDRM through 1 kOhm, no gate current: the device
    // blocks to VDRM and then conducts.
    for (part, vdrm) in [("SCR", 200.0), ("TRIAC", 600.0)] {
        let deck = format!(
            "* {part}\nV1 s 0 PWL(0 0 10m {})\nR1 s a 1k\nX1 a g 0 RSPICE_FN_{part}\n\
             RG g 0 1k\n.end\n",
            1.25 * vdrm
        );
        let tran = transient(&deck, 10e-3, 5e-6);
        let a = waveform(&tran, "a");
        let peak = a.iter().copied().fold(f64::MIN, f64::max);
        assert!(peak > vdrm && peak < 1.002 * vdrm, "{part}: {peak} V");
        let on = value_at(&tran.time, a, 10e-3);
        assert!(on > 0.5 && on < 1.7, "{part}: {on} V");
    }
}

#[test]
fn scr_latches_on_a_gate_pulse_above_igt_and_turns_off_below_ih() {
    // 12 V through 100 Ohm. X1's 10 us gate pulse of 1.5 IGT turns it on,
    // and it stays on with the gate removed until the supply falls to
    // 1.3 V, where the anode current drops under IH; it then stays off when
    // the supply returns. X2's pulse of 0.9 IGT never turns it on.
    let deck = "* scr
VA s 0 PWL(0 12 100u 12 110u 1.3 200u 1.3 210u 12)
RL s a 100
IG 0 g PULSE(0 300u 10u 100n 100n 10u 1)
RG g 0 1Meg
X1 a g 0 RSPICE_FN_SCR
RL2 s a2 100
IG2 0 g2 PULSE(0 180u 10u 100n 100n 10u 1)
RG2 g2 0 1Meg
X2 a2 g2 0 RSPICE_FN_SCR
.end
";
    let tran = transient(deck, 300e-6, 0.1e-6);
    let a = waveform(&tran, "a");
    // On at 110 mA: VTM - RT (ITM - I).
    let on = 1.7 - 0.6 * (1.2 - (12.0 - value_at(&tran.time, a, 50e-6)) / 100.0);
    assert_close(
        "latched with the gate removed",
        value_at(&tran.time, a, 50e-6),
        on,
        5e-3,
    );
    assert_close("off below IH", value_at(&tran.time, a, 190e-6), 1.3, 1e-3);
    assert_close("stays off", value_at(&tran.time, a, 290e-6), 12.0, 1e-3);
    // X2 carries only its leakage, so its anode follows the supply.
    let (s, a2) = (waveform(&tran, "s"), waveform(&tran, "a2"));
    assert!(
        s.iter().zip(a2).all(|(s, a2)| s - a2 < 1e-3),
        "X2 turned on below IGT"
    );
    // VGT at IGT: the gate junction alone, at DC.
    let gate = op_voltages(
        "* scr gate\nIG 0 g 200u\nX1 a g 0 RSPICE_FN_SCR\nRA a 0 1k\n.end\n",
        &["g"],
    );
    assert_close("VGT at IGT", gate[0], 0.8, 1e-6);
}

#[test]
fn scr_holds_down_to_ih_and_needs_il_to_latch() {
    // Triggered, then left to its anode current as the supply ramps down:
    // the thyristor turns off where that current passes IH. Triggered into
    // 5.3 mA, between IH and IL, it drops out once the gate goes; into
    // 7.9 mA it stays on.
    let deck = "* scr hold
VA s 0 PWL(0 12 100u 12 5.1m 1.2)
RL s a 100
IG 0 g PULSE(0 1m 10u 100n 100n 20u 1)
RG g 0 1Meg
X1 a g 0 RSPICE_FN_SCR
VB s3 0 12
RL3 s3 a3 2.1k
X3 a3 g 0 RSPICE_FN_SCR
RL4 s3 a4 1.4k
X4 a4 g 0 RSPICE_FN_SCR
.end
";
    let tran = transient(deck, 5.1e-3, 1e-6);
    let (s, a) = (waveform(&tran, "s"), waveform(&tran, "a"));
    // Conducting, the anode sits under 1.1 V; off, it follows the supply,
    // still above 1.4 V when the current passes IH.
    let off = rising_crossing(&tran.time, a, 1.2);
    let before = off - 2e-6;
    let current = (value_at(&tran.time, s, before) - value_at(&tran.time, a, before)) / 100.0;
    assert!(
        (4.95e-3..5.15e-3).contains(&current),
        "released at {current} A"
    );
    let a3 = value_at(&tran.time, waveform(&tran, "a3"), 200e-6);
    assert!(a3 > 11.0, "latched below IL: {a3}");
    let a4 = value_at(&tran.time, waveform(&tran, "a4"), 200e-6);
    assert!(a4 < 2.0, "did not latch above IL: {a4}");
}

#[test]
fn thyristors_fire_into_a_coil_that_carries_their_cathode() {
    // 100 V through the thyristor, a coil and 10 Ohm to ground. The coil
    // lets the cathode, and the gate's supply with it, jump by the whole
    // 100 V as the thyristor fires. The current then rises to the supply
    // less the knee VTM - RT*ITM, over the 10 Ohm and RT, with the time
    // constant of the coil.
    for (part, gate_ohms, knee, slope) in [
        ("RSPICE_FN_SCR", 1e3, 1.7 - 0.6 * 1.2, 0.6),
        ("RSPICE_FN_TRIAC", 1e2, 1.4 - 0.1 * 5.0, 0.1),
    ] {
        for coil in [1e-6_f64, 1e-3, 1.0] {
            let deck = format!(
                "* coil under a thyristor\nV1 v 0 100\nX1 v g k {part}\nL1 k c {coil}\n\
                 R1 c 0 10\nVG h k PULSE(0 5 100u 1u 1u 500u 5m)\nRG h g {gate_ohms}\n.end\n"
            );
            let tran = transient(&deck, 1e-3, 1e-6);
            let ohms = 10.0 + slope;
            let current = (100.0 - knee) / ohms * -(-900e-6 * ohms / coil).exp_m1();
            // The current starts as late as the pulse's rise, the gate's
            // charge time and TON take, 4 us at most, and is short of this
            // by what it rises in that time at the end.
            let late = 4e-6 * (100.0 - knee) / coil * (-900e-6 * ohms / coil).exp();
            assert_close(
                &format!("{part} into {coil} H"),
                value_at(&tran.time, waveform(&tran, "c"), 1e-3),
                10.0 * current,
                10.0 * late + 1e-3,
            );
        }
    }
}

#[test]
fn a_thyristor_drops_its_on_voltage_at_any_slope_resistance() {
    // ITM through the thyristor with its gate fired, for a slope resistance
    // of nothing, of far less than the junction's own, and of more.
    for (part, rated, on) in [("RSPICE_FN_SCR", 1.2, 1.7), ("RSPICE_FN_TRIAC", 5.0, 1.4)] {
        for slope in ["0", "1m", "10m", "0.1"] {
            let deck = format!(
                "* on\nI1 0 a {rated}\nVG h 0 5\nRG h g 100\nX1 a g 0 {part} RT={slope}\n.end\n"
            );
            // The solve may miss by its relative tolerance of 1e-3.
            assert_close(
                &format!("{part} with RT={slope}"),
                op_voltages(&deck, &["a"])[0],
                on,
                1e-3 * on,
            );
        }
    }
}

#[test]
fn a_thyristor_with_a_low_on_voltage_gives_out_no_power() {
    // Fired, with 0.5 Ohm across it and no source but the gate's; and 1.2 A
    // or 5 A through it, which must still drop VTM.
    for (part, rated) in [("RSPICE_FN_SCR", 1.2), ("RSPICE_FN_TRIAC", 5.0)] {
        let fired = format!("VG h 0 5\nRG h g 100\nX1 a g 0 {part} VTM=0.1");
        let alone = op_voltages(&format!("* alone\n{fired}\nRA a 0 0.5\n.end\n"), &["a"])[0];
        assert!(alone.abs() < 1e-5, "{part} drives {alone} V into 0.5 Ohm");
        let deck = format!("* on\nI1 0 a {rated}\n{fired}\n.end\n");
        // A half per cent: 26 mV of a double-sided junction is not far under
        // the triac's 0.1 V.
        assert_close(part, op_voltages(&deck, &["a"])[0], 0.1, 5e-4);
    }
}

#[test]
fn a_thyristor_with_no_latching_current_does_not_latch_on_its_leakage() {
    for part in ["RSPICE_FN_SCR", "RSPICE_FN_TRIAC"] {
        let deck = format!(
            "* off\nV1 v 0 PULSE(0 100 1u 1u 1u 1)\nR1 v a 100\nRG g 0 100\n\
             X1 a g 0 {part} IL=0 IH=0\n.end\n"
        );
        let tran = transient(&deck, 50e-6, 1e-6);
        let blocked = value_at(&tran.time, waveform(&tran, "a"), 50e-6);
        // It drops its leakage, 5 uA at most, across 100 Ohm.
        assert!(blocked > 99.99, "{part} let its anode fall to {blocked} V");
    }
}

#[test]
fn a_thyristor_fires_beside_one_that_stays_off() {
    // 100 V, 10 Ohm and 1 mH, which X1 connects at 10 us. X2 is across it the
    // other way round, or beside it from a source of its own, and off. As X1
    // fires the coil's node jumps by the 100 V, and all of X2 with it.
    let off_scr = "X2 a g2 p RSPICE_FN_SCR\nV2 h2 p 0\nR2 h2 g2 1k";
    let off_triac = "X2 a g2 p RSPICE_FN_TRIAC\nR2 g2 p 100";
    let tapped = "V2 b a -30\nX2 b g2 p RSPICE_FN_TRIAC\nR2 g2 p 100";
    for (part, gate_ohms, knee, slope, off) in [
        ("RSPICE_FN_SCR", 1e3, 1.7 - 0.6 * 1.2, 0.6, off_scr),
        ("RSPICE_FN_SCR", 1e3, 1.7 - 0.6 * 1.2, 0.6, off_triac),
        ("RSPICE_FN_TRIAC", 1e2, 1.4 - 0.1 * 5.0, 0.1, off_triac),
        ("RSPICE_FN_TRIAC", 1e2, 1.4 - 0.1 * 5.0, 0.1, tapped),
    ] {
        let deck = format!(
            "* one of two\nV1 a 0 100\nX1 a g p {part}\nV3 h p PULSE(0 5 10u 1u 1u 200u 1)\n\
             R3 h g {gate_ohms}\n{off}\nR1 p q 10\nL1 q 0 1m\n.end\n"
        );
        let tran = transient(&deck, 1e-3, 1e-6);
        // Settled to 1e-4 of itself: ten time constants of 1 mH and 10 Ohm.
        let (p, q) = (waveform(&tran, "p"), waveform(&tran, "q"));
        let current = (value_at(&tran.time, p, 1e-3) - value_at(&tran.time, q, 1e-3)) / 10.0;
        let expected = (100.0 - knee) / (10.0 + slope);
        assert_close(
            &format!("{part} beside {off}"),
            current,
            expected,
            5e-4 * expected,
        );
    }
}

#[test]
fn triac_fires_in_quadrants_one_and_three_and_commutates_at_the_zero_crossing() {
    // 100 V, 50 Hz into 100 Ohm. X1's gate takes 1.5 IGT in the sense of
    // the supply (quadrants I and III) for 100 us from 2 ms into each half
    // cycle; it conducts the rest of the half cycle and turns off as the
    // current falls under IH near the zero crossing. X2's 0.8 IGT never
    // fires it.
    let deck = "* triac
V1 s 0 SIN(0 100 50)
VGATE gx 0 PULSE(0 1 2m 1u 1u 100u 10m)
RL s a 100
BG1 0 g I=V(gx)*if(V(s)>0, 15m, -15m)
RG1 g 0 10k
X1 a g 0 RSPICE_FN_TRIAC
RL2 s a2 100
BG2 0 g2 I=V(gx)*if(V(s)>0, 8m, -8m)
RG2 g2 0 10k
X2 a2 g2 0 RSPICE_FN_TRIAC
.end
";
    let tran = transient(deck, 40e-3, 2e-6);
    let (s, a) = (waveform(&tran, "s"), waveform(&tran, "a"));
    let at = |time: f64| value_at(&tran.time, a, time);
    assert_close(
        "blocks before the gate, I",
        at(1e-3),
        value_at(&tran.time, s, 1e-3),
        1e-3,
    );
    assert!(at(5e-3) > 0.9 && at(5e-3) < 1.1, "quadrant I: {}", at(5e-3));
    assert_close(
        "blocks before the gate, III",
        at(11e-3),
        value_at(&tran.time, s, 11e-3),
        1e-3,
    );
    assert!(
        at(15e-3) < -0.9 && at(15e-3) > -1.1,
        "quadrant III: {}",
        at(15e-3)
    );
    // Off once the half cycle's current falls under IH, and blocking again
    // until the next gate pulse.
    assert_close(
        "off after the zero crossing",
        at(21e-3),
        value_at(&tran.time, s, 21e-3),
        1e-3,
    );
    let a2 = waveform(&tran, "a2");
    let missed = tran
        .time
        .iter()
        .zip(a2.iter().zip(s))
        .all(|(_, (a2, s))| (a2 - s).abs() < 1e-3);
    assert!(missed, "X2 fired below IGT");
}

#[test]
fn igbt_saturates_at_vcesat_at_its_rated_current_and_turns_off_with_a_tail() {
    // 15 V on the gate and 40 A through it: VCESAT. Then 300 V through
    // 7.5 Ohm with the gate pulled off at 2 us: the channel's share stops
    // with the gate and FTAIL of the current tails off with TAU.
    let deck = "* igbt
VG g 0 15
VB1 b1 0 41.8
RL1 b1 c 1
X1 c g 0 RSPICE_FN_IGBT
VB bus 0 300
RL bus c2 7.5
VG2 g2x 0 PULSE(15 0 2u 5n 5n 10 20)
RG g2x g2 1
X2 c2 g2 0 RSPICE_FN_IGBT
.end
";
    let saturation = op_voltages(deck, &["c"])[0];
    assert_close("VCESAT at 40 A", saturation, 1.8, 2e-3);
    let tran = transient(deck, 3e-6, 1e-9);
    let collector = |time: f64| (300.0 - value_at(&tran.time, waveform(&tran, "c2"), time)) / 7.5;
    let on = collector(1.9e-6);
    assert_close(
        "tail start",
        collector(2.05e-6),
        0.25 * on * (-50.0f64 / 150.0).exp(),
        0.02 * on,
    );
    let tau = 0.3e-6 / (collector(2.2e-6) / collector(2.5e-6)).ln();
    assert_close("tail time constant", tau, 150e-9, 1.5e-9);
}

/// The rated current flows at VCESAT whatever VCESAT and VTH are, and into
/// the collector.
#[test]
fn igbt_carries_its_rated_current_at_vcesat_for_every_setting() {
    for (settings, vcesat) in [
        ("VCESAT=0.6", 0.6),
        ("VCESAT=0.7", 0.7),
        ("VCESAT=3 VTH=14", 3.0),
        ("VCESAT=1.8 FTAIL=1", 1.8),
    ] {
        let deck = format!(
            "* igbt\nVG g 0 15\nV1 c 0 {vcesat}\nX1 c g 0 RSPICE_FN_IGBT {settings}\n.end\n"
        );
        let current = -op_currents(&deck, &["V1"])[0];
        assert!((current - 40.0).abs() < 0.2, "{settings}: {current} A");
    }
}

/// Each microstrip part beside its code model written straight on an A-card
/// with the same settings, none of them a default: the part passes every
/// setting through, so both solve to the same node voltages.
const MICROSTRIP_PAIRS: &str = "\
VS1 s1 0 AC 1 PULSE(0 1 1n 0.1n 0.1n 2n 10n)
RS1 s1 a1 50
X1 a1 0 b1 0 RSPICE_FN_MLIN L=25m W=0.6m ER=4.4 H=0.8m T=18u TAND=0.02 RHO=0.017u D=0.3u
+ SUBSTRATE=2 DISP=4
RL1 b1 0 75
VS2 s2 0 AC 1 PULSE(0 1 1n 0.1n 0.1n 2n 10n)
RS2 s2 a2 50
A2 %hd(a2 0) %hd(b2 0) %vd(a2 0) %vd(b2 0) ML2
.model ML2 mlin (l=25m w=0.6m er=4.4 h=0.8m t=18u tand=0.02 rho=0.017u d=0.3u
+ model=2 disp=4)
RL2 b2 0 75
VS3 s3 0 AC 1
RS3 s3 p13 50
X3 p13 p23 p33 p43 0 0 0 0 RSPICE_FN_CPMLIN L=30m W=0.5m S=0.3m ER=3.5 H=0.5m T=17u
+ TAND=0.003 RHO=0.02u D=0.2u SUBSTRATE=1 DISP=4
RA3 p23 0 50
RB3 p33 0 50
RC3 p43 0 50
VS4 s4 0 AC 1
RS4 s4 p14 50
A4 %hd(p14 0) %hd(p24 0) %hd(p34 0) %hd(p44 0) %vd(p14 0) %vd(p24 0) %vd(p34 0)
+ %vd(p44 0) CP4
.model CP4 cpmlin (l=30m w=0.5m s=0.3m er=3.5 h=0.5m t=17u tand=0.003 rho=0.02u
+ d=0.2u model=1 disp=4)
RA4 p24 0 50
RB4 p34 0 50
RC4 p44 0 50
VS5 s5 0 AC 1
RS5 s5 o5 50
X5 o5 0 RSPICE_FN_MSOPEN W=2m ER=6 H=0.6m T=30u SUBSTRATE=3
+ DISP=5 OPEN=2
VS6 s6 0 AC 1
RS6 s6 o6 50
A6 %gd(o6 0) MO6
.model MO6 msopen (w=2m er=6 h=0.6m t=30u tand=0.01 rho=0.03u d=0.1u model=3 disp=5
+ msopen_model=2)
.end
";

#[test]
fn microstrip_parts_are_their_code_models_with_every_setting_passed_through() {
    let netlist = parse(&format!("* microstrip parts\n{MICROSTRIP_PAIRS}"));
    let frequencies = [1e8, 1e9, 3e9];
    let results = Engine::default()
        .run_ac(&netlist, &frequencies)
        .unwrap_or_else(|error| panic!("AC solves: {error}"));
    for result in &results {
        let voltage = |node: &str| {
            let index = result
                .node_names
                .iter()
                .position(|name| name.eq_ignore_ascii_case(node))
                .unwrap_or_else(|| panic!("no node {node}"));
            result.voltages[index]
        };
        for (part, model) in [
            ("b1", "b2"),
            ("a1", "a2"),
            ("p23", "p24"),
            ("p33", "p34"),
            ("p43", "p44"),
            ("o5", "o6"),
        ] {
            let (part, model) = (voltage(part), voltage(model));
            assert!(
                (part - model).norm() <= 1e-12 * model.norm().max(1e-3),
                "{} Hz: the part {part} against its code model {model}",
                result.frequency
            );
        }
        // The settings matter: the line does not pass its source through.
        assert!((voltage("b1") - voltage("a1")).norm() > 1e-3);
    }
    // The model in time, through the part and straight.
    let tran = transient(
        &format!("* microstrip delay\n{MICROSTRIP_PAIRS}"),
        6e-9,
        10e-12,
    );
    let (part, model) = (waveform(&tran, "b1"), waveform(&tran, "b2"));
    for (index, (part, model)) in part.iter().zip(model).enumerate() {
        assert!(
            (part - model).abs() <= 1e-9,
            "t = {:e}: the part {part} against its code model {model}",
            tran.time[index]
        );
    }
}

/// Each overload limit clamps the drive, so it leaves the ripple of an output
/// in regulation alone: the rejection is PSRR at any load and any voltage
/// from IN to OUT, although the safe-area limit falls with that voltage.
#[test]
fn linear_regulator_rejects_ripple_by_its_setting_at_any_load_and_voltage() {
    let deck = "* linear regulator ripple rejection
V1 in1 0 13 AC 1
X1 in1 0 out1 RSPICE_FN_LINREG PSRR=80
R1 out1 0 5
V2 in2 0 20 AC 1
X2 in2 0 out2 RSPICE_FN_LINREG PSRR=80
R2 out2 0 10
.end
";
    let ac = Engine::default()
        .run_ac(&parse(deck), &[120.0])
        .expect("AC solves");
    for output in ["out1", "out2"] {
        let node = ac[0]
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case(output))
            .expect("the output is solved");
        let rejection = -20.0 * ac[0].voltages[node].norm().log10();
        assert_close(output, rejection, 80.0, 0.5);
    }
}

/// A supply net whose name starts with a digit feeds the parts and formulas
/// that read it, as one named by a letter does.
#[test]
fn a_supply_named_by_its_voltage_feeds_parts_and_formulas() {
    let deck = |supply: &str, logic: &str| {
        format!(
            "* supplies named by their voltage
V1 {supply} 0 5
X1 {supply} 0 out RSPICE_FN_LINREG VOUT=3.3
R1 out 0 100
V2 {logic} 0 3.3
B1 sum 0 V=V({logic})*2+V({supply},{logic})
R2 sum 0 1k
.end
"
        )
    };
    let named = op_voltages(&deck("5V!", "3V3"), &["out", "sum"]);
    assert_eq!(named, op_voltages(&deck("vdd", "vio"), &["out", "sum"]));
    assert_close("the formula", named[1], 2.0 * 3.3 + 1.7, 1e-9);
}

/// The short-circuit currents of the 5 V part at 10 V in and of the 12 V part
/// at 19 V in: the safe-area limit at the voltage across each.
#[test]
fn linear_regulator_carries_its_safe_area_limit_into_a_short() {
    let deck = "* shorted linear regulators
V1 in1 0 10
X1 in1 0 out1 RSPICE_FN_LINREG VOUT=5 ILIM=2.4 VHALF=22.5
VS1 out1 0 0
V2 in2 0 19
X2 in2 0 out2 RSPICE_FN_LINREG VOUT=12 ILIM=2.4 VHALF=22.5
VS2 out2 0 0
.end
";
    let currents = op_currents(deck, &["VS1", "VS2"]);
    assert_close("5 V part", currents[0], 2.2, 0.05);
    assert_close("12 V part", currents[1], 1.5, 0.05);
}

/// What a named adjustable regulator gives beyond the part's own settings.
const NAMED_REGULATOR: &str = "GLL=6m VLL=0.67 VBON=0.98 KMIN=50m KF=0.517 VB=85.9m VFE=0.2115 \
     FFE=15.67Meg TFE=274n VBACK=0.65 RADJ=50";

/// A limit that falls with the voltage from IN to OUT gives a load drawn as a
/// current source a second solution, with the output pulled far below ground.
/// Newton approaches the regulated one by a factor of e an iteration, and
/// giving up on it there started GMIN stepping, which ended in the other.
#[test]
fn a_regulator_in_dropout_starts_at_its_output_with_a_current_source_load() {
    for (settings, output, input, load) in [
        ("GLL=6m VLL=0.67 VBON=0.98 KMIN=50m", 30.0, 32.0, 1.3),
        ("KF=0.5 VB=86m", 24.0, 26.1, 1.5),
        (NAMED_REGULATOR, 24.0, 26.1, 1.5),
        (NAMED_REGULATOR, 5.0, 7.1, 1.5),
    ] {
        let lower = (output - 1.25) / (1.25 / 240.0 + 50e-6);
        let deck = format!(
            "* adjustable regulator in dropout
VI i 0 {input}
X1 i a o RSPICE_FN_LINREG TYPE=1 IOUT=1.5 VDO=2.25 VDOL=1.52 ILIM=2.35 VHALF=23.4 {settings}
RA o a 240
RB a 0 {lower:.6}
IL o 0 {load}
.op
.end
"
        );
        let solved = op_voltages(&deck, &["o"])[0];
        assert!(
            (output - 0.5..output).contains(&solved),
            "{output} V part: {solved} V"
        );
    }
}

/// While IN is too low OUT falls and the drive is brought back to just short of
/// where the pass transistor starts. Brought back further it would lift the
/// output of a small capacitor by a volt when IN returns.
#[test]
fn a_regulator_comes_back_from_a_short_dip_of_its_input_at_its_voltage() {
    let deck = format!(
        "* adjustable regulator, 5 V, 5 mA, a dip of 20 us
VI i 0 PWL(0 15 0.2m 15 0.201m 3 0.221m 3 0.222m 15)
X1 i a o RSPICE_FN_LINREG TYPE=1 IOUT=1.5 VDO=2.25 VDOL=1.52 ILIM=2.35 VHALF=23.4
+ {NAMED_REGULATOR}
RA o a 240
RB a 0 712
RL o 0 1k
RC o c 10m
CO c 0 0.1u
.end
"
    );
    let tran = transient(&deck, 0.5e-3, 0.1e-6);
    let output = waveform(&tran, "o");
    let before = value_at(&tran.time, output, 0.19e-3);
    let (lowest, highest) = (tran.time.iter().zip(output))
        .filter(|(time, _)| **time > 0.2e-3)
        .fold((f64::MAX, f64::MIN), |(low, high), (_, volts)| {
            (low.min(*volts), high.max(*volts))
        });
    assert!(lowest < before - 1.0, "the dip reaches OUT: {lowest} V");
    assert!(highest < before + 0.05, "{highest} V after {before} V");
}

/// With IN at ground a voltage on OUT drives the junction back to IN, and with
/// OUT shorted one on ADJ drives the path from ADJ to OUT.
#[test]
fn a_regulator_carries_current_back_from_its_output_and_from_adj_to_it() {
    let deck = |settings: &str| {
        format!(
            "* currents that flow the other way
VI1 i1 0 0
X1 i1 0 o1 RSPICE_FN_LINREG TYPE=1 IOUT=1.5 {settings}
VO o1 0 0.83
VI2 i2 0 0
X2 i2 a2 0 RSPICE_FN_LINREG TYPE=1 IOUT=1.5 {settings}
VA a2 0 5
.end
"
        )
    };
    let [back, adj] = op_currents(&deck(NAMED_REGULATOR), &["VO", "VA"])[..] else {
        panic!("two currents");
    };
    assert_close("OUT to IN", back, -20.0 * 1.5 * 0.18 * 0.18, 0.02);
    assert_close("ADJ to OUT", adj, -(5.0 - 0.65) / 50.0, 1e-3);
    for current in op_currents(&deck(""), &["VO", "VA"]) {
        assert!(current.abs() < 5e-3, "off by default: {current} A");
    }
}

#[test]
fn an_unpowered_amplifier_or_timer_draws_no_quiescent_current() {
    // Each part's supply pin hangs on 1 MOhm to 5 V. Its quiescent current
    // falls with the voltage it finds there and never turns the pin negative.
    let deck = "* parts behind a supply that cannot feed them
VS s 0 5
R1 s v1 1Meg
X1 0 0 v1 0 o1 RSPICE_FN_OPAMP
R2 s v2 1Meg
X2 0 0 v2 0 o2 RSPICE_FN_COMPARATOR
R3 s v3 1Meg
X3 0 0 0 v3 0 o3 RSPICE_FN_OTA
R4 s v4 1Meg
X4 0 0 v4 o4 d4 c4 v4 0 RSPICE_FN_555
.end
";
    for (pin, voltage) in ["v1", "v2", "v3", "v4"]
        .iter()
        .zip(op_voltages(deck, &["v1", "v2", "v3", "v4"]))
    {
        assert!((-1e-3..5.0).contains(&voltage), "{pin} at {voltage} V");
    }
    // Nor does the unpowered transconductance amplifier hold its output.
    let deck = "* a voltage on the output of an unpowered amplifier
VP vp 0 0
VO o 0 1
X1 0 0 0 vp 0 o RSPICE_FN_OTA
.end
";
    let current = op_currents(deck, &["VO"])[0];
    assert!(current.abs() < 1e-6, "{current} A");
}

#[test]
fn op_amp_of_low_gain_reaches_its_gain_times_the_input() {
    // The slew limit bounds how fast the output moves, not where it stops.
    let deck = "* op-amp, open loop
VP vp 0 15
VN vn 0 -15
VI in 0 1
X1 in 0 vp vn out RSPICE_FN_OPAMP AVOL=10
.end
";
    assert_close("AVOL=10", op_voltages(deck, &["out"])[0], 10.0, 1e-3);
}

#[test]
fn ota_near_its_lower_supply_pin_drives_no_more_than_its_law() {
    // On a single supply the output starts below V- + HEADROOM. It gives the
    // pair's current there and is not pulled up to the limit.
    let deck = "* ota on one supply, loaded to ground
VP vp 0 12
RB vp iabc 10k
VI in 0 20m
X1 in 0 iabc vp 0 out RSPICE_FN_OTA
RL out 0 1k
.end
";
    let bias = (12.0 - 0.65) / (10e3 + 10.0);
    let load = 1.0 / (1e-3 + 1e-7);
    let expected = bias * (20e-3 / 51.7e-3f64).tanh() * load;
    assert_close("out", op_voltages(deck, &["out"])[0], expected, 1e-5);
}

#[test]
fn timer_555_runs_with_its_discharge_pin_open_and_rests_low_in_reset() {
    // The output charges and discharges the capacitor: half the time each.
    let deck = "* 555 with DIS open
VCC vcc 0 5
X1 c c vcc out dis ctl vcc 0 RSPICE_FN_555 DROP=0
R1 out c 10k
C1 c 0 10n
CC ctl 0 10n
.ic V(c)=0
.end
";
    let tran = transient(deck, 1e-3, 1e-6);
    let c = waveform(&tran, "c");
    let falls = (1..c.len())
        .filter(|&i| c[i - 1] >= 2.5 && c[i] < 2.5)
        .map(|i| tran.time[i])
        .collect::<Vec<_>>();
    assert!(falls.len() >= 5, "{falls:?}");
    let period = (falls[4] - falls[1]) / 3.0;
    let expected = 2.0 * 100e-6 * 2.0f64.ln();
    assert_close("period", period, expected, 0.02 * expected);

    let reset = "* 555 held in reset
VCC vcc 0 5
X1 thr thr 0 out dis ctl vcc 0 RSPICE_FN_555
VT thr 0 0
RL out 0 10k
.end
";
    assert_close("reset", op_voltages(reset, &["out"])[0], 0.0, 1e-6);
    let unpowered = reset.replace("VCC vcc 0 5", "VCC vcc 0 0");
    assert_close("unpowered", op_voltages(&unpowered, &["out"])[0], 0.0, 1e-6);
}

#[test]
fn sample_and_hold_rises_at_a_negative_droop_and_tracks_in_an_operating_point() {
    let deck = |droop: f64| {
        format!(
            "* droop
VI i 0 2
VS s 0 PULSE(5 0 1m 1n 1n 8m 10m)
X1 i s o RSPICE_FN_SAMPLEHOLD DROOP={droop}
.end
"
        )
    };
    for droop in [-100.0, 1000.0] {
        let tran = transient(&deck(droop), 8.9e-3, 50e-6);
        let held = value_at(&tran.time, waveform(&tran, "o"), 8.5e-3);
        let expected = 2.0 - droop * 7.5e-3;
        assert_close("held", held, expected, 1e-4 * droop.abs() * 7.5e-3);
    }
    let sampling = "* sampling
VI i 0 1.5
VS s 0 5
X1 i s o RSPICE_FN_SAMPLEHOLD VOS=0.1
.end
";
    assert_close("tracking", op_voltages(sampling, &["o"])[0], 1.6, 1e-6);
}

#[test]
fn an_oscillator_or_sampler_controlled_from_ground_reads_zero_volts() {
    let deck = "* controls on ground
VI i 0 2
X1 0 s q t RSPICE_FN_VCO
X2 i 0 o RSPICE_FN_SAMPLEHOLD
.end
";
    let tran = transient(deck, 0.6e-3, 1e-6);
    // F0 is 1 kHz, and the sampler has sampled nothing.
    let sine = value_at(&tran.time, waveform(&tran, "s"), 0.3e-3);
    assert_close("sine", sine, (0.6 * std::f64::consts::PI).sin(), 1e-3);
    assert_close(
        "held",
        value_at(&tran.time, waveform(&tran, "o"), 0.5e-3),
        0.0,
        1e-6,
    );
}

/// A gate driver switching its high side at 1 us, on fixed supplies.
fn gate_driver(settings: &str) -> String {
    format!(
        "* gate driver
VB hb hs 12
VHS hs 0 0
VHI hi 0 PULSE(0 5 1u 1p 1p 2u 10u)
VLI li 0 0
VDD vdd 0 12
X1 hi li vdd 0 hb ho hs lo RSPICE_FN_GATEDRV {settings}
CH ho hs 1p
CL lo 0 1p
.end
"
    )
}

#[test]
fn gate_driver_output_follows_its_input_after_its_propagation_delay() {
    for (settings, delay) in [
        ("TPD=100n", 100e-9),
        ("TPD=20n", 20e-9),
        ("TPD=20n RSRC=0 RSNK=0", 20e-9),
        ("TPD=20n UVON=0 UVBON=0", 20e-9),
    ] {
        let tran = transient(&gate_driver(settings), 3.5e-6, 5e-9);
        let out = waveform(&tran, "ho");
        let on = rising_crossing(&tran.time, out, 6.0) - 1e-6;
        let off = falling_crossing(&tran.time, out, 6.0) - 3e-6;
        assert_close(settings, on, delay, 2.5e-9);
        assert_close(settings, off, delay, 2.5e-9);
    }
}

#[test]
fn gate_driver_draws_its_quiescent_current_with_an_output_high() {
    let deck = "* high side on
VDD vdd 0 12
VB hb 0 12
VHI hi 0 5
VLI li 0 0
X1 hi li vdd 0 hb ho 0 lo RSPICE_FN_GATEDRV
.end
";
    // IQB is 65 uA; the output stage leaks through 100 Mohm.
    assert_close("HB", op_currents(deck, &["VB"])[0], -65e-6, 0.3e-6);
}

#[test]
fn shunt_regulator_carries_no_more_than_its_largest_current() {
    for bandwidth in ["2Meg", "30Meg", "100Meg"] {
        let deck = format!(
            "* reference far above its threshold
VK k 0 5
VR r 0 12
X1 k r 0 RSPICE_FN_SHUNTREG GBW={bandwidth}
.end
"
        );
        assert_close(bandwidth, op_currents(&deck, &["VK"])[0], -0.1, 1e-4);
    }
}

#[test]
fn protection_sensor_and_passive_parts_take_a_setting_at_its_limit() {
    for (part, settings, expected) in [
        // 10 kohm, whole on one side of the wiper.
        ("POT", "POS=1.5", 1e-3),
        ("POT", "POS=-0.5", 1e-3),
        // 10 kohm at 25 C, without self-heating at the 27 C of the run.
        ("THERMISTOR", "DISS=0", 1.0929e-3),
    ] {
        let pins = if part == "POT" { "a w 0" } else { "a 0" };
        let deck = format!("* limit\nV1 a 0 10\nX1 {pins} RSPICE_FN_{part} {settings}\n.end\n");
        let current = -op_currents(&deck, &["V1"])[0];
        assert_close(settings, current, expected, 2e-3 * expected);
    }
    let regulator = "* no slope resistance
VB b 0 12
RS b k 1k
R1 k r 10k
R2 r 0 10k
X1 k r 0 RSPICE_FN_SHUNTREG ZKA=0
.end
";
    assert_close("ZKA=0", op_voltages(regulator, &["k"])[0], 5.0, 0.01);
    // A drop-out voltage above the pull-in voltage counts as equal to it.
    let relay = "* thresholds out of order
V1 a 0 5
X1 a 0 com no nc RSPICE_FN_RELAY VPULLIN=1
VC com 0 1
R1 no 0 1k
R2 nc 0 1k
.end
";
    assert_close("NO closed", op_voltages(relay, &["no"])[0], 1.0, 1e-3);
}

#[test]
fn crystal_resonates_with_its_settings_at_zero() {
    for settings in ["C1=0", "OVERTONE=0", "Q=10k ESR=0"] {
        let impedance = crystal_impedance(settings, &[10e6]);
        assert!(impedance[0].is_finite(), "{settings}: {impedance:?}");
    }
}
