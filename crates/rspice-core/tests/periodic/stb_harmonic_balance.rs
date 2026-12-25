//! Loop gain around a harmonic-balance steady state, `.STB ... FROM=HB`, held
//! to what it must reduce to and what it must equal: `.STB`'s loop gain when
//! nothing drives the steady state; a departure from it that grows as the
//! square of a small drive; the closed form of a loop pumped through an ideal
//! multiplier; and, as a check on the steady state rather than the solve, the
//! same loop carried by shooting.

use num_complex::Complex64;
use rspice_core::ResourceLimits;
use rspice_core::abort_signal::NoAbort;
use rspice_core::analysis::harmonic_balance::HbConfig;
use rspice_core::analysis::pss::PssConfig;
use rspice_core::analysis::stb::{CrossoverMargin, StbConfig, StbSweepType};
use rspice_core::engine::{Engine, HbAnalysisResult, SimulationError, StbAnalysisResult};
use rspice_core::execution::{AnalysisKind, DeckPlan};
use rspice_core::netlist::{AnalysisCommand, Netlist, StbCarrier, StbLoopMode};
use std::f64::consts::PI;

const F0: f64 = 1.0e6;

/// Tight enough that neither operating point's own convergence shows, and
/// that the solve window settles to the same precision.
const TIGHT: &str = ".options reltol=1e-10 vntol=1e-12 abstol=1e-15\n";

fn deck(body: &str) -> Netlist {
    Netlist::parse(&format!("{body}{TIGHT}.end\n")).expect("deck parses")
}

fn steady_state(netlist: &Netlist, harmonics: usize) -> HbAnalysisResult {
    Engine::default()
        .run_hb(
            netlist,
            HbConfig::new(F0)
                .with_harmonics(harmonics)
                .with_tolerance(1e-10),
        )
        .expect("harmonic balance solves")
}

fn try_around(
    netlist: &Netlist,
    carrier: &HbAnalysisResult,
    config: StbConfig,
) -> Result<StbAnalysisResult, SimulationError> {
    Engine::default().run_stb_from_hb_with_abort(
        netlist,
        config,
        &carrier.operating_point,
        &NoAbort,
    )
}

/// The run-log lines that say how wide a window a loop-gain solve took.
fn solved_windows<T>(run: impl FnOnce() -> T) -> (T, Vec<String>) {
    let (result, lines) = crate::log_capture::lines_logged(log::LevelFilter::Info, run);
    let solved = lines
        .into_iter()
        .filter(|line| line.starts_with("STB solved"))
        .collect();
    (result, solved)
}

/// The loop gain around the steady state, and the run-log line that says how
/// wide a window its solve took when it took more than sideband 0.
fn around(
    netlist: &Netlist,
    carrier: &HbAnalysisResult,
    config: StbConfig,
) -> (StbAnalysisResult, Vec<String>) {
    solved_windows(|| {
        try_around(netlist, carrier, config).expect("loop gain around the steady state")
    })
}

fn at_bias(netlist: &Netlist, config: StbConfig) -> StbAnalysisResult {
    Engine::default()
        .run_stb(netlist, config)
        .expect(".STB measures the loop at the operating point")
}

fn sweep(start: f64, stop: f64, per_decade: usize, probe: &str) -> StbConfig {
    StbConfig::new()
        .with_sweep(start, stop, per_decade)
        .with_sweep_type(StbSweepType::Decade)
        .with_probe(probe)
}

fn relative(actual: Complex64, expected: Complex64) -> f64 {
    (actual - expected).norm() / expected.norm()
}

/// The largest relative difference between two sweeps' loop gains, their DC
/// loop gains included, after checking they swept the same frequencies.
fn largest_difference(actual: &StbAnalysisResult, expected: &StbAnalysisResult) -> f64 {
    assert_eq!(actual.frequencies, expected.frequencies);
    let dc = match (
        actual.result.margins.dc_loop_gain,
        expected.result.margins.dc_loop_gain,
    ) {
        (Some(actual), Some(expected)) => relative(actual, expected),
        (actual, expected) => panic!("DC loop gain {actual:?} against {expected:?}"),
    };
    actual
        .loop_gains
        .iter()
        .zip(&expected.loop_gains)
        .map(|(&actual, &expected)| relative(actual, expected))
        .fold(dc, f64::max)
}

