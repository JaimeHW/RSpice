//! A runtime Verilog-A `ddt` that differentiates the rate of another one. The
//! trapezoid keeps the error of a rate and turns its sign every step, and the
//! outer `ddt` makes four times the error over the step of it, so a circuit
//! on the trapezoid takes the two by Gear's rule where that shows.

use std::f64::consts::PI;

use rspice_core::NoAbort;
use rspice_core::engine::{
    Engine, SimulationConfig, TransientCheckpoint, TransientResult, TransientStartupMode,
};
use rspice_core::netlist::Netlist;

use crate::log_capture::lines_logged;
use crate::module_charge::{module, module_current, node, peak, run};
use crate::transient_checkpoint::assert_scheduled_deck_resumes_exactly;
use crate::veriloga_source_fixture::Fixture;

const OMEGA: f64 = 2.0e6 * PI;

/// The charge of a second derivative of `v^3 + v`.
const CUBIC: &str = "1e-20 * ddt(V(p, n) * (1.0 + V(p, n) * V(p, n)))";

/// A module of `body` with the declarations `inner`, and the line a deck names
/// it by.
fn write(folder: &Fixture, name: &str, ports: &str, inner: &str, body: &str) -> String {
    let path = folder.write(
        &format!("{name}.va"),
        &format!(
            "`include \"disciplines.vams\"\nmodule {name}({ports}); inout {ports};\n\
             electrical {ports};\n{inner}analog begin {body} end\nendmodule\n"
        ),
    );
    format!(
        ".va \"{}\" {name}\n",
        path.to_string_lossy().replace('\\', "/")
    )
}

/// How far Gear's rule may leave the derivative of the rate of a charge that
/// is a sum of sines of `(amplitude, angular frequency)`, at the point `n` of
/// a run that takes the same rule for the rate: the steps are the run's own.
///
/// Gear's rule is the slope of the parabola through three points, and misses
/// a derivative by `h (h + h') / 6` times the third derivative somewhere
/// between them, `h'` being the step before. The outer rate misses by its own
/// such term, and by what the rule's weights make of the errors of the three
/// rates it reads.
fn nested_gear_error(charge: &[(f64, f64)], time: &[f64], n: usize) -> f64 {
    let derivative = |order: i32| -> f64 {
        charge
            .iter()
            .map(|&(amplitude, omega)| amplitude.abs() * omega.powi(order))
            .sum()
    };
    let step = |back: usize| time[n - back] - time[n - back - 1];
    let miss = |back: usize| step(back) * (step(back) + step(back + 1)) / 6.0;
    let ratio = step(0) / step(1);
    let older = ratio * ratio / (1.0 + ratio);
    let weights = [(1.0 + 2.0 * ratio) / (1.0 + ratio), 1.0 + ratio, older];
    let carried: f64 = (0..3).map(|back| weights[back] * miss(back)).sum();
    miss(0) * derivative(4) + carried / step(0) * derivative(3)
}

/// From the second period of 1 us on, `current` is the second derivative of
/// `charge` to what [`nested_gear_error`] leaves.
fn assert_follows_its_charge(label: &str, time: &[f64], current: &[f64], charge: &[(f64, f64)]) {
    for n in (4..time.len()).filter(|&n| time[n] >= 1.0e-6) {
        let t = time[n];
        let exact: f64 = charge
            .iter()
            .map(|&(amplitude, omega)| -amplitude * omega * omega * (omega * t).sin())
            .sum();
        let missed = (current[n] - exact).abs();
        let bound = nested_gear_error(charge, time, n);
        assert!(
            missed <= bound,
            "{label}, {t:e} s: {missed:e} A missed, not {bound:e}"
        );
    }
}