/// How far apart two margins are, and their crossovers relative to
/// `expected`'s, or nothing when both are absent.
fn margin_difference(
    actual: Option<CrossoverMargin>,
    expected: Option<CrossoverMargin>,
    what: &str,
) -> (f64, f64) {
    match (actual, expected) {
        (None, None) => (0.0, 0.0),
        (Some(actual), Some(expected)) => (
            (actual.value - expected.value).abs(),
            (actual.frequency - expected.frequency).abs() / expected.frequency,
        ),
        (actual, expected) => panic!("{what}: {actual:?} against {expected:?}"),
    }
}

/// `actual` reads `expected`'s loop at every frequency and DC within
/// `tolerance`, and its margins at the same crossovers: within `margin`
/// degrees of phase margin and dB of gain margin, and within `tolerance` of
/// each crossover's frequency.
fn assert_same_loop(
    actual: &StbAnalysisResult,
    expected: &StbAnalysisResult,
    tolerance: f64,
    margin: f64,
    what: &str,
) {
    let gain = largest_difference(actual, expected);
    let margins = &actual.result.margins;
    let reference = &expected.result.margins;
    let (phase, phase_crossover) =
        margin_difference(margins.phase_margin, reference.phase_margin, what);
    let (gain_margin, gain_crossover) =
        margin_difference(margins.gain_margin, reference.gain_margin, what);
    assert!(
        gain <= tolerance,
        "{what}: loop gain differs by {gain:e} relative"
    );
    assert!(
        phase <= margin && gain_margin <= margin,
        "{what}: phase margins {phase:e} degrees, gain margins {gain_margin:e} dB apart"
    );
    assert!(
        phase_crossover <= tolerance && gain_crossover <= tolerance,
        "{what}: crossovers {phase_crossover:e} and {gain_crossover:e} apart"
    );
    assert_eq!(margins.num_crossovers, reference.num_crossovers, "{what}");
    assert!(
        actual.result.warnings.is_empty(),
        "{what}: {:?}",
        actual.result.warnings
    );
}

/// A two-stage transconductance amplifier, Miller compensated, in unity
/// feedback through its probe. `{drive}` is its input tone's amplitude.
const TRANSCONDUCTANCE_AMPLIFIER: &str = "* two-stage transconductance amplifier\n\
     vin in 0 sin(0 {drive} 1meg)\n\
     g1 0 n1 fb in 1m\nr1 n1 0 1meg\nc1 n1 0 0.2p\n\
     cc n1 out 2p\n\
     g2 out 0 n1 0 10m\nr2 out 0 10k\ncl out 0 10p\n\
     vprobe out fb 0\n";

/// The same amplifier in level-1 transistors: an NMOS pair into a PMOS
/// mirror, a PMOS common-source second stage, unity feedback. Harmonic
/// balance and the operating point both load the deck's GMIN beside every
/// junction, so their loops agree though GMIN moves each by a few parts in a
/// million.
const CMOS_AMPLIFIER: &str = "* two-stage CMOS amplifier\n\
     vdd vdd 0 dc 3\nvin in 0 sin(1.5 {drive} 1meg)\nitail tail 0 dc 20u\n\
     m1 d1 fb tail 0 nm w=10u l=1u\nm2 n1 in tail 0 nm w=10u l=1u\n\
     m3 d1 d1 vdd vdd pm w=20u l=1u\nm4 n1 d1 vdd vdd pm w=20u l=1u\n\
     m5 out n1 vdd vdd pm w=40u l=1u\nrl out 0 20k\n\
     cc n1 out 2p\ncl out 0 1p\n\
     vprobe out fb 0\n\
     .model nm nmos level=1 vto=0.6 kp=100u lambda=0.05 cgso=1e-10 cgdo=1e-10 \
     cbd=10f cbs=10f\n\
     .model pm pmos level=1 vto=-0.6 kp=40u lambda=0.05 cgso=1e-10 cgdo=1e-10 \
     cbd=10f cbs=10f\n";

fn amplifier(template: &str, drive: f64) -> Netlist {
    deck(&template.replace("{drive}", &drive.to_string()))
}

/// With its steady state at rest the circuit is time-invariant: sideband 0 is
/// coupled to no other, so the loop around the steady state is the loop at
/// the operating point, and only sideband 0 is solved.
#[test]
fn at_rest_a_linear_loop_is_the_operating_point_loop() {
    let netlist = amplifier(TRANSCONDUCTANCE_AMPLIFIER, 0.0);
    let config = sweep(10.0, 1.0e9, 10, "vprobe");
    let (result, solved) = around(&netlist, &steady_state(&netlist, 8), config.clone());
    assert_same_loop(
        &result,
        &at_bias(&netlist, config),
        1e-9,
        1e-9,
        "two-stage transconductance amplifier",
    );
    let margins = &result.result.margins;
    assert!(
        margins.phase_margin.is_some() && margins.gain_margin.is_some(),
        "the loop crosses unity and -180 degrees in the sweep: {margins:?}"
    );
    assert!(solved.is_empty(), "nothing is pumped: {solved:?}");
}

/// The transistor amplifier's steady state at rest is its operating point
/// reached by harmonic balance's Newton rather than the DC solve's, so the
/// two loops agree to the precision both bias solves reach.
#[test]
fn at_rest_a_transistor_loop_is_the_operating_point_loop() {
    let netlist = amplifier(CMOS_AMPLIFIER, 0.0);
    let config = sweep(10.0, 1.0e9, 10, "vprobe");
    let (result, solved) = around(&netlist, &steady_state(&netlist, 8), config.clone());
    assert_same_loop(
        &result,
        &at_bias(&netlist, config),
        1e-7,
        1e-6,
        "two-stage CMOS amplifier",
    );
    let margins = &result.result.margins;
    assert!(
        margins.phase_margin.is_some() && margins.gain_margin.is_some(),
        "the loop crosses unity and -180 degrees in the sweep: {margins:?}"
    );
    assert!(solved.is_empty(), "nothing is pumped: {solved:?}");
}

/// Shifting a steady state by half a period changes the sign of its drive and
/// leaves the loop gain at sideband 0 as it was, so the loop gain is even in
/// the drive: a small drive moves it from the operating-point loop by the
/// square of its amplitude, and half the drive by a quarter as much.
#[test]
fn a_small_drive_moves_the_loop_gain_by_the_square_of_its_amplitude() {
    let config = sweep(10.0, 1.0e9, 10, "vprobe");
    let reference = at_bias(&amplifier(CMOS_AMPLIFIER, 0.0), config.clone());
    let departure = |drive: f64| {
        let netlist = amplifier(CMOS_AMPLIFIER, drive);
        let (result, _) = around(&netlist, &steady_state(&netlist, 32), config.clone());
        assert!(
            result.result.warnings.is_empty(),
            "{:?}",
            result.result.warnings
        );
        assert_eq!(result.frequencies, reference.frequencies);
        result
            .loop_gains
            .iter()
            .zip(&reference.loop_gains)
            .map(|(&driven, &at_bias)| (driven - at_bias).norm())
            .collect::<Vec<_>>()
    };
    let full = departure(20e-3);
    let half = departure(10e-3);
    for (((frequency, gain), full), half) in reference
        .frequencies
        .iter()
        .zip(&reference.loop_gains)
        .zip(&full)
        .zip(&half)
    {
        // Far above the bias solves' own agreement, so the departure is the
        // drive's and not theirs.
        assert!(
            half / gain.norm() > 1e-6,
            "at {frequency:e} Hz the drive barely moves the loop: {half:e}"
        );
        let ratio = full / half;
        assert!(
            (ratio - 4.0).abs() <= 0.04,
            "at {frequency:e} Hz the departure grew {ratio} times for twice the drive \
             ({full:e} against {half:e})"
        );
    }
}

/// `V(m) = V(lo)*V(x)` with `V(lo) = 1 + 0.5*sin(w0*t)`, through a 1 kHz RC
/// pole and an inverting gain of 100 back to the probe.
const MULTIPLIER_LOOP: &str = "* loop through a pumped multiplier\n\
     vlo lo 0 sin(1 0.5 1meg)\n\
     b1 m 0 v=v(lo)*v(x)\n\
     r1 m c 1k\nc1 c 0 159.15494309189535n\n\
     e1 eo 0 c 0 -100\n\
     vprobe eo x 0\n";