/// A second derivative straight on a sine source, from its second period on:
/// it follows the charge to what Gear's rule leaves on the run's own steps,
/// whether the two `ddt` are in one expression or meet at a node, inside an
/// instance or between two.
#[test]
fn a_second_derivative_follows_its_charge() {
    let (_cubic, cubic) = module("va_cubic", "p, n", CUBIC, "");
    let folder = Fixture::new("va_through_a_node");
    let rate = "V(m) <+ 1e-7 * ddt(V(p));";
    let second = "I(p) <+ 1e-13 * ddt(V(m));";
    let one = write(
        &folder,
        "va_one",
        "p",
        "electrical m;\n",
        &format!("{rate} {second}"),
    );
    let two = write(&folder, "va_rate", "p, m", "", rate)
        + &write(&folder, "va_second", "p, m", "", second);
    // 1e-20 (v^3 + v) with v a sine is 1.75e-20 of it less 0.25e-20 of its
    // third harmonic.
    let cubed = [(1.75e-20, OMEGA), (-0.25e-20, 3.0 * OMEGA)];
    let plain = [(1.0e-20, OMEGA)];
    for (name, lines, charge) in [
        (
            "one expression",
            format!("x1 in 0 va_cubic\n{cubic}"),
            &cubed[..],
        ),
        (
            "an instance's node",
            format!("x1 in va_one\n{one}"),
            &plain[..],
        ),
        (
            "two instances",
            format!("x1 in m va_rate\nx2 in m va_second\n{two}"),
            &plain[..],
        ),
    ] {
        for tolerance in ["1e-4", "1e-6"] {
            let deck = format!(
                "second derivative\nvin in 0 sin(0 1 1meg)\n{lines}\
                 .options method=trap trtol=7 reltol={tolerance}\n.end\n"
            );
            let result = run(&deck, 3.0e-6, 5.0e-9, None);
            let current = module_current(&result);
            assert_follows_its_charge(
                &format!("{name}, RELTOL {tolerance}"),
                &result.time,
                &current,
                charge,
            );
        }
    }
}

/// The trapezoid's factor for a step of `h` of a free motion `exp(rate t)`,
/// as a real and an imaginary part.
fn trapezoid_factor((decay, omega): (f64, f64), h: f64) -> (f64, f64) {
    // (1 + z) / (1 - z) with z = (-decay + i omega) h / 2.
    let (re, im) = (-decay * h / 2.0, omega * h / 2.0);
    let size = (1.0 - re) * (1.0 - re) + im * im;
    (((1.0 + re) * (1.0 - re) - im * im) / size, 2.0 * im / size)
}

/// `values` at `time`, from the first point on, are one free motion
/// `exp((-decay + i omega) t)` that the trapezoid took from point to point.
/// Nothing drives it after the point 0, whose next step is of order one: the
/// points 2 and 3 give the amplitude and the phase, and every later one
/// follows from the steps alone.
///
/// A step's solve rounds the mass's force, which is `(2 / (omega h))^2` of the
/// spring's, and the trapezoid keeps what it leaves. `size` is the largest
/// voltage that is rounded.
fn assert_a_free_motion_on_the_trapezoid(
    label: &str,
    time: &[f64],
    values: &[f64],
    size: f64,
    (decay, omega): (f64, f64),
) {
    let step = |n: usize| time[n] - time[n - 1];
    let (re, im) = trapezoid_factor((decay, omega), step(3));
    // x = Re(c), and the next is Re(c f).
    let mut state = (values[2], (values[2] * re - values[3]) / im);
    let amplitude = state.0.hypot(state.1);
    let kept = |n: usize| f64::EPSILON * size / amplitude * (2.0 / (omega * step(n))).powi(2);
    let mut rounding = kept(1) + kept(2);
    for n in 3..time.len() {
        let (re, im) = trapezoid_factor((decay, omega), step(n));
        state = (state.0 * re - state.1 * im, state.0 * im + state.1 * re);
        rounding += kept(n);
        let missed = (values[n] - state.0).abs() / amplitude;
        assert!(
            missed <= rounding,
            "{label}, {:e} s: {missed:e} of the amplitude off, not {rounding:e}",
            time[n]
        );
    }
    assert!(
        rounding < 1.0e-6,
        "{label}: rounding on such short steps hides {rounding:e} of the amplitude"
    );
}