/// The multiplier loop's gain at `offset`, closed form. The loop maps the
/// probe's sideband `m` into sideband `k` as `-L[k][m]`, with
/// `L[k][m] = 100*H(offset + k*f0)*M[k-m]`, `H` the RC pole and
/// `M[0] = 1`, `M[1] = 0.5/(2j)`, `M[-1] = -0.5/(2j)` the pump. Broken at
/// sideband 0 and closed at every other, the return ratio is
/// `L00 - L0K (I + LKK)^-1 LK0`. `LKK` is tridiagonal and splits at
/// sideband 0 into the sidebands above and below, so each half's corner of
/// `(I + LKK)^-1` is a continued fraction, here 200 sidebands deep.
fn multiplier_loop_gain(offset: f64) -> Complex64 {
    let pole = 1.0 / (2.0 * PI * 1.0e3 * 159.154_943_091_895_35e-9);
    let one = Complex64::new(1.0, 0.0);
    let gain = |k: i64| 100.0 * one / Complex64::new(1.0, (offset + k as f64 * F0) / pole);
    let pump = |shift: i64| match shift {
        0 => one,
        1 => Complex64::new(0.0, -0.25),
        -1 => Complex64::new(0.0, 0.25),
        _ => Complex64::new(0.0, 0.0),
    };
    let corner = |direction: i64| {
        const DEPTH: i64 = 200;
        let mut pivot = one + gain(direction * DEPTH);
        for level in (1..DEPTH).rev() {
            let (k, next) = (direction * level, direction * (level + 1));
            let coupling = gain(k) * pump(k - next) * gain(next) * pump(next - k);
            pivot = one + gain(k) - coupling / pivot;
        }
        one / pivot
    };
    let through = |direction: i64| {
        gain(0) * pump(-direction) * corner(direction) * gain(direction) * pump(direction)
    };
    gain(0) - through(1) - through(-1)
}

/// The closed form's unity crossover, by bisection on a log frequency, and
/// its phase margin.
fn multiplier_phase_margin() -> CrossoverMargin {
    let (mut low, mut high) = (1.0e4_f64.ln(), 1.0e6_f64.ln());
    for _ in 0..200 {
        let middle = 0.5 * (low + high);
        if multiplier_loop_gain(middle.exp()).norm() > 1.0 {
            low = middle;
        } else {
            high = middle;
        }
    }
    let frequency = (0.5 * (low + high)).exp();
    CrossoverMargin {
        value: 180.0 + multiplier_loop_gain(frequency).arg().to_degrees(),
        frequency,
    }
}

/// The pump couples each sideband to its neighbours only, so the loop gain
/// settles well inside the 32 harmonics the steady state holds; one
/// conversion step on each side, the window PAC would solve, is off by
/// parts in ten thousand.
#[test]
fn a_loop_pumped_through_a_multiplier_reads_its_closed_form() {
    let netlist = deck(MULTIPLIER_LOOP);
    let (result, solved) = around(
        &netlist,
        &steady_state(&netlist, 32),
        sweep(10.0, 1.0e6, 50, "vprobe"),
    );
    let largest = result
        .frequencies
        .iter()
        .zip(&result.loop_gains)
        .map(|(&offset, &gain)| relative(gain, multiplier_loop_gain(offset)))
        .fold(0.0, f64::max);
    assert!(largest <= 1e-9, "relative error {largest:e}");
    let dc = result.result.margins.dc_loop_gain.expect("a DC loop gain");
    assert!(relative(dc, multiplier_loop_gain(0.0)) <= 1e-9, "DC {dc}");
    let conversion = relative(
        multiplier_loop_gain(1.0e4),
        100.0 / Complex64::new(1.0, 10.0),
    );
    assert!(
        conversion > 5e-4,
        "the pump moves the loop measurably: {conversion:e}"
    );

    let oracle = multiplier_phase_margin();
    let margin = result.result.margins.phase_margin.expect("a crossover");
    assert!(
        (margin.value - oracle.value).abs() <= 1e-3
            && (margin.frequency / oracle.frequency - 1.0).abs() <= 1e-6,
        "phase margin {margin:?}, closed form {oracle:?}"
    );
    assert!(result.result.margins.gain_margin.is_none());
    assert!(
        result.result.warnings.is_empty(),
        "{:?}",
        result.result.warnings
    );
    assert_eq!(
        solved,
        [
            "STB solved sidebands -8 to 8 of the 1e6 Hz steady state, the widest any \
          frequency needed, to read its loop gain at sideband 0."
        ]
    );
}

/// sin^4 and sin²/2 cancel at DC in both the zero and +/-1 windows. The
/// return via +/-2 only appears when the intermediate stages can use it.
#[test]
fn an_intermediate_mixer_can_return_after_two_apparently_equal_loop_gains() {
    let netlist = deck(
        "* delayed return through a mixer chain\nvlo lo 0 sin(0 1 1meg)\n\
         b1 a 0 v=v(lo)*v(x)\nb2 b 0 v=v(lo)*v(a)\nb3 c 0 v=v(lo)*v(b)\n\
         b4 eo 0 v=-0.5*v(x)-0.1*(v(lo)*v(c)-0.5*v(b))\nvprobe eo x 0\n",
    );
    let (result, _) = around(
        &netlist,
        &steady_state(&netlist, 32),
        sweep(1e3, 1e4, 2, "vprobe"),
    );
    // In this memoryless loop the closed-loop sensitivity is 1/(1+L(t)).
    // Opening the probe at sideband zero reads 1/mean(sensitivity) - 1.
    let sum = (0..4096)
        .map(|n| {
            let s = (2.0 * PI * f64::from(n) / 4096.0).sin();
            1.0 / (1.5 + 0.1 * (s.powi(4) - 0.5 * s.powi(2)))
        })
        .sum::<f64>();
    let reference = 4096.0 / sum - 1.0;
    assert!((reference - 0.5).abs() > 0.01);
    for gain in result.loop_gains {
        assert!((gain - reference).norm() < 1e-9, "{gain} vs {reference}");
    }
}

/// On the centre excitation, multiplication by sin² has eigenvalues
/// {1/2} through ±1 and {0, 3/4} through ±2. The polynomial below vanishes
/// on both windows. Even after two pumped solves agree, a further mixer
/// can still return a significant signal at the default tolerances.
#[test]
fn two_equal_pumped_windows_still_need_quiet_intermediate_sidebands() {
    let netlist = Netlist::parse(
        "* delayed return beyond two pumped windows\nvlo lo 0 sin(0 1 1meg)\n\
         b1 a 0 v=v(lo)*v(x)\nb2 b 0 v=v(lo)*v(a)\nb3 c 0 v=v(lo)*v(b)\n\
         b4 d 0 v=v(lo)*v(c)\nb5 e 0 v=v(lo)*v(d)\n\
         b6 eo 0 v=-0.5*v(x)-0.4*(v(lo)*v(e)-1.25*v(d)+0.375*v(b))\n\
         vprobe eo x 0\n.end\n",
    )
    .unwrap();
    let (result, _) = around(
        &netlist,
        &steady_state(&netlist, 32),
        sweep(1e3, 1e4, 2, "vprobe"),
    );
    let inverse = (0..4096)
        .map(|n| {
            let x = (2.0 * PI * f64::from(n) / 4096.0).sin().powi(2);
            1.0 / (1.5 + 0.4 * x * (x - 0.5) * (x - 0.75))
        })
        .sum::<f64>();
    let reference = 4096.0 / inverse - 1.0;
    assert!((reference - 0.5).abs() > 0.01);
    for gain in result.loop_gains {
        assert!((gain - reference).norm() < 1e-5, "{gain} vs {reference}");
    }
}

/// Labelled for what it checks. A shooting steady state is projected onto the
/// same spectral basis and solved by the same system, so agreement here says
/// the two steady states carry the loop alike, not that the solve is right;
/// the at-rest and closed-form cases check the solve. It runs at the default
/// tolerances, under which shooting's transient runs.
#[test]
fn steady_state_comparison_shooting_and_harmonic_balance_carry_a_loop_alike() {
    let netlist = Netlist::parse(&format!(
        "{}.end\n",
        CMOS_AMPLIFIER.replace("{drive}", "0.3")
    ))
    .expect("deck parses");
    let config = sweep(1.0e3, 1.0e8, 5, "vprobe");
    let engine = Engine::default();
    let (balanced, balanced_window) = around(&netlist, &steady_state(&netlist, 64), config.clone());
    let shooting = engine
        .run_pss_operating_point_with_abort(
            &netlist,
            PssConfig::new(F0)
                .with_points_per_period(512)
                .with_tolerance(1e-9),
            &NoAbort,
        )
        .expect("shooting solves");
    let (shot, shot_window) = solved_windows(|| {
        engine
            .run_stb_from_pss_with_abort(&netlist, config.clone(), &shooting, &NoAbort)
            .expect("loop gain around the shooting steady state")
    });
    assert!(
        largest_difference(&balanced, &at_bias(&netlist, config)) > 1e-3,
        "the drive moves the loop measurably"
    );
    assert_same_loop(
        &shot,
        &balanced,
        1e-6,
        1e-4,
        "shooting against harmonic balance",
    );
    assert_eq!(
        shot_window, balanced_window,
        "the two steady states pump the loop alike"
    );
}