/// A mass is a nested `ddt` too, and nothing damps a mass on a spring. While
/// a second derivative beside it, in its own module or in another, goes on by
/// Gear's rule, the mass keeps the trapezoid's, and its free oscillation the
/// amplitude it began with.
#[test]
fn a_mass_beside_a_second_derivative_keeps_its_amplitude() {
    let mass = format!("{:e} * ddt(V(x))", 1.0 / (OMEGA * OMEGA));
    let folder = Fixture::new("va_mass");
    let second = "I(p) <+ ddt(1e-20 * ddt(V(p) * (1.0 + V(p) * V(p))));";
    let mass = format!("I(x) <+ ddt({mass});");
    let both = write(&folder, "va_both", "p, x", "", &format!("{second} {mass}"));
    let apart =
        write(&folder, "va_mass", "x", "", &mass) + &write(&folder, "va_beside", "p", "", second);
    for (name, lines) in [
        ("one module", format!("x1 p x va_both\n{both}")),
        (
            "two modules",
            format!("x1 x va_mass\nx2 p va_beside\n{apart}"),
        ),
    ] {
        let deck = format!(
            "mass\nvin p 0 sin(0 1 3meg)\nr1 x 0 1\ni1 0 x pulse(0 1 10n 0.2u 0.2u 0.1u 1)\n\
             {lines}.options method=trap trtol=7 reltol=1e-4 gmin=0\n.end\n"
        );
        let result = run(&deck, 10.0e-6, 5.0e-9, None);
        // From the pulse's end on nothing drives the mass.
        let free = result.time.partition_point(|&t| t <= 0.51e-6 + 1.0e-12) - 1;
        let values = &node(&result, "x")[free..];
        assert_a_free_motion_on_the_trapezoid(
            name,
            &result.time[free..],
            values,
            peak(values.iter().copied()),
            (0.0, OMEGA),
        );
    }
}

/// What a checkpoint notes of the errors the trapezoid carries. The third
/// value is the shortest step such an error was seen on, and zero before the
/// first.
fn noted_errors(checkpoint: &str) -> Vec<f64> {
    let mut lines = checkpoint
        .lines()
        .skip_while(|line| !line.starts_with("accepted_integration_carried_errors "));
    let count = lines
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|count| count.parse().ok())
        .expect("the checkpoint counts them");
    lines
        .take(count)
        .map(|value| value.parse().expect("a value is a number"))
        .collect()
}

/// The run, and what a checkpoint at each of `at` notes of the errors. Each
/// is the same once it is read back.
fn run_noting_errors(
    deck: &str,
    stop: f64,
    step: f64,
    at: &[f64],
) -> (TransientResult, Vec<Vec<f64>>) {
    let (result, captured) = Engine::new(SimulationConfig::default())
        .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
            &Netlist::parse(deck).expect("the deck parses"),
            stop,
            step,
            TransientStartupMode::OperatingPoint,
            at,
            &NoAbort,
        )
        .expect("the deck runs");
    let noted = captured
        .iter()
        .map(|captured| {
            let text = captured.checkpoint.to_text();
            let read = TransientCheckpoint::from_text(&text).expect("the checkpoint reads back");
            assert!(read == captured.checkpoint, "at {:e} s", read.time);
            noted_errors(&text)
        })
        .collect();
    (result, noted)
}

/// Two like masses with a resonance of 500 MHz and a quality of 30, both
/// under a slow sine that has the run step over the resonance, and one of
/// them kicked. What the trapezoid makes of the resonance on such steps is an
/// error, and the masses leave it. Once the kick has the run resolve the
/// resonance, they are back on it: the difference of the two, which only the
/// kick moves, decays as the trapezoid has it, not as Gear's rule would.
#[test]
fn a_resonance_decays_on_the_trapezoid_once_the_run_resolves_it() {
    let omega = 1.0e9 * PI;
    let damper = 1.0 / (30.0 * omega);
    let mass = 1.0 / (omega * omega);
    let charge = format!("{mass:e} * ddt(V(p, n)) + {damper:e} * V(p, n)");
    let (_mass, line) = module("va_mass", "p, n", &charge, "");
    let kick = 5.3e-6;
    let deck = format!(
        "kick\ni1 0 x sin(0 1 1meg)\ni2 0 x pulse(0 1 {kick:e} 0.2n 0.2n 0.6n 1)\n\
         r1 x 0 1\nx1 x 0 va_mass\n\
         i3 0 y sin(0 1 1meg)\nr2 y 0 1\nx2 y 0 va_mass\n\
         {line}.options method=trap trtol=7 gmin=0\n.end\n"
    );
    let (result, noted) = run_noting_errors(&deck, kick + 40.0e-9, 5.0e-9, &[kick - 0.1e-6]);
    assert!(noted[0][2] > 0.0, "the run saw an error before the kick");
    let free = result
        .time
        .partition_point(|&t| t <= kick + 1.0e-9 + 1.0e-13)
        - 1;
    let [kicked, other] = ["x", "y"].map(|name| &node(&result, name)[free..]);
    let apart: Vec<f64> = std::iter::zip(kicked, other).map(|(x, y)| x - y).collect();
    let decay = 0.5 * damper * omega * omega;
    assert_a_free_motion_on_the_trapezoid(
        "kicked",
        &result.time[free..],
        &apart,
        peak(kicked.iter().copied()) + peak(other.iter().copied()),
        (decay, (omega * omega - decay * decay).sqrt()),
    );
}