/// The fully differential amplifier of the `.STB` pair tests, beside a tone
/// at rest.
const FULLY_DIFFERENTIAL: &str = "* fully differential amplifier beside a tone at rest\n\
     vlo lo 0 sin(0 0 1meg)\nrlo lo 0 1k\n\
     G1 outp 0 inp inn 1m\nG2 outn 0 inn inp 1m\n\
     RLP outp 0 100k\nCLP outp 0 1p\nRLN outn 0 100k\nCLN outn 0 1p\n\
     RFP fp inp 10k\nRFN fn inn 10k\nRINP inp 0 10k\nRINN inn 0 10k\n\
     RSP fp cm 100k\nRSN fn cm 100k\nCSP fp cm 0.2p\nCSN fn cm 0.2p\n\
     GCP outp 0 cm 0 2m\nGCN outn 0 cm 0 2m\n\
     VDM_P outp fp 0\nVDM_N outn fn 0\n";

#[test]
fn at_rest_a_probe_pair_reads_the_operating_point_pair() {
    let netlist = deck(FULLY_DIFFERENTIAL);
    let carrier = steady_state(&netlist, 8);
    for mode in [StbLoopMode::Differential, StbLoopMode::CommonMode] {
        let config = sweep(1.0e3, 1.0e9, 10, "VDM_P").with_probe_pair("VDM_N", mode);
        let (result, _) = around(&netlist, &carrier, config.clone());
        assert_same_loop(
            &result,
            &at_bias(&netlist, config),
            1e-9,
            1e-9,
            &format!("{mode:?} loop"),
        );
    }
}

/// A probe in a branch that closes no loop measures a loop gain of zero, and
/// no margin read off the rounding its solves leave, as at the operating
/// point. The second branch hangs off the multiplier's output, which the
/// pump drives, so its probe is solved with the pumped sidebands coupled.
#[test]
fn a_probe_that_closes_no_loop_reads_none_as_the_operating_point_loop_does() {
    for (body, harmonics) in [
        (
            "* a probe in an open branch\nvin in 0 sin(0 0 1meg)\n\
             r1 in a 1k\nvprobe a b 0\nr2 b 0 1k\nc2 b 0 1n\n"
                .to_string(),
            8,
        ),
        (
            format!("{MULTIPLIER_LOOP}rx m a 1k\nvopen a b 0\nr2 b 0 1k\nc2 b 0 1n\n")
                .replace("vprobe eo x 0", "vloop eo x 0")
                .replace("vopen", "vprobe"),
            32,
        ),
    ] {
        let netlist = deck(&body);
        let config = sweep(10.0, 1.0e9, 5, "vprobe");
        let (result, _) = around(&netlist, &steady_state(&netlist, harmonics), config.clone());
        for result in [&result, &at_bias(&netlist, config)] {
            let margins = &result.result.margins;
            assert!(
                result.loop_gains.iter().all(|gain| gain.norm() == 0.0),
                "{body}{:?}",
                result.loop_gains
            );
            assert_eq!(margins.dc_loop_gain, Some(Complex64::new(0.0, 0.0)));
            assert_eq!(margins.gain_margin, None, "{body}");
            assert_eq!(margins.phase_margin, None, "{body}");
            assert_eq!(margins.num_crossovers, 0, "{body}");
        }
    }
}

/// A hard switch's pumped conductance stays above RELTOL at every harmonic
/// the steady state holds, so the widest window it allows cannot be shown
/// settled, and the result says what would settle it.
#[test]
fn a_loop_the_steady_state_cannot_hold_says_to_give_it_more_harmonics() {
    let netlist = deck(
        "* loop through a hard switch\nvlo ctl 0 sin(0 1 1meg)\n\
         s1 x m ctl 0 swmod\nrm m 0 1k\n\
         r1 m c 1k\nc1 c 0 159.15494309189535n\n\
         e1 eo 0 c 0 -100\nvprobe eo x 0\n\
         .model swmod sw vt=0 ron=1 roff=1e9 smooth=1m\n",
    );
    let (result, solved) = around(
        &netlist,
        &steady_state(&netlist, 6),
        sweep(10.0, 1.0e5, 5, "vprobe"),
    );
    assert_eq!(
        result.result.warnings,
        [
            "At 22 of 22 frequencies the loop gain still moved by more than RELTOL when the \
          solve reached sidebands -3 to 3, the most the steady state's 6 harmonics allow; \
          give the harmonic-balance analysis more harmonics."
        ]
    );
    assert_eq!(
        solved,
        [
            "STB solved sidebands -3 to 3 of the 1e6 Hz steady state, the widest any \
          frequency needed, to read its loop gain at sideband 0."
        ]
    );
}

/// Every probe and sweep the operating-point loop refuses, refused around the
/// steady state with the same sentence.
#[test]
fn a_probe_or_sweep_the_operating_point_loop_refuses_is_refused_alike() {
    let refusals = |body: &str, config: StbConfig| {
        let netlist = deck(body);
        let around = try_around(&netlist, &steady_state(&netlist, 8), config.clone())
            .expect_err("refused around the steady state")
            .to_string();
        let at_bias = Engine::default()
            .run_stb(&netlist, config)
            .expect_err("refused at the operating point")
            .to_string();
        (around, at_bias)
    };
    let amplifier = TRANSCONDUCTANCE_AMPLIFIER.replace("{drive}", "0");
    for (body, config) in [
        (amplifier.clone(), sweep(10.0, 1.0e9, 10, "vmissing")),
        // The input source is a 0 V source with a grounded terminal.
        (amplifier.clone(), sweep(10.0, 1.0e9, 10, "vin")),
        (
            amplifier.replace("vprobe out fb 0", "vprobe out fb dc 1"),
            sweep(10.0, 1.0e9, 10, "vprobe"),
        ),
        (amplifier.clone(), sweep(1.0e9, 10.0, 10, "vprobe")),
        (
            amplifier.clone(),
            sweep(10.0, 1.0e9, 10, "vprobe").with_probe_pair("vprobe", StbLoopMode::Differential),
        ),
    ] {
        let (around, at_bias) = refusals(&body, config);
        assert_eq!(around, at_bias);
    }
}

#[test]
fn a_loop_gain_from_harmonic_balance_with_none_above_it_is_refused() {
    let netlist = Netlist::parse(
        "* no harmonic balance\nvin in 0 dc 0\ne1 eo 0 x 0 -10\nvprobe eo x 0\nr1 x 0 1k\n\
         .pss fund=1meg\n.stb dec 2 1k 1meg probe=vprobe from=hb\n.end\n",
    )
    .expect("deck parses");
    let error = DeckPlan::from_netlist(&netlist, &ResourceLimits::default())
        .expect_err("FROM=HB needs a .HB above it");
    assert_eq!(
        error.to_string(),
        ".STB FROM=HB requires a preceding .HB in the same deck"
    );
}

/// The card reaches the run as it was written, bound to the `.HB` before it;
/// the operating-point route, which solves no steady state, refuses it.
#[test]
fn the_card_binds_its_harmonic_balance_and_the_operating_point_route_refuses_it() {
    let netlist = deck(&format!(
        "{}.hb 1meg\n.stb dec 10 10 1g probe=vprobe from=hb\n",
        TRANSCONDUCTANCE_AMPLIFIER.replace("{drive}", "0")
    ));
    let card = netlist
        .analyses
        .iter()
        .find(|analysis| matches!(analysis, AnalysisCommand::Stb { .. }))
        .expect("the card parses");
    let config = StbConfig::try_from(card).expect("the card maps to a run");
    assert_eq!(config.carrier, StbCarrier::HarmonicBalance);
    assert_eq!(config.probe_node.as_deref(), Some("VPROBE"));

    let plan = DeckPlan::from_netlist(&netlist, &ResourceLimits::default()).expect("plans");
    let planned = |kind: AnalysisKind| {
        plan.analyses()
            .iter()
            .find(|analysis| analysis.id().kind() == kind)
            .unwrap_or_else(|| panic!("no {kind:?} in the plan"))
    };
    assert_eq!(
        planned(AnalysisKind::Stb).request().upstream(),
        Some(planned(AnalysisKind::HarmonicBalance).id())
    );

    let error = Engine::default()
        .run_stb(&netlist, config)
        .expect_err("the operating-point route solves no steady state");
    let SimulationError::Circuit(message) = error else {
        panic!("a circuit refusal, got {error:?}");
    };
    assert_eq!(
        message,
        ".STB FROM=HB measures loop gain around the steady state of the .HB before it, which \
         this route does not solve; run the card in a deck that has that .HB"
    );
}