/// A run goes on to the last bit from a checkpoint on the first point that
/// Gear's rule gave, on the ones after it, over which the charge does not yet
/// bound the step, and later.
#[test]
fn a_run_resumes_while_a_nested_ddt_is_off_the_trapezoid() {
    let (_cubic, line) = module("va_cubic", "p, n", CUBIC, "");
    for tolerance in ["1e-4", "1e-6"] {
        let deck = format!(
            "resume\nvin in 0 sin(0 1 1meg)\nx1 in 0 va_cubic\n{line}\
             .options method=trap trtol=7 reltol={tolerance}\n.end\n"
        );
        let (stop, step) = (0.5e-6, 5.0e-9);
        let time = run(&deck, stop, step, None).time;
        let (_, noted) = run_noting_errors(&deck, stop, step, &time[1..80]);
        let first = 1 + noted
            .iter()
            .position(|noted| noted[2] > 0.0)
            .expect("the run sees the error");
        for split in [first - 1, first, first + 1, first + 3, first + 8] {
            assert_scheduled_deck_resumes_exactly(
                &format!("RELTOL {tolerance}, point {split}"),
                &deck,
                stop,
                time[split],
                step,
                SimulationConfig::default(),
            );
        }
    }
}

/// A run from the end of another one starts anew. Its nested `ddt` does not
/// keep the rule the other run gave it, whose errors this one knows nothing
/// of, and leaves the trapezoid once it shows its own.
#[test]
fn a_run_from_the_end_of_another_follows_its_charge() {
    let (_cubic, line) = module("va_cubic", "p, n", CUBIC, "");
    let netlist = Netlist::parse(&format!(
        "goes on\nvin in 0 sin(0 1 1meg)\nx1 in 0 va_cubic\n{line}\
         .options method=trap trtol=7 reltol=1e-4\n.end\n"
    ))
    .expect("the deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let (_, end) = engine
        .run_tran_checkpointed_with_abort(&netlist, 1.0e-6, 5.0e-9, &NoAbort)
        .expect("the first run");
    let end = end.into_checkpoint().expect("the run can go on");
    let (result, _) = engine
        .run_tran_resume_with_abort(&netlist, &end, 2.0e-6, 5.0e-9, &NoAbort)
        .expect("the run from its end");
    let late = result.time.partition_point(|&t| t < 1.5e-6);
    assert_follows_its_charge(
        "after the start",
        &result.time[late..],
        &module_current(&result)[late..],
        &[(1.75e-20, OMEGA), (-0.25e-20, 3.0 * OMEGA)],
    );
}

/// A second derivative with its factor outside, so its charge is the bare
/// rate. A corner ends the slope of its input, which is then held: the rate is
/// zero but for its rounding, and a shorter step only makes that larger. The
/// run takes no more steps for it than twice those of the same derivative with
/// the factor inside, whose charge is too small for its rounding to count, and
/// the current stays below what the run takes for none. The estimate is back
/// for what comes next, a sine that begins with a second corner.
///
/// A run goes on to the last bit from a checkpoint inside the held stretch.
#[test]
fn a_held_second_derivative_leaves_the_step_alone() {
    let folder = Fixture::new("va_held");
    let (corner, again, stop) = (0.5037e-6, 2.0e-6, 4.0e-6);
    let input = format!(
        "V(p, n) + 1e6 * min($abstime, {corner:e}) \
         + ($abstime > {again:e} ? sin({OMEGA:e} * ($abstime - {again:e})) : 0.0)"
    );
    let outside = write(
        &folder,
        "va_outside",
        "p, n",
        "",
        &format!("I(p, n) <+ 1e-20 * ddt(ddt({input}));"),
    );
    let inside = write(
        &folder,
        "va_inside",
        "p, n",
        "",
        &format!("I(p, n) <+ ddt(1e-20 * ddt({input}));"),
    );
    let step = 5.0e-9;
    let [outside, inside] =
        [("va_outside", &outside), ("va_inside", &inside)].map(|(name, line)| {
            format!(
                "held\nvin in 0 0.5\nx1 in 0 {name}\n{line}\
                 .options method=trap trtol=7 reltol=1e-4\n.end\n"
            )
        });
    let result = run(&outside, stop, step, None);
    let (time, current) = (&result.time, module_current(&result));
    let other = run(&inside, stop, step, None).time.len();
    assert!(
        time.len() <= 2 * other,
        "{} points, and {other} with the factor inside",
        time.len()
    );
    let from = |start: f64| time.partition_point(|&t| t < start);
    let held = from(corner + 0.1e-6)..from(again);
    let left = peak(current[held.clone()].iter().copied());
    assert!(left < 1.0e-12, "{left:e} A while the input is held");
    let sine = from(again + 0.1e-6);
    assert_follows_its_charge(
        "the sine",
        &time[sine..],
        &current[sine..],
        &[(1.0e-20, OMEGA)],
    );

    for split in [held.start, held.start + 1, (held.start + held.end) / 2] {
        assert_scheduled_deck_resumes_exactly(
            &format!("point {split}"),
            &outside,
            stop,
            time[split],
            step,
            SimulationConfig::default(),
        );
    }
}

/// The largest current of a module of `body` behind two stages of 1 kilohm and
/// 100 pF, from fifteen of their longest time constants after the last move of
/// the source on, and the longest step the run takes there. Their output
/// settles and never quite rests: its last bits are what moves the rate in the
/// end. The module's own source in the lines `reads` is `vin`.
fn settled_current(
    folder: &Fixture,
    name: &str,
    inner: &str,
    body: &str,
    reads: &str,
    tolerance: &str,
) -> (f64, f64) {
    let line = write(folder, name, "p, n", inner, body);
    let moved = 1.1e-6;
    let deck = format!(
        "settled\nv0 a 0 pwl(0 0 1u 0 {moved:e} 1 1 1)\n\
         r1 a b 1k\nc1 b 0 100p\nr2 b c 1k\nc2 c 0 100p\n\
         {reads}\nx1 in 0 {name}\n{line}\
         .options method=trap trtol=7 reltol={tolerance} chgtol=1e-14\n.end\n"
    );
    let result = run(&deck, 10.0e-6, 20.0e-9, None);
    let time_constant = 1.0e-7 * (3.0 + 5.0_f64.sqrt()) / 2.0;
    let settled = moved + 15.0 * time_constant;
    let from = result.time.partition_point(|&t| t < settled);
    let left = peak(module_current(&result)[from..].iter().copied());
    let steps = result.time[from..].windows(2).map(|step| step[1] - step[0]);
    (left, steps.fold(0.0, f64::max))
}

/// The last bits that move the rate of an input that settles are those of the
/// unknowns, or of a constant the module adds to them, and they reach the
/// outer `ddt` inside the module or through a node of it. The current goes
/// below what the run takes for none. The offset behind a node also exercises
/// Newton recovery on the first ramp, where cutting the step just because the
/// initial iteration budget ran out used to force sub-attosecond steps.
#[test]
fn a_settled_second_derivative_leaves_the_step_alone() {
    let folder = Fixture::new("va_settled");
    for (name, input) in [("va_alone", "V(p, n)"), ("va_offset", "(V(p, n) + 5.0)")] {
        for (name, inner, body) in [
            (
                format!("{name}_inside"),
                "",
                format!("I(p, n) <+ 1e-20 * ddt(ddt({input}));"),
            ),
            (
                format!("{name}_node"),
                "electrical m;\n",
                format!("V(m) <+ 1e-7 * ddt({input}); I(p, n) <+ 1e-13 * ddt(V(m));"),
            ),
        ] {
            let (left, _) = settled_current(&folder, &name, inner, &body, "vin in c 0", "1e-4");
            assert!(left < 1.0e-12, "{name}: {left:e} A");
        }
    }
}

/// A third derivative comes to rest, inside a module and through a node of it.
/// Where the run takes its `ddt`s off the trapezoid and puts them back while
/// the input settles, it does not take them off again for the rounding that is
/// left then: Gear's rule would shorten the steps for it without an end. What
/// is left of the current is within what the estimate allows a charge that is
/// none, TRTOL times RELTOL of CHGTOL over the step.
///
/// The module reads the output through a follower: its own current would make
/// the two stages unstable.
#[test]
fn a_settled_third_derivative_comes_to_rest() {
    let folder = Fixture::new("va_third");
    for (name, inner, body) in [
        ("va_third", "", "I(p, n) <+ ddt(ddt(1e-27 * ddt(V(p, n))));"),
        (
            "va_third_node",
            "electrical m;\n",
            "V(m) <+ 1e-7 * ddt(V(p, n)); I(p, n) <+ 1e-20 * ddt(ddt(V(m)));",
        ),
    ] {
        let reads = "e1 d 0 c 0 1\nvin in d 0";
        let (left, step) = settled_current(&folder, name, inner, body, reads, "1e-3");
        let allowed = 7.0 * 1.0e-3 * 1.0e-14 / step;
        assert!(left <= allowed, "{name}: {left:e} A, not {allowed:e}");
    }
}

/// A run warns before its first step of each instance that takes a third
/// derivative, wherever the `ddt`s before its own stand, and of no other.
#[test]
fn a_run_warns_of_a_third_derivative_however_it_is_formed() {
    let folder = Fixture::new("va_chain");
    let modules = [
        ("va_rate", "i, o, n", "", "V(o, n) <+ 1e-7 * ddt(V(i, n));"),
        (
            "va_filtered",
            "i, o, n",
            "",
            "V(o, n) <+ V(i, n) - 1e-7 * ddt(V(o, n));",
        ),
        (
            "va_smoothed",
            "i, o, n",
            "",
            "V(o, n) <+ idt(ddt(V(i, n)), 0.0);",
        ),
        (
            "va_current",
            "i, o, n",
            "",
            "I(n, o) <+ 1e-10 * ddt(V(i, n));",
        ),
        (
            "va_second",
            "p, n",
            "",
            "I(p, n) <+ 1e-20 * ddt(ddt(V(p, n)));",
        ),
        (
            "va_third",
            "p, n",
            "electrical m; ",
            "V(m, n) <+ 1e-7 * ddt(V(p, n)); I(p, n) <+ 1e-20 * ddt(ddt(V(m, n)));",
        ),
    ]
    .map(|(name, ports, inner, body)| write(&folder, name, ports, inner, body))
    .concat();
    for (circuit, warned) in [
        ("x1 in 0 va_third", true),
        ("x0 in m 0 va_rate\nx1 m 0 va_second", true),
        ("x0 in m 0 va_rate\nvs m k 0\nx1 k 0 va_second", true),
        ("x0 in m 0 va_rate\nes k 0 m 0 2\nx1 k 0 va_second", true),
        ("x0 in m 0 va_rate\nbs k 0 v=2*v(m)\nx1 k 0 va_second", true),
        ("bs k 0 v=1e-7*ddt(v(in))\nx1 k 0 va_second", true),
        // The reference of `x1` is a net that nothing but a current sets.
        ("rs s 0 1k\nx1 in s va_third", true),
        ("x1 in 0 va_second", false),
        ("x0 in m 0 va_filtered\nx1 m 0 va_second", false),
        ("x0 in m 0 va_smoothed\nx1 m 0 va_second", false),
        // What the resistor makes of the current depends on its value.
        ("x0 in m 0 va_current\nrs m 0 1k\nx1 m 0 va_second", false),
    ] {
        let deck = format!(
            "warned\nvin in 0 0.5\n{circuit}\n{modules}\
             .options method=trap trtol=7 reltol=1e-3\n.end\n"
        );
        let (_, lines) = lines_logged(log::LevelFilter::Info, || {
            run(&deck, 40.0e-9, 20.0e-9, None)
        });
        let told = about_ddt(&lines);
        assert_eq!(told.len(), usize::from(warned), "{circuit}: {told:?}");
        assert!(
            told.iter().all(|line| line.contains("'x1'")
                && line.contains("takes a third time derivative")
                && line.contains(".va:4")),
            "{circuit}: {told:?}"
        );
    }
}

/// What a run's log says of the nested `ddt`s of its instances.
fn about_ddt(lines: &[String]) -> Vec<&String> {
    lines.iter().filter(|line| line.contains("ddt()")).collect()
}

/// The run's log names an instance once when its nested `ddt` leaves the
/// trapezoid, and warns of nothing where that is a second derivative.
#[test]
fn a_run_says_once_that_a_nested_ddt_left_the_trapezoid() {
    let folder = Fixture::new("va_second");
    let line = write(
        &folder,
        "va_second",
        "p, n",
        "",
        &format!("I(p, n) <+ ddt({CUBIC});"),
    );
    let deck = format!(
        "told\nvin in 0 sin(0 1 1meg)\nx1 in 0 va_second\n{line}\
         .options method=trap trtol=7 reltol=1e-3\n.end\n"
    );
    let (_, lines) = lines_logged(log::LevelFilter::Info, || run(&deck, 5.0e-6, 20.0e-9, None));
    let told = about_ddt(&lines);
    assert!(
        told.len() == 1 && told[0].contains("goes on by Gear's rule"),
        "{told:?}"
    );
}

/// Keep the integration method, maximum step, startup, stimulus and global
/// budget fixed. Only the operator operand may cause a different trajectory.
/// With BE on [0,1], ddt(t²) misses 2t by h and idt(t) misses the integral
/// over a step by h²/2. The wrapped case crosses one period near t=0.5.
#[test]
fn explicit_integration_bounds_control_steps_and_reduce_solution_error() {
    use rspice_core::numerics::integration::IntegrationMethod;
    /// A name, its operator call left open for a tolerance, and the exact result.
    type Case = (&'static str, &'static str, fn(f64) -> f64);
    let cases: [Case; 5] = [
        ("rate", "ddt($abstime*$abstime", |t| 2. * t),
        ("area", "idt($abstime,0,0", |t| 0.5 * t * t),
        ("phase", "idtmod($abstime,0.875,1,0", |t| {
            (0.875 + 0.5 * t * t).fract()
        }),
        ("feedback", "idt(1-V(p,n),0,0", |t| 1. - (-t).exp()),
        ("sine", "idt(sin(6.283185307179586*$abstime),0,0", |t| {
            (1. - (2. * PI * t).cos()) / (2. * PI)
        }),
    ];
    for (name, expression, exact) in cases {
        let folder = Fixture::new(name);
        let solve = |variant: &str, operand: &str| {
            let model = format!("bound_{name}_{variant}");
            let line = write(
                &folder,
                &model,
                "p,n",
                "",
                &format!("I(p,n)<+ -{expression}{operand});"),
            );
            let deck = format!("local integration\nR1 p 0 1\nX1 p 0 {model}\n{line}.end\n");
            let config = SimulationConfig {
                integration_method: IntegrationMethod::BackwardEuler,
                transient_lte_reltol: Some(0.05),
                transient_lte_abstol: Some(10.0),
                transient_trtol: Some(1e6),
                transient_initial_timestep: Some(1e-3),
                max_timestep: 0.125,
                ..Default::default()
            };
            let engine = Engine::new(config);
            let trace = engine
                .run_tran(&Netlist::parse(&deck).unwrap(), 1., 0.125)
                .unwrap();
            if name == "rate" {
                // BE on this one-ohm load yields the step's charge increment.
                let charge: f64 = trace
                    .time
                    .windows(2)
                    .zip(node(&trace, "p").iter().skip(1))
                    .map(|(pair, &rate)| (pair[1] - pair[0]) * rate)
                    .sum();
                assert!(
                    (charge - 1.).abs() < 1e-10,
                    "{variant}: delivered {charge} C"
                );
            }
            let error = peak(trace.time.iter().zip(node(&trace, "p")).map(|(&t, &v)| {
                let delta = v - exact(t);
                if name == "phase" {
                    delta - delta.round()
                } else {
                    delta
                }
            }));
            (
                trace.time,
                error,
                engine.convergence_quality().lte_rejections,
            )
        };
        let (plain, plain_error, _) = solve("omitted", "");
        let (loose, loose_error, _) = solve("loose", ",10");
        let (tight, tight_error, rejects) = solve("tight", ",0.0025");
        assert_eq!(
            plain, loose,
            "{name}: global and loose controls must be nonbinding"
        );
        assert_eq!(plain_error, loose_error);
        let details = format!(
            "{name}: errors {loose_error:e} -> {tight_error:e}, steps {} -> {}, rejects {rejects}",
            loose.len(),
            tight.len()
        );
        assert!(tight.len() > 2 * loose.len(), "{details}");
        assert!(
            tight_error < 0.003 && tight_error < loose_error / 4.,
            "{details}"
        );
        if name == "rate" || name == "area" {
            let ceiling = if name == "rate" { 0.0025 } else { 0.005 };
            assert!(
                tight
                    .windows(2)
                    .all(|pair| pair[1] - pair[0] <= ceiling + 1e-12),
                "{details}"
            );
        }
    }
}

#[test]
fn locked_replay_reports_an_unmet_explicit_operator_bound_once() {
    use rspice_core::numerics::integration::IntegrationMethod;
    let folder = Fixture::new("integration_locked");
    let grid = [0., 0.125, 0.25, 0.5, 0.75, 1.];
    let solve = |model: &str, operand: &str| {
        let line = write(
            &folder,
            model,
            "p,n",
            "",
            &format!("I(p,n)<+ -idt($abstime,0,0{operand});"),
        );
        let deck = format!("locked integration\nR1 p 0 1\nX1 p 0 {model}\n{line}.end\n");
        let netlist = Netlist::parse(&deck).unwrap();
        let engine = Engine::new(SimulationConfig {
            integration_method: IntegrationMethod::BackwardEuler,
            transient_lte_abstol: Some(10.0),
            locked_time_grid: Some(std::sync::Arc::new(grid.to_vec())),
            ..Default::default()
        });
        let (trace, lines) = lines_logged(log::LevelFilter::Warn, || {
            engine.run_tran(&netlist, 1., 0.25).unwrap()
        });
        let messages: Vec<_> = lines
            .into_iter()
            .filter(|line| line.contains("unmet Verilog-A integration bound"))
            .collect();
        assert_eq!(trace.time, grid);
        (trace, messages)
    };
    let (plain, no_control) = solve("uncontrolled", "");
    assert!(no_control.is_empty(), "{no_control:?}");
    let (controlled, diagnostic) = solve("controlled", ",1e-5");
    assert_eq!(diagnostic.len(), 1, "{diagnostic:?}");
    let message = &diagnostic[0];
    assert!(
        message.contains("idt slot")
            && message.contains("estimated input error")
            && message.contains("1e-5")
            && message.contains("suggested step"),
        "{message}"
    );
    assert_eq!(node(&controlled, "p"), node(&plain, "p"));
}

#[test]
fn impossible_explicit_integration_bounds_name_the_limited_site() {
    use rspice_core::numerics::integration::IntegrationMethod;
    let folder = Fixture::new("integration_floor");
    let line = write(
        &folder,
        "floor",
        "p,n",
        "",
        "I(p,n)<+ -idt($abstime,0,0,1e-50);",
    );
    let deck = format!("impossible integration\nR1 p 0 1\nX1 p 0 floor\n{line}.end\n");
    let engine = Engine::new(SimulationConfig {
        integration_method: IntegrationMethod::BackwardEuler,
        transient_initial_timestep: Some(1e-3),
        transient_lte_abstol: Some(10.0),
        ..Default::default()
    });
    let error = engine
        .run_tran(&Netlist::parse(&deck).unwrap(), 1., 0.25)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("Cannot meet Verilog-A integration bound")
            && error.contains("minimum step")
            && error.contains("idt slot 0 tolerance 1e-50")
            && error.contains("estimated input error")
            && error.contains("suggested step"),
        "{error}"
    );
    assert!(engine.convergence_quality().lte_rejections > 0, "{error}");
}