/// `FROM=PSS` binds the shooting `.PSS` before it, as `FROM=HB` binds the
/// `.HB`; with none above it the plan refuses the card, and the
/// operating-point route refuses it as well.
#[test]
fn the_card_binds_its_shooting_steady_state_and_refuses_without_one() {
    let netlist = deck(&format!(
        "{}.pss fund=1meg\n.stb dec 10 10 1g probe=vprobe from=pss\n",
        TRANSCONDUCTANCE_AMPLIFIER.replace("{drive}", "0")
    ));
    let card = netlist
        .analyses
        .iter()
        .find(|analysis| matches!(analysis, AnalysisCommand::Stb { .. }))
        .expect("the card parses");
    let config = StbConfig::try_from(card).expect("the card maps to a run");
    assert_eq!(config.carrier, StbCarrier::Shooting);

    let plan = DeckPlan::from_netlist(&netlist, &ResourceLimits::default()).expect("plans");
    let planned = |kind: AnalysisKind| {
        plan.analyses()
            .iter()
            .find(|analysis| analysis.id().kind() == kind)
            .unwrap_or_else(|| panic!("no {kind:?} in the plan"))
    };
    assert_eq!(
        planned(AnalysisKind::Stb).request().upstream(),
        Some(planned(AnalysisKind::Pss).id())
    );

    let error = Engine::default()
        .run_stb(&netlist, config)
        .expect_err("the operating-point route solves no steady state");
    let SimulationError::Circuit(message) = error else {
        panic!("a circuit refusal, got {error:?}");
    };
    assert_eq!(
        message,
        ".STB FROM=PSS measures loop gain around the steady state of the .PSS before it, which \
         this route does not solve; run the card in a deck that has that .PSS"
    );

    let netlist = Netlist::parse(
        "* no shooting\nvin in 0 dc 0\ne1 eo 0 x 0 -10\nvprobe eo x 0\nr1 x 0 1k\n\
         .hb 1meg\n.stb dec 2 1k 1meg probe=vprobe from=pss\n.end\n",
    )
    .expect("deck parses");
    let error = DeckPlan::from_netlist(&netlist, &ResourceLimits::default())
        .expect_err("FROM=PSS needs a .PSS above it");
    assert_eq!(
        error.to_string(),
        ".STB FROM=PSS requires a preceding .PSS in the same deck"
    );
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn pstb_reopens_with_the_authored_grid_and_refined_crossing() {
    use rspice_core::execution::{AnalysisInstanceId, AnalysisResultDocument};

    // The isolated pump supplies the carrier. T(f) = 2 / (1 + jf / 1000).
    let netlist = deck(
        "* sparse carrier sweep\ne1 eo 0 ctrl 0 -2\nvprobe eo x 0\nr1 x ctrl 1k\n\
         c1 ctrl 0 159.154943091895n\nvp pump 0 sin(0 1 1meg)\nrp pump 0 1k\n",
    );
    let config = StbConfig::new()
        .with_sweep(1.0, 4001.0, 3)
        .with_sweep_type(StbSweepType::Linear)
        .with_probe("vprobe");
    let (analysis, _) = around(&netlist, &steady_state(&netlist, 4), config);
    assert_eq!(analysis.frequencies, [1.0, 2001.0, 4001.0]);
    assert!(!analysis.result.margin_refinement.is_empty());
    let margin = analysis.result.margins.phase_margin.unwrap();
    assert!((margin.value - 120.0).abs() < 0.1, "{margin:?}");
    assert!(
        (margin.frequency / (1000. * 3f64.sqrt()) - 1.0).abs() < 1e-3,
        "{margin:?}"
    );

    let document = AnalysisResultDocument::from_periodic_stability(
        AnalysisInstanceId::new(AnalysisKind::Pstb, 0),
        &analysis.result,
    )
    .unwrap()
    .build()
    .unwrap();
    assert_eq!(document.point_count(), 3);
    let json = document.to_json().unwrap();
    assert_eq!(AnalysisResultDocument::from_json(&json).unwrap(), document);
    let mut changed: serde_json::Value = serde_json::from_str(&json).unwrap();
    changed["payload"]["marginRefinement"][0]["frequency"] = 1.0.into();
    assert!(AnalysisResultDocument::from_json(&changed.to_string()).is_err());
}