#[test]
fn explicit_integration_bounds_survive_iteration_based_step_control() {
    use rspice_core::engine::SpiceDialect;
    use rspice_core::numerics::integration::{IntegrationMethod, TransientErrorControl};
    let folder = Fixture::new("integration_iterations");
    let line = write(
        &folder,
        "iterations",
        "p,n",
        "",
        "I(p,n)<+ -idt($abstime,0,0,0.0025);",
    );
    let deck = format!("iteration control\nR1 p 0 1\nX1 p 0 iterations\n{line}.end\n");
    let engine = Engine::new(SimulationConfig {
        spice_dialect: SpiceDialect::Xyce,
        integration_method: IntegrationMethod::BackwardEuler,
        transient_error_control: TransientErrorControl::NonlinearIterations,
        transient_initial_timestep: Some(0.125),
        max_timestep: 0.125,
        ..Default::default()
    });
    let trace = engine
        .run_tran(&Netlist::parse(&deck).unwrap(), 1., 0.125)
        .unwrap();
    assert_eq!(trace.time.last(), Some(&1.));
    assert!(
        trace
            .time
            .windows(2)
            .all(|pair| pair[1] - pair[0] <= 0.005 + 1e-12)
    );
    assert!((node(&trace, "p").last().unwrap() - 0.5).abs() <= 0.0025 + 1e-12);
}
