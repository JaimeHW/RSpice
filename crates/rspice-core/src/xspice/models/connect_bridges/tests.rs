//! The connect-rule converters against closed forms, and against the
//! converters they replace at the defaults.

use super::*;
use crate::xspice::context::{AnalogValue, InputValue};
use crate::xspice::{AnalysisType, CallType};

const BOLTZMANN_4KT: Value = 4.0 * 1.380_649e-23 * 300.15;

/// Instance parameters given explicitly.
type Params<'a> = &'a [(&'a str, Value)];

/// A converter context with every parameter at its declared default, then
/// `params` set as if given explicitly.
fn context(model: &dyn CodeModel, width: usize, params: Params) -> CmContext {
    let mut ctx = CmContext::new();
    for port in model.ports() {
        let port_width = if port.is_vector { width } else { 1 };
        ctx.set_port_width(&port.name, port_width);
        if matches!(port.direction, PortDirection::Out | PortDirection::InOut) {
            ctx.init_output_vector(&port.name, port.default_type, port_width);
        }
    }
    for param in model.parameters() {
        ctx.set_param(&param.name, param.default);
    }
    for (name, value) in params {
        ctx.set_param(name, *value);
        ctx.mark_param_provided(name);
    }
    ctx.analysis = AnalysisType::Transient;
    ctx.call_type = CallType::TransientAnalysis;
    ctx.timestep = 1.0e-9;
    model.init(&mut ctx).expect("the converter initializes");
    ctx
}

fn analog(values: &[Value]) -> InputValue {
    InputValue::AnalogVector(values.iter().copied().map(AnalogValue::new).collect())
}

fn set_supply(ctx: &mut CmContext, supply: Option<Value>) {
    if let Some(supply) = supply {
        ctx.set_input("sup", InputValue::Analog(AnalogValue::new(supply)));
    }
}

/// A published event: element, value, and the instant it takes effect.
type Published = (usize, DigitalValue, Value);

/// Evaluate an A/D at `time` as an accepted point and advance its state.
fn adc_step(
    model: &dyn CodeModel,
    ctx: &mut CmContext,
    port: &str,
    time: Value,
    inputs: &[Value],
    supply: Option<Value>,
) -> Vec<Published> {
    ctx.time = time;
    ctx.set_input(port, analog(inputs));
    set_supply(ctx, supply);
    ctx.set_evaluation_phase(EvaluationPhase::AcceptedStep);
    model.evaluate(ctx).expect("the converter evaluates");
    let events = ctx
        .take_pending_events()
        .into_iter()
        .map(|event| (event.start_index, event.values[0], time + event.delay))
        .collect();
    ctx.advance_state();
    events
}

/// The value each declared threshold surface compares at `time`, less the
/// surface: a sign change between two instants is a crossing between them.
fn surfaces(
    model: &dyn CodeModel,
    ctx: &mut CmContext,
    port: &str,
    time: Value,
    input: &dyn Fn(Value) -> Value,
    supply: Option<&dyn Fn(Value) -> Value>,
) -> Vec<Value> {
    ctx.set_input(port, analog(&[input(time)]));
    set_supply(ctx, supply.map(|supply| supply(time)));
    let thresholds = model
        .analog_input_thresholds(ctx)
        .expect("the converter declares thresholds");
    let mut ordinals = std::collections::BTreeMap::new();
    let mut values = Vec::new();
    for threshold in thresholds {
        let ordinal = ordinals
            .entry((threshold.port.clone(), threshold.element))
            .or_insert(0usize);
        let raw = if threshold.port == "sup" {
            supply.map_or(0.0, |supply| supply(time))
        } else {
            input(time)
        };
        let value =
            model.analog_threshold_input_at(ctx, &threshold.port, threshold.element, *ordinal, raw);
        *ordinal += 1;
        values.push(value - threshold.low);
        values.push(value - threshold.high);
    }
    values
}

/// A one-element A/D driven over `[0, end]` by a stepper that, like the
/// mixed trial, lands on every declared threshold crossing (by bisection to
/// 1e-16 s) and on every requested breakpoint. Returns what it published.
fn run_adc(
    model: &dyn CodeModel,
    ctx: &mut CmContext,
    port: &str,
    input: &dyn Fn(Value) -> Value,
    supply: Option<&dyn Fn(Value) -> Value>,
    end: Value,
    step: Value,
) -> Vec<Published> {
    let mut published = adc_step(model, ctx, port, 0.0, &[input(0.0)], supply.map(|s| s(0.0)));
    let mut breakpoints: Vec<Value> = ctx.take_requested_breakpoints();
    let mut time = 0.0;
    while time < end {
        let mut next = (time + step).min(end);
        if let Some(&breakpoint) = breakpoints
            .iter()
            .filter(|&&b| b > time)
            .min_by(|a, b| a.total_cmp(b))
        {
            next = next.min(breakpoint);
        }
        let before = surfaces(model, ctx, port, time, input, supply);
        let after = surfaces(model, ctx, port, next, input, supply);
        let mut crossed = |t: Value| {
            let at = surfaces(model, ctx, port, t, input, supply);
            before
                .iter()
                .zip(&at)
                .any(|(a, b)| (*a < 0.0) != (*b < 0.0))
        };
        if before
            .iter()
            .zip(&after)
            .any(|(a, b)| (*a < 0.0) != (*b < 0.0))
        {
            let (mut low, mut high) = (time, next);
            while high - low > 1.0e-16 {
                let middle = 0.5 * (low + high);
                if crossed(middle) {
                    high = middle;
                } else {
                    low = middle;
                }
            }
            next = high;
        }
        // The stepper lands where the converter's probe of the candidate
        // asks it to (`CodeModel::candidate_event_time`), as a transient
        // run does.
        loop {
            let mut probe = ctx.clone();
            probe.time = next;
            probe.set_input(port, analog(&[input(next)]));
            set_supply(&mut probe, supply.map(|s| s(next)));
            probe.set_evaluation_phase(EvaluationPhase::RollbackableProbe);
            model.evaluate(&mut probe).expect("the probe evaluates");
            match model.candidate_event_time(&probe) {
                Some(landing) if landing > time && landing < next => next = landing,
                _ => break,
            }
        }
        published.extend(adc_step(
            model,
            ctx,
            port,
            next,
            &[input(next)],
            supply.map(|s| s(next)),
        ));
        breakpoints.extend(ctx.take_requested_breakpoints());
        time = next;
    }
    published
}

fn states(published: &[Published]) -> Vec<(DigitalState, Value)> {
    published
        .iter()
        .map(|(_, value, time)| (value.state, *time))
        .collect()
}

fn assert_times(published: &[Published], expected: &[(DigitalState, Value)], tolerance: Value) {
    let got = states(published);
    assert_eq!(got.len(), expected.len(), "published {got:?}");
    for ((state, time), (want_state, want_time)) in got.iter().zip(expected) {
        assert_eq!(state, want_state, "published {got:?}");
        assert!(
            (time - want_time).abs() <= tolerance,
            "{state:?} at {time:e}, expected {want_time:e} (published {got:?})"
        );
    }
}

/// Probe coarse candidates directly so the test's own surface bisection
/// in `run_adc` cannot supply a missed landing.
#[test]
fn an_uncoupled_band_dates_timeout_at_entry_and_hysteresis_at_exit() {
    let model = ConnectAdc { tracking: false };
    let probe = |ctx: &mut CmContext, time, value| {
        ctx.time = time;
        ctx.set_input("in", analog(&[value]));
        ctx.set_evaluation_phase(EvaluationPhase::RollbackableProbe);
        model.evaluate(ctx).unwrap();
        model
            .candidate_event_time(ctx)
            .expect("land at the crossing")
    };
    for (from, slope) in [(0.0, 1.0e6), (3.0, -1.0e6)] {
        let input = |t| from + slope * t;
        let mut timed = context(
            &model,
            1,
            &[("vtlo", 1.0), ("vthi", 2.0), ("txdel", 100.0e-9)],
        );
        adc_step(&model, &mut timed, "in", 0.0, &[from], None);
        let mut on_edge = timed.clone();
        adc_step(&model, &mut on_edge, "in", 1.0e-6, &[input(1.0e-6)], None);
        // Resting on the edge cannot force an endless sequence of minimum
        // steps. Use the deadline unless the opposite edge comes first.
        assert!((probe(&mut on_edge, 1.5e-6, 1.5) - 1.1e-6).abs() < 1.0e-18);
        let exit = probe(&mut on_edge, 1.05e-6, input(3.0e-6));
        assert!((exit - 1.025e-6).abs() < 1.0e-18);
        let entry = probe(&mut timed, 1.5e-6, 1.5);
        assert!((entry - 1.0e-6).abs() < 1.0e-18);
        assert!(adc_step(&model, &mut timed, "in", entry, &[input(entry)], None).is_empty());
        let deadlines = timed.take_requested_breakpoints();
        assert_eq!(deadlines.len(), 1);
        let deadline = deadlines[0];
        assert!((deadline - 1.1e-6).abs() < 1.0e-18);
        let x = adc_step(&model, &mut timed, "in", deadline, &[input(deadline)], None);
        assert_times(&x, &[(DigitalState::Unknown, 1.1e-6)], 1.0e-18);

        let mut held = context(&model, 1, &[("vtlo", 1.0), ("vthi", 2.0)]);
        adc_step(&model, &mut held, "in", 0.0, &[from], None);
        let exit = probe(&mut held, 3.0e-6, input(3.0e-6));
        assert!((exit - 2.0e-6).abs() < 1.0e-18);
    }
}

/// A band of 1 V to 2 V with no timeout holds: a triangle 0 → 3 → 0 V at
/// 1 V/µs reads 1 where it rises through 2 V and 0 where it falls through
/// 1 V, and nothing where it enters the band.
#[test]
fn a_band_holds_its_decision_between_the_thresholds() {
    let model = ConnectAdc { tracking: false };
    let mut ctx = context(&model, 1, &[("vtlo", 1.0), ("vthi", 2.0)]);
    let triangle = |t: Value| {
        let t = t * 1.0e6;
        if t <= 3.0 { t } else { 6.0 - t }
    };
    let published = run_adc(&model, &mut ctx, "in", &triangle, None, 6.0e-6, 0.13e-6);
    assert_times(
        &published,
        &[
            (DigitalState::Zero, 0.0),
            (DigitalState::One, 2.0e-6),
            (DigitalState::Zero, 5.0e-6),
        ],
        1.0e-12,
    );
}

/// An input held inside the band reads X `txdel` after it entered, at that
/// instant exactly; with `txdel = 0` at the entry itself.
#[test]
fn an_input_held_in_the_band_reads_x_after_the_timeout() {
    let step = |t: Value| if t < 1.5e-6 { 0.0 } else { 1.5 };
    for (timeout, x_at) in [(100.0e-9, 1.6e-6), (0.0, 1.5e-6)] {
        let model = ConnectAdc { tracking: false };
        let mut ctx = context(
            &model,
            1,
            &[("vtlo", 1.0), ("vthi", 2.0), ("txdel", timeout)],
        );
        let published = run_adc(&model, &mut ctx, "in", &step, None, 3.0e-6, 0.13e-6);
        assert_times(
            &published,
            &[(DigitalState::Zero, 0.0), (DigitalState::Unknown, x_at)],
            1.0e-12,
        );
    }
}

/// Leaving the band before the deadline makes it stale: no X follows.
#[test]
fn leaving_the_band_before_the_deadline_publishes_no_x() {
    let model = ConnectAdc { tracking: false };
    let mut ctx = context(
        &model,
        1,
        &[("vtlo", 1.0), ("vthi", 2.0), ("txdel", 100.0e-9)],
    );
    let pulse = |t: Value| {
        if (1.5e-6..1.55e-6).contains(&t) {
            1.5
        } else {
            0.0
        }
    };
    let published = run_adc(&model, &mut ctx, "in", &pulse, None, 3.0e-6, 0.13e-6);
    assert_times(&published, &[(DigitalState::Zero, 0.0)], 0.0);
}

/// A deterministic pseudo-random sequence in `[0, 1)`.
fn random_trace(count: usize, mut seed: u64) -> Vec<Value> {
    (0..count)
        .map(|_| {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (seed >> 11) as Value / (1u64 << 53) as Value
        })
        .collect()
}

/// Two A/Ds stepped through one input trace publish the same events and
/// hold the same state at every point, and declare the same thresholds.
fn assert_adcs_identical(
    ours: (&dyn CodeModel, &mut CmContext),
    theirs: (&dyn CodeModel, &mut CmContext),
    inputs: &[Value],
    supplies: Option<&[Value]>,
) {
    let (ours, our_ctx) = ours;
    let (theirs, their_ctx) = theirs;
    // The law alone, as a coupled run's root decides it: with no root a
    // connect-rule converter dates its edges at the crossing instead
    // (`an_uncoupled_connect_adc_dates_its_edge_at_the_crossing`).
    our_ctx.bind_coupled_crossing_root();
    their_ctx.bind_coupled_crossing_root();
    for (step, input) in inputs.iter().enumerate() {
        let time = step as Value * 37.0e-9;
        let supply = supplies.map(|supplies| supplies[step]);
        let a = adc_step(ours, our_ctx, "in", time, &[*input], supply);
        let b = adc_step(theirs, their_ctx, "in", time, &[*input], supply);
        assert_eq!(a, b, "events at step {step}");
        assert_eq!(
            our_ctx.int_state(0),
            their_ctx.int_state(0),
            "state at step {step}"
        );
        assert_eq!(
            our_ctx.state(0).to_bits(),
            their_ctx.state(0).to_bits(),
            "compared quantity at step {step}"
        );
        let a = ours
            .analog_input_thresholds(our_ctx)
            .expect("ours declares");
        let b = theirs
            .analog_input_thresholds(their_ctx)
            .expect("theirs declares");
        assert_eq!(a.len(), b.len());
        for (a, b) in a.iter().zip(&b) {
            assert_eq!(
                (
                    &a.port,
                    a.element,
                    a.low.to_bits(),
                    a.high.to_bits(),
                    a.behavior
                ),
                (
                    &b.port,
                    b.element,
                    b.low.to_bits(),
                    b.high.to_bits(),
                    b.behavior
                )
            );
        }
        assert_eq!(
            ours.analog_threshold_input(our_ctx, "in", 0, *input)
                .to_bits(),
            theirs
                .analog_threshold_input(their_ctx, "in", 0, *input)
                .to_bits()
        );
    }
}

/// With no coupled root, a connect-rule A/D edge is a `cross()` event dated
/// at the crossing (VAMS-LRM 2.4 5.10.3.1). A probe of a candidate past the
/// crossing asks the stepper to land just past it, by half the window an
/// interpolated crossing is trusted to, and the edge is dated at the
/// crossing there, and on a candidate the stepper
/// could not cut. `adc_bridge` keeps ngspice-46's law and dates the same
/// edge at the first sample past the threshold
/// (icm/digital/adc_bridge/cfunc.mod:217-257).
#[test]
fn an_uncoupled_connect_adc_dates_its_edge_at_the_crossing() {
    let slope = 3.3 / 100.0e-9;
    let ramp = |t: Value| slope * t;
    let crossing = 1.2 / slope;
    let (start, candidate) = (36.0e-9, 36.5e-9);
    let delay = 1.0e-9;
    let ours = ConnectAdc { tracking: false };
    let mut ctx = context(&ours, 1, &[("vtlo", 1.2), ("vthi", 1.2), ("tdrise", delay)]);
    for time in [0.0, start] {
        assert!(adc_step(&ours, &mut ctx, "in", time, &[ramp(time)], None).len() <= 1);
    }
    let accepted = ctx.clone();

    ctx.time = candidate;
    ctx.set_input("in", analog(&[ramp(candidate)]));
    ctx.set_evaluation_phase(EvaluationPhase::RollbackableProbe);
    ours.evaluate(&mut ctx).expect("the probe evaluates");
    assert!(
        ctx.take_pending_events().is_empty(),
        "a probe publishes nothing"
    );
    let landing = ours
        .candidate_event_time(&ctx)
        .expect("a crossing inside the step asks for a landing");
    assert!(
        landing > crossing && landing - crossing <= 36.0 * f64::EPSILON * crossing,
        "lands 32 ulps past the crossing: {landing:e} vs {crossing:e}"
    );

    let one = |published: Vec<Published>| {
        assert_eq!(published.len(), 1, "{published:?}");
        assert_eq!(published[0].1, DigitalValue::one());
        published[0].2
    };
    for time in [landing, candidate] {
        let mut ctx = accepted.clone();
        let at = one(adc_step(&ours, &mut ctx, "in", time, &[ramp(time)], None));
        assert!(
            (at - (crossing + delay)).abs() <= 4.0 * f64::EPSILON * at,
            "accepted at {time:e}: the edge is dated at the crossing plus its delay, {at:e}"
        );
    }
    let mut landed = accepted.clone();
    landed.time = landing;
    landed.set_input("in", analog(&[ramp(landing)]));
    landed.set_evaluation_phase(EvaluationPhase::RollbackableProbe);
    ours.evaluate(&mut landed).expect("the probe evaluates");
    assert_eq!(
        ours.candidate_event_time(&landed),
        None,
        "the landing is the crossing"
    );

    let mut theirs = context(
        &AdcBridge,
        1,
        &[("in_low", 1.2), ("in_high", 1.2), ("rise_delay", delay)],
    );
    for time in [0.0, start] {
        adc_step(&AdcBridge, &mut theirs, "in", time, &[ramp(time)], None);
    }
    let at = one(adc_step(
        &AdcBridge,
        &mut theirs,
        "in",
        candidate,
        &[ramp(candidate)],
        None,
    ));
    assert_eq!(
        at,
        candidate + delay,
        "adc_bridge dates its edge at the sample"
    );
}

/// An accepted sample that reads its threshold exactly has not crossed it, as
/// a `cross()` has not fired on its root (VAMS-LRM 2.4 5.10.3.1), and as the
/// landing a root puts just past a crossing has. The A/D holds there, from
/// either side, and the next sample past the threshold publishes the edge,
/// dated at the sample that sat on it plus the edge's delay: where the edge
/// was dated when the sample on the threshold published it.
#[test]
fn a_connect_adc_sample_on_its_threshold_holds_until_one_is_past_it() {
    let delay = 1.0e-9;
    let (on, past) = (10.0e-9, 10.5e-9);
    let ours = ConnectAdc { tracking: false };
    for (from, beyond, state) in [
        (0.0, 1.3, DigitalState::One),
        (3.3, 1.1, DigitalState::Zero),
    ] {
        let mut ctx = context(
            &ours,
            1,
            &[
                ("vtlo", 1.2),
                ("vthi", 1.2),
                ("tdrise", delay),
                ("tdfall", delay),
            ],
        );
        adc_step(&ours, &mut ctx, "in", 0.0, &[from], None);
        let held = adc_step(&ours, &mut ctx, "in", on, &[1.2], None);
        assert!(
            held.is_empty(),
            "{from} V to the threshold published {held:?}"
        );
        assert_times(
            &adc_step(&ours, &mut ctx, "in", past, &[beyond], None),
            &[(state, on + delay)],
            4.0 * f64::EPSILON * on,
        );
    }
}

/// `txdel = 0` is `adc_bridge`, bit for bit, on a 50-point random trace.
#[test]
fn a_zero_timeout_is_adc_bridge() {
    let inputs: Vec<_> = random_trace(50, 7).into_iter().map(|u| 3.0 * u).collect();
    let ours = ConnectAdc { tracking: false };
    let mut our_ctx = context(
        &ours,
        1,
        &[
            ("vtlo", 1.0),
            ("vthi", 2.0),
            ("txdel", 0.0),
            ("tdrise", 1.0e-9),
            ("tdfall", 2.0e-9),
        ],
    );
    let mut their_ctx = context(
        &AdcBridge,
        1,
        &[
            ("in_low", 1.0),
            ("in_high", 2.0),
            ("rise_delay", 1.0e-9),
            ("fall_delay", 2.0e-9),
        ],
    );
    assert_adcs_identical(
        (&ours, &mut our_ctx),
        (&AdcBridge, &mut their_ctx),
        &inputs,
        None,
    );
}

/// A band whose edges both track the supply: with u held at 1.5 V and the
/// supply ramped 3 → 2 V over 1 µs, the band (0.4, 0.6)·V(sup) passes up
/// through u where 0.6·V(sup) = 1.5 V, at V(sup) = 2.5 V, t = 0.5 µs.
#[test]
fn a_tracking_band_reads_its_crossing_where_the_supply_moves_an_edge_through_the_input() {
    let model = ConnectAdc { tracking: true };
    let mut ctx = context(&model, 1, &[]);
    // Explicit thresholds are absolute volts; the tracked fractions are the
    // values a threshold carries when it is not given explicitly.
    ctx.set_param("vtlo", 0.4);
    ctx.set_param("vthi", 0.6);
    let thresholds = model
        .analog_input_thresholds(&ctx)
        .expect("declares thresholds");
    assert_eq!(thresholds.len(), 2, "one zero threshold per tracked edge");
    let held = |_: Value| 1.5;
    let supply = |t: Value| 3.0 - (t * 1.0e6).min(1.0);
    let published = run_adc(
        &model,
        &mut ctx,
        "in",
        &held,
        Some(&supply),
        1.0e-6,
        0.07e-6,
    );
    assert_times(
        &published,
        &[(DigitalState::Unknown, 0.0), (DigitalState::One, 0.5e-6)],
        2.0e-12,
    );
}

#[test]
fn tracking_band_uses_the_accepted_supply_after_a_probe_or_restart() {
    let adc = ConnectAdc { tracking: true };
    let bidi = ConnectBidi { tracking: true };
    let cases: [(&dyn CodeModel, &str); 2] = [(&adc, "in"), (&bidi, "sense")];
    for (model, port) in cases {
        let setup = || {
            let mut ctx = context(model, 1, &[("vtlo", 0.5), ("fthi", 0.6)]);
            if port == "sense" {
                ctx.set_input("d", InputValue::DigitalVector(vec![DigitalValue::high_z()]));
                ctx.set_other_digital_drivers("d", 0, DigitalValue::high_z(), 0.0);
            }
            ctx
        };
        let mut ctx = setup();
        adc_step(model, &mut ctx, port, 0.0, &[1.5], Some(3.0));
        adc_step(model, &mut ctx, port, 0.4e-6, &[1.5], Some(2.6));
        let saved = ctx.checkpoint_state();
        let mut resumed = setup();
        resumed.restore_checkpoint_state(&saved).unwrap();
        for path in [&mut ctx, &mut resumed] {
            for (time, supply) in [(0.9e-6, 2.1), (0.7e-6, 2.3)] {
                path.time = time;
                path.set_input(port, analog(&[1.5]));
                set_supply(path, Some(supply));
                path.set_evaluation_phase(EvaluationPhase::RollbackableProbe);
                model.evaluate(path).unwrap();
                let landing = model.candidate_event_time(path).unwrap();
                assert!((landing - 0.5e-6).abs() < 1.0e-20, "{landing:e}");
                assert_eq!(path.checkpoint_state().state, saved.state);
            }
            let edge = adc_step(model, path, port, 0.7e-6, &[1.5], Some(2.3));
            assert_times(&edge, &[(DigitalState::One, 0.5e-6)], 1.0e-20);
        }
    }
}

/// Below `vsupmin` a tracking A/D reads X at the localized supply crossing,
/// and recovers when the supply does.
#[test]
fn an_unpowered_converter_reads_x() {
    let model = ConnectAdc { tracking: true };
    let mut ctx = context(&model, 1, &[("vsupmin", 1.0)]);
    let low = |_: Value| 0.0;
    let supply = |t: Value| 3.0 - 3.0 * (t * 1.0e6).min(1.0) + 3.0 * (t * 1.0e6 - 1.0).max(0.0);
    let published = run_adc(&model, &mut ctx, "in", &low, Some(&supply), 2.0e-6, 0.09e-6);
    // V(sup) = 1 V at 2/3 µs falling and 4/3 µs rising.
    assert_times(
        &published,
        &[
            (DigitalState::Zero, 0.0),
            (DigitalState::Unknown, 2.0e-6 / 3.0),
            (DigitalState::Zero, 4.0e-6 / 3.0),
        ],
        2.0e-12,
    );
}

//=============================================================================
// D/A
//=============================================================================

/// Evaluate a D/A at `time` with `bits` on its input (each changed at
/// `event`) as an accepted point, and advance its state. Returns each
/// element's Norton pair `(-G·level, G)`.
fn dac_step(
    model: &dyn CodeModel,
    ctx: &mut CmContext,
    time: Value,
    bits: &[DigitalValue],
    event: Option<Value>,
    supply: Option<Value>,
) -> Vec<(Value, Value)> {
    let pairs = dac_evaluate(model, ctx, time, bits, event, supply);
    ctx.advance_state();
    pairs
}

/// [`dac_step`] without accepting the point.
fn dac_evaluate(
    model: &dyn CodeModel,
    ctx: &mut CmContext,
    time: Value,
    bits: &[DigitalValue],
    event: Option<Value>,
    supply: Option<Value>,
) -> Vec<(Value, Value)> {
    ctx.time = time;
    ctx.set_input("in", InputValue::DigitalVector(bits.to_vec()));
    ctx.set_input_digital_vector_event_times("in", vec![event; bits.len()]);
    set_supply(ctx, supply);
    ctx.set_evaluation_phase(EvaluationPhase::AcceptedStep);
    model.evaluate(ctx).expect("the converter evaluates");
    (0..bits.len())
        .map(|index| {
            (
                ctx.output_vector_value("out", index),
                ctx.partial_vector_value("out", index),
            )
        })
        .collect()
}

/// The Thevenin level a Norton pair stands for.
fn level((value, conductance): (Value, Value)) -> Value {
    -value / conductance
}

/// A D/A driving `cap` from 0 V through each edge: the instants the node
/// crosses `fraction` of the swing after a rise to 1 at 10 ns and a fall to
/// 0 at 300 ns. The node is integrated exactly between points, the drive
/// at each point's end held over the step (the edge point is the left
/// limit, so the edge acts from the first point after it).
fn rc_crossings(model: &dyn CodeModel, ctx: &mut CmContext, cap: Value) -> (Value, Value) {
    let step = 2.0e-12;
    let mut node = 0.0;
    let (mut rise, mut fall) = (None, None);
    let mut time = 0.0;
    let vhi = 3.3;
    while time < 600.0e-9 {
        let (bit, event) = if time < 10.0e-9 {
            (DigitalValue::zero(), None)
        } else if time < 300.0e-9 {
            (DigitalValue::one(), Some(10.0e-9))
        } else {
            (DigitalValue::zero(), Some(300.0e-9))
        };
        let pair = dac_step(model, ctx, time, &[bit], event, None)[0];
        let source = level(pair);
        let before = node;
        node = source + (node - source) * (-pair.1 * step / cap).exp();
        let interpolate = |threshold: Value| time + step * (threshold - before) / (node - before);
        let high = 0.632 * vhi;
        let low = 0.368 * vhi;
        if rise.is_none() && before < high && node >= high {
            rise = Some(interpolate(high) - 10.0e-9);
        }
        if fall.is_none() && time >= 300.0e-9 && before > low && node <= low {
            fall = Some(interpolate(low) - 300.0e-9);
        }
        time += step;
    }
    (rise.expect("the node rises"), fall.expect("the node falls"))
}

/// Per-state resistance: `rhi` 10 Ω and `rlo` 5 Ω into 1 nF give τ = 10 ns
/// for the rise and 5 ns for the fall; an X behind `rx` 50 Ω at `vx` 1.65 V
/// into 1 kΩ sits at 1.65·1000/1050.
#[test]
fn each_state_drives_through_its_own_resistance() {
    let model = ConnectDac { tracking: false };
    let mut ctx = context(&model, 1, &[("vhi", 3.3), ("rhi", 10.0), ("rlo", 5.0)]);
    let (rise, fall) = rc_crossings(&model, &mut ctx, 1.0e-9);
    // The 63.2% point of an exponential is ln(1/0.368) τ = 0.99967 τ.
    assert!(
        (rise - 10.0e-9).abs() <= 1.0e-3 * 10.0e-9,
        "rise τ {rise:e}"
    );
    assert!((fall - 5.0e-9).abs() <= 1.0e-3 * 5.0e-9, "fall τ {fall:e}");

    let mut ctx = context(&model, 1, &[("vhi", 3.3), ("vx", 1.65), ("rx", 50.0)]);
    ctx.analysis = AnalysisType::DcOp;
    let (value, g) = dac_step(
        &model,
        &mut ctx,
        0.0,
        &[DigitalValue::unknown()],
        None,
        None,
    )[0];
    // G·(V − Vs) + V/R = 0 with the stamp's I = value + G·V.
    let node = -value / (g + 1.0 / 1000.0);
    assert!(
        (node - 1.65 * 1000.0 / 1050.0).abs() <= 1.0e-12,
        "X node {node}"
    );
}

/// A design that never initialises its boundary output drives it with X. With
/// no `vx` given that is the level midway between `vlo` and `vhi`: here 3 V
/// behind the 20 Ω default, a stamp rather than a refusal.
#[test]
fn an_unknown_drives_midway_between_the_levels_by_default() {
    let model = ConnectDac { tracking: false };
    let mut ctx = context(&model, 1, &[("vlo", 1.0), ("vhi", 5.0)]);
    ctx.analysis = AnalysisType::DcOp;
    let (value, g) = dac_step(
        &model,
        &mut ctx,
        0.0,
        &[DigitalValue::unknown()],
        None,
        None,
    )[0];
    assert!((g - 1.0 / 20.0).abs() <= 1.0e-15, "conductance {g}");
    assert!((-value / g - 3.0).abs() <= 1.0e-12, "level {}", -value / g);
}

/// `transition()` shaping: with 10 ns edges, a fall 5 ns into a rise starts
/// from half the swing and still takes the full 10 ns, ending at 25 ns, not
/// at 20 ns as a constant slope would.
#[test]
fn an_interrupted_change_restarts_from_the_present_level_and_takes_its_full_time() {
    let model = ConnectDac { tracking: false };
    let mut ctx = context(
        &model,
        1,
        &[("vhi", 3.3), ("trise", 10.0e-9), ("tfall", 10.0e-9)],
    );
    let zero = DigitalValue::zero();
    let one = DigitalValue::one();
    let at = |ctx: &mut CmContext, time, bit, event| {
        level(dac_step(&model, ctx, time, &[bit], event, None)[0])
    };
    assert_eq!(at(&mut ctx, 0.0, zero, None), 0.0);
    assert_eq!(at(&mut ctx, 10.0e-9, one, Some(10.0e-9)), 0.0);
    assert_breakpoints(&mut ctx, &[20.0e-9]);
    let mid = at(&mut ctx, 15.0e-9, zero, Some(15.0e-9));
    assert!((mid - 1.65).abs() < 1.0e-12, "the fall starts from {mid}");
    assert_breakpoints(&mut ctx, &[25.0e-9]);
    let quarter = at(&mut ctx, 20.0e-9, zero, Some(15.0e-9));
    assert!((quarter - 0.825).abs() < 1.0e-12, "halfway down: {quarter}");
    let end = at(&mut ctx, 25.0e-9, zero, Some(15.0e-9));
    assert!(end.abs() < 1.0e-12, "down at 25 ns: {end}");
}

fn assert_breakpoints(ctx: &mut CmContext, expected: &[Value]) {
    let got = ctx.take_requested_breakpoints();
    assert_eq!(got.len(), expected.len(), "breakpoints {got:?}");
    for (got, expected) in got.iter().zip(expected) {
        assert!(
            (got - expected).abs() <= 1.0e-21,
            "breakpoint {got:e}, expected {expected:e}"
        );
    }
}

#[test]
fn a_fixed_level_still_needs_the_end_of_a_conductance_change() {
    let model = ConnectDac { tracking: false };
    let conductance = |ctx: &mut CmContext, time, value| {
        let event = (time > 0.0).then_some(10.0e-9);
        dac_step(&model, ctx, time, &[value], event, None)[0].1
    };
    let mut ctx = context(&model, 1, &[("trise", 4.0e-9)]);
    let pull = DigitalValue::new(DigitalState::OneR, DigitalStrength::Resistive);
    conductance(&mut ctx, 0.0, DigitalValue::one());
    assert_eq!(conductance(&mut ctx, 10.0e-9, pull), 1.0 / 20.0);
    assert_breakpoints(&mut ctx, &[14.0e-9]);
    let middle = (1.0 / 20.0 + 1.0 / 1.0e4) / 2.0;
    assert!((conductance(&mut ctx, 12.0e-9, pull) - middle).abs() < 1.0e-14);
    assert_eq!(conductance(&mut ctx, 15.0e-9, pull), 1.0 / 1.0e4);

    // X and Z share a level by default. Releasing the net still opens
    // the branch immediately after the left limit, even with finite trise.
    let mut ctx = context(&model, 1, &[("trise", 4.0e-9)]);
    let z = DigitalValue::high_z();
    conductance(&mut ctx, 0.0, DigitalValue::unknown());
    let done = 10.0e-9 + OFFICIAL_BRIDGE_TIMING_MIN;
    assert_eq!(conductance(&mut ctx, 10.0e-9, z), 1.0 / 20.0);
    assert_breakpoints(&mut ctx, &[done]);
    assert_eq!(conductance(&mut ctx, done, z), 0.0);
}

/// `tdelay` holds the old drive until the change starts, and asks the
/// stepper to land on the start.
#[test]
fn a_delayed_change_starts_tdelay_after_its_event() {
    let model = ConnectDac { tracking: false };
    let mut ctx = context(
        &model,
        1,
        &[("vhi", 3.3), ("trise", 10.0e-9), ("tdelay", 3.0e-9)],
    );
    let one = DigitalValue::one();
    let at = |ctx: &mut CmContext, time, bit, event| {
        level(dac_step(&model, ctx, time, &[bit], event, None)[0])
    };
    let start = 10.0e-9 + 3.0e-9;
    assert_eq!(at(&mut ctx, 0.0, DigitalValue::zero(), None), 0.0);
    assert_eq!(at(&mut ctx, 10.0e-9, one, Some(10.0e-9)), 0.0);
    assert_breakpoints(&mut ctx, &[start]);
    assert_eq!(at(&mut ctx, 12.0e-9, one, Some(10.0e-9)), 0.0);
    assert_eq!(
        at(&mut ctx, start, one, Some(10.0e-9)),
        0.0,
        "left limit at the start"
    );
    assert_breakpoints(&mut ctx, &[start, start + 10.0e-9]);
    let early = at(&mut ctx, start + 1.0e-9, one, Some(10.0e-9));
    assert!(
        (early - 0.33).abs() < 1.0e-12,
        "a tenth of the way: {early}"
    );
}

/// The node several driver elements tie together: `Σ G·V / Σ G`, with an
/// optional resistor to a rail.
fn tied_node(pairs: &[(Value, Value)], pull: Option<(Value, Value)>) -> Value {
    let (mut current, mut conductance) = (0.0, 0.0);
    for (value, g) in pairs {
        current -= value;
        conductance += g;
    }
    if let Some((rail, resistance)) = pull {
        current += rail / resistance;
        conductance += 1.0 / resistance;
    }
    current / conductance
}

/// Driver-sensitive conversion: each driver is its own Thevenin branch.
/// A resistive 1 (`rpull` 10 kΩ) against a strong 0 (20 Ω) sits at
/// 3.3·20/10020; a weak 1 at 3.3·(1/100k)/(1/100k + 1/20); a strong 1
/// against a strong 0 with a 2.2 kΩ pull-up at 3.3·(1/20 + 1/2200)/(2/20 +
/// 1/2200).
#[test]
fn each_driver_converts_at_its_own_strength() {
    let model = ConnectDac { tracking: false };
    let mut ctx = context(&model, 2, &[("vhi", 3.3)]);
    ctx.analysis = AnalysisType::DcOp;
    let resistive_one = DigitalValue::new(DigitalState::OneR, DigitalStrength::Resistive);
    let pairs = dac_step(
        &model,
        &mut ctx,
        0.0,
        &[resistive_one, DigitalValue::zero()],
        None,
        None,
    );
    let node = tied_node(&pairs, None);
    assert!((node - 3.3 * 20.0 / 10_020.0).abs() <= 1.0e-6, "{node}");

    let pairs = dac_step(
        &model,
        &mut ctx,
        0.0,
        &[DigitalValue::one(), DigitalValue::zero()],
        None,
        None,
    );
    let node = tied_node(&pairs, Some((3.3, 2200.0)));
    let expected = 3.3 * (1.0 / 20.0 + 1.0 / 2200.0) / (2.0 / 20.0 + 1.0 / 2200.0);
    assert!((node - expected).abs() <= 1.0e-9, "{node} vs {expected}");
    assert!((expected - 1.6575).abs() < 1.0e-4);

    // Weak and supply strength reach the converter from HDL drive strengths.
    let law = DacLaw::from_params(&ctx, model.name(), false).expect("the law resolves");
    let weak = conductance(law.resistance(DriveState::One, ConverterStrength::Weak));
    let strong = conductance(law.resistance(DriveState::Zero, ConverterStrength::Strong));
    let node = 3.3 * weak / (weak + strong);
    assert!((node - 0.660e-3).abs() <= 1.0e-6, "{node}");
    use ConverterStrength as S;
    let table = [
        (DriveState::Zero, S::Supply, 2.0),
        (DriveState::One, S::Supply, 2.0),
        (DriveState::Unknown, S::Supply, 20.0),
        (DriveState::Unknown, S::Strong, 20.0),
        (DriveState::Unknown, S::Pull, 1.0e4),
        (DriveState::Unknown, S::Weak, 1.0e5),
        (DriveState::One, S::HighZ, Value::INFINITY),
        (DriveState::HighZ, S::Strong, Value::INFINITY),
        (DriveState::Zero, S::Undetermined, 20.0),
    ];
    for (state, strength, resistance) in table {
        assert_eq!(
            law.resistance(state, strength),
            resistance,
            "{state:?} {strength:?}"
        );
    }
}

/// The small-signal stamp of a held 1 is `G = 1/rhi`; tracking the supply
/// adds `−G` from it (`vhi` at its default, the whole supply) and `−0` for an
/// explicit `vhi`; Z behind `rz = inf` stamps nothing; the thermal noise is
/// `4kT/R`.
#[test]
fn the_held_stamp_is_the_drive_resistance_and_its_supply_partial() {
    let model = ConnectDac { tracking: true };
    for (explicit, partial) in [(false, -0.1), (true, 0.0)] {
        let params: &[(&str, Value)] = if explicit {
            &[("vhi", 3.3), ("rhi", 10.0)]
        } else {
            &[("rhi", 10.0)]
        };
        let mut ctx = context(&model, 1, params);
        ctx.analysis = AnalysisType::Ac;
        let (value, g) = dac_step(
            &model,
            &mut ctx,
            0.0,
            &[DigitalValue::one()],
            None,
            Some(3.3),
        )[0];
        assert_eq!(g, 0.1);
        assert!((value + 0.1 * 3.3).abs() < 1.0e-15);
        let partials = model.output_vector_input_partials(&ctx, "out", 0);
        assert_eq!(partials.len(), 1);
        assert_eq!(partials[0].0, "sup");
        assert_eq!(partials[0].1, partial);
        let noise = model.converter_noise_conductances(&ctx);
        assert_eq!(noise.len(), 1);
        let density = BOLTZMANN_4KT * noise[0].1;
        assert!((density - BOLTZMANN_4KT / 10.0).abs() <= 1.0e-12 * density);

        let (_, g) = dac_step(
            &model,
            &mut ctx,
            0.0,
            &[DigitalValue::high_z()],
            None,
            Some(3.3),
        )[0];
        assert_eq!(g, 0.0);
        assert!(
            model
                .output_vector_input_partials(&ctx, "out", 0)
                .is_empty()
        );
        assert!(model.converter_noise_conductances(&ctx).is_empty());
    }
}

/// Below `vsupmin` a tracking D/A drives `vlo` through `rx`.
#[test]
fn an_unpowered_dac_drives_low_through_rx() {
    let model = ConnectDac { tracking: true };
    let mut ctx = context(&model, 1, &[("vsupmin", 1.0), ("rx", 50.0)]);
    ctx.analysis = AnalysisType::DcOp;
    let thresholds = model.analog_input_thresholds(&ctx).expect("declares");
    assert_eq!(thresholds.len(), 1);
    assert_eq!(
        (thresholds[0].port.as_str(), thresholds[0].low),
        ("sup", 1.0)
    );
    let (value, g) = dac_step(
        &model,
        &mut ctx,
        0.0,
        &[DigitalValue::one()],
        None,
        Some(0.5),
    )[0];
    assert_eq!((value, g), (0.0, 1.0 / 50.0));
}

fn tracking_drive(
    model: &dyn CodeModel,
    port: &str,
    ctx: &mut CmContext,
    time: Value,
    supply: Value,
    (bit, event): (DigitalValue, Option<Value>),
    phase: EvaluationPhase,
) -> (Value, Value) {
    ctx.time = time;
    set_supply(ctx, Some(supply));
    ctx.set_input(port, InputValue::DigitalVector(vec![bit]));
    if port == "d" {
        ctx.set_other_digital_drivers(port, 0, bit, event.unwrap_or(0.0));
        ctx.set_input("sense", analog(&[0.0]));
    } else if event.is_some() {
        ctx.set_input_digital_vector_event_times(port, vec![event]);
    }
    ctx.set_evaluation_phase(phase);
    model.evaluate(ctx).unwrap();
    if phase == EvaluationPhase::AcceptedStep {
        ctx.take_pending_events();
        ctx.advance_state();
    }
    (
        ctx.output_vector_value("out", 0),
        ctx.partial_vector_value("out", 0),
    )
}

#[test]
fn a_moving_supply_cannot_retime_a_change_to_an_absolute_x_or_z() {
    let dac = ConnectDac { tracking: true };
    let bidi = ConnectBidi { tracking: true };
    let cases: [(&dyn CodeModel, &str); 2] = [(&dac, "in"), (&bidi, "d")];
    let params = [
        ("vx", 1.8),
        ("vz", 1.8),
        ("rx", 100.0),
        ("rz", 100.0),
        ("trise", 4.0e-9),
        ("tfall", 1.0e-9),
    ];
    let start = 10.0e-9;
    let accept = EvaluationPhase::AcceptedStep;
    for (model, port) in cases {
        for target in [DigitalValue::unknown(), DigitalValue::high_z()] {
            for (before, after, duration) in [(3.3, 1.0, 1.0e-9), (1.0, 3.3, 4.0e-9)] {
                let mut ctx = context(model, 1, &params);
                let high = (DigitalValue::one(), None);
                tracking_drive(model, port, &mut ctx, 0.0, before, high, accept);
                let edge = (target, Some(start));
                let sample = |ctx: &mut CmContext, fraction, supply, phase| {
                    let time = start + fraction * duration;
                    tracking_drive(model, port, ctx, time, supply, edge, phase)
                };
                sample(&mut ctx, 0.0, before, accept);
                assert_breakpoints(&mut ctx, &[start + duration]);
                let saved = ctx.checkpoint_state();
                sample(&mut ctx, 0.75, after, EvaluationPhase::RollbackableProbe);
                assert_eq!(ctx.checkpoint_state().state, saved.state);
                let mut resumed = context(model, 1, &params);
                resumed.restore_checkpoint_state(&saved).unwrap();
                for path in [&mut ctx, &mut resumed] {
                    // The starting level tracks the rail, but the elapsed
                    // fraction and the conductance keep the original timing.
                    let mid = sample(path, 0.5, after, accept);
                    assert!((level(mid) - (after + 1.8) / 2.0).abs() < 1.0e-12);
                    assert!((mid.1 - 0.03).abs() < 1.0e-12);
                    assert_breakpoints(path, &[start + duration]);
                    for (fraction, rail) in [(1.5, before), (2.0, after)] {
                        let end = sample(path, fraction, rail, accept);
                        assert!((level(end) - 1.8).abs() < 1.0e-12);
                        assert_eq!(end.1, 0.01);
                        assert_breakpoints(path, &[]);
                    }
                }
            }
        }
    }
}

#[test]
fn a_delayed_power_change_keeps_its_deadline_across_probes_and_restart() {
    let dac = ConnectDac { tracking: true };
    let bidi = ConnectBidi { tracking: true };
    let delay = 3.0e-9;
    let params = [
        ("vsupmin", 1.0),
        ("rx", 50.0),
        ("tdelay", delay),
        ("trise", 1.0e-9),
        ("tfall", 1.0e-9),
    ];
    let cases: [(&dyn CodeModel, &str); 2] = [(&dac, "in"), (&bidi, "d")];
    for (model, port) in cases {
        let high = (DigitalValue::one(), None);
        let sample = |ctx: &mut CmContext, time, supply, phase| {
            tracking_drive(model, port, ctx, time, supply, high, phase)
        };
        let accept = EvaluationPhase::AcceptedStep;
        let mut ctx = context(model, 1, &params);
        let low = (0.0, 1.0 / 50.0);
        assert_eq!(sample(&mut ctx, 0.0, 0.5, accept), low);
        assert_eq!(dac_previous_supply(&ctx), Some(0.5));
        let start = 10.0e-9 + delay;
        assert_eq!(sample(&mut ctx, 10.0e-9, 3.3, accept), low);
        assert_eq!(ctx.take_requested_breakpoints(), [start]);
        let saved = ctx.checkpoint_state();
        sample(&mut ctx, 12.0e-9, 0.5, EvaluationPhase::RollbackableProbe);
        assert_eq!(ctx.checkpoint_state().state, saved.state);
        assert!(ctx.take_requested_breakpoints().is_empty());
        let mut resumed = context(model, 1, &params);
        resumed.restore_checkpoint_state(&saved).unwrap();
        // The earlier two slots held an off flag and a positive timestamp.
        // Restoring that image still honors the pending delay.
        let mut legacy = saved;
        let base = legacy.state.len() - 2;
        for values in [&mut legacy.state, &mut legacy.state_prev] {
            values[base] = 0.0;
            values[base + 1] = 10.0e-9;
        }
        let mut older = context(model, 1, &params);
        older.restore_checkpoint_state(&legacy).unwrap();
        for path in [&mut ctx, &mut resumed, &mut older] {
            assert_eq!(sample(path, 11.0e-9, 3.3, accept), low);
            assert_eq!(path.take_requested_breakpoints(), [start]);
            assert_eq!(sample(path, start, 3.3, accept), low);
            assert_eq!(
                sample(path, 15.0e-9, 3.3, accept),
                (-3.3 * (1.0 / 20.0), 1.0 / 20.0)
            );
            // The high level tracks the live supply until the delayed fall.
            assert_eq!(sample(path, 20.0e-9, 0.5, accept).1, 1.0 / 20.0);
            assert_eq!(sample(path, 20.0e-9 + delay, 0.5, accept).1, 1.0 / 20.0);
            assert_eq!(sample(path, 25.0e-9, 0.5, accept), low);
        }
    }
}

#[test]
fn a_new_input_during_power_recovery_gets_its_own_delay() {
    let model = ConnectDac { tracking: true };
    let mut ctx = context(&model, 1, &[("vsupmin", 1.0), ("tdelay", 3.0e-9)]);
    let low = DigitalValue::zero();
    let high = DigitalValue::one();
    let mut sample = |time, supply, bit, event| {
        level(dac_step(&model, &mut ctx, time, &[bit], event, Some(supply))[0])
    };
    assert_eq!(sample(0.0, 0.5, low, None), 0.0);
    assert_eq!(sample(10.0e-9, 3.3, low, None), 0.0);
    for time in [12.0e-9, 14.0e-9] {
        assert_eq!(sample(time, 3.3, high, Some(12.0e-9)), 0.0);
    }
    assert!((sample(16.0e-9, 3.3, high, Some(12.0e-9)) - 3.3).abs() < 1.0e-12);
}

/// A zero-time edge is a discontinuity *after* its instant: the converter
/// drives the analog solution at the edge's own timepoint with the level and
/// the impedance it had before it, and with the new ones from the first
/// instant after it, as ngspice-46 `dac_bridge` keeps the previous input in
/// force for the whole step when the analog point is the input change. A
/// release and a seize keep the left limit the same way.
#[test]
fn a_zero_time_edge_drives_its_own_timepoint_with_the_left_limit() {
    let model = ConnectDac { tracking: false };
    let mut ctx = context(&model, 1, &[("vhi", 3.3)]);
    let g = 1.0 / 20.0;
    let mut step = |time: Value, bit: DigitalValue, event: Option<Value>| {
        let pair = dac_evaluate(&model, &mut ctx, time, &[bit], event, None)[0];
        ctx.advance_state();
        pair
    };
    assert_eq!(step(0.0, DigitalValue::zero(), None), (-0.0, g));
    assert_eq!(
        step(5.0e-9, DigitalValue::one(), Some(5.0e-9)),
        (-0.0, g),
        "the solution at the edge is the left limit"
    );
    assert_eq!(
        step(5.1e-9, DigitalValue::one(), Some(5.0e-9)),
        (-g * 3.3, g)
    );
    assert_eq!(
        step(7.0e-9, DigitalValue::high_z(), Some(7.0e-9)),
        (-g * 3.3, g),
        "a release keeps the impedance it had before it on its own timepoint"
    );
    let (_, released) = step(7.1e-9, DigitalValue::high_z(), Some(7.0e-9));
    assert_eq!(released, 0.0, "and lets go of the net after it");
    let (_, held) = step(9.0e-9, DigitalValue::zero(), Some(9.0e-9));
    assert_eq!(
        held, 0.0,
        "a seize keeps the net released on its own timepoint"
    );
    assert_eq!(step(9.1e-9, DigitalValue::zero(), Some(9.0e-9)), (-0.0, g));
}

//=============================================================================
// Bidirectional
//=============================================================================

/// A port driving 0 against a 2.2 kΩ pull-up reads its own V_OL =
/// 3.3·20/2220 through the receiving half, which publishes 0; released, the
/// pull-up takes the node to 3.3 V and the port reads 1.
#[test]
fn a_bidirectional_port_drives_and_reads_its_own_node() {
    let model = ConnectBidi { tracking: false };
    let mut ctx = context(&model, 1, &[("vhi", 3.3), ("vtlo", 1.65), ("vthi", 1.65)]);
    let mut published = Vec::new();
    for (time, bit) in [
        (0.0, DigitalValue::zero()),
        (10.0e-9, DigitalValue::high_z()),
    ] {
        ctx.time = time;
        // The port's own drive reaches the converter as the other drivers of
        // `d`; the resolved input, which carries the receiving half's own
        // output, is never what the driving half converts.
        ctx.set_input("d", InputValue::DigitalVector(vec![DigitalValue::one()]));
        ctx.set_other_digital_drivers("d", 0, bit, time);
        // Solve the node against the pull-up with the drive as stamped.
        let mut node = 3.3;
        for _ in 0..3 {
            ctx.set_input("sense", analog(&[node]));
            ctx.set_evaluation_phase(EvaluationPhase::RollbackableProbe);
            model.evaluate(&mut ctx).expect("evaluates");
            let pair = (
                ctx.output_vector_value("out", 0),
                ctx.partial_vector_value("out", 0),
            );
            node = tied_node(&[pair], Some((3.3, 2200.0)));
        }
        ctx.set_input("sense", analog(&[node]));
        ctx.set_evaluation_phase(EvaluationPhase::AcceptedStep);
        model.evaluate(&mut ctx).expect("evaluates");
        published.extend(
            ctx.take_pending_events()
                .into_iter()
                .map(|e| e.values[0].state),
        );
        if time == 0.0 {
            assert!((node - 3.3 * 20.0 / 2220.0).abs() <= 1.0e-12, "V_OL {node}");
        }
        ctx.advance_state();
        // The released level arrives at the point after the edge.
        if time > 0.0 {
            ctx.time = time + 1.0e-9;
            ctx.set_input("sense", analog(&[3.3]));
            model.evaluate(&mut ctx).expect("evaluates");
            assert_eq!(ctx.partial_vector_value("out", 0), 0.0, "released");
            published.extend(
                ctx.take_pending_events()
                    .into_iter()
                    .map(|e| e.values[0].state),
            );
            ctx.advance_state();
        }
    }
    assert_eq!(published, vec![DigitalState::Zero, DigitalState::One]);
    assert_eq!(model.converter_noise_conductances(&ctx), Vec::new());

    let tracking = ConnectBidi { tracking: true };
    let ctx = context(&tracking, 1, &[("vtlo", 1.0), ("vsupmin", 1.0)]);
    let thresholds = tracking.analog_input_thresholds(&ctx).expect("declares");
    let ports: Vec<_> = thresholds.iter().map(|t| t.port.as_str()).collect();
    assert_eq!(ports, ["sense", "sense", "sup"]);
    let names: Vec<_> = tracking.ports().iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["d", "out", "sense", "sup"]);
    assert!(tracking.output_vector_input_partials(&ctx, "out", 0).len() <= 1);
    assert_eq!(tracking.analog_threshold_input(&ctx, "sup", 0, 2.0), 2.0);
}

/// A released bidirectional converter's receiving half is the one-way A/D
/// with no coupled root: a probe past the crossing asks the stepper to land
/// just past it, and the edge is dated at the crossing
/// there and on a candidate the stepper could not cut
/// (`an_uncoupled_connect_adc_dates_its_edge_at_the_crossing`). The probe
/// publishes nothing, and the driving half stays released throughout.
#[test]
fn an_uncoupled_connect_bidir_dates_its_edge_at_the_crossing() {
    let slope = 3.3 / 100.0e-9;
    let ramp = |t: Value| slope * t;
    let crossing = 1.2 / slope;
    let (start, candidate) = (36.0e-9, 36.5e-9);
    let delay = 1.0e-9;
    let model = ConnectBidi { tracking: false };
    let mut ctx = context(
        &model,
        1,
        &[("vtlo", 1.2), ("vthi", 1.2), ("tdrise", delay)],
    );
    ctx.set_input("d", InputValue::DigitalVector(vec![DigitalValue::high_z()]));
    ctx.set_other_digital_drivers("d", 0, DigitalValue::high_z(), 0.0);
    for time in [0.0, start] {
        assert!(adc_step(&model, &mut ctx, "sense", time, &[ramp(time)], None).len() <= 1);
    }
    let accepted = ctx.clone();

    ctx.time = candidate;
    ctx.set_input("sense", analog(&[ramp(candidate)]));
    ctx.set_evaluation_phase(EvaluationPhase::RollbackableProbe);
    model.evaluate(&mut ctx).expect("the probe evaluates");
    assert!(
        ctx.take_pending_events().is_empty(),
        "a probe publishes nothing"
    );
    assert_eq!(ctx.partial_vector_value("out", 0), 0.0, "released");
    let landing = model
        .candidate_event_time(&ctx)
        .expect("a crossing inside the step asks for a landing");
    assert!(
        landing > crossing && landing - crossing <= 36.0 * f64::EPSILON * crossing,
        "lands 32 ulps past the crossing: {landing:e} vs {crossing:e}"
    );

    for time in [landing, candidate] {
        let mut ctx = accepted.clone();
        let published = adc_step(&model, &mut ctx, "sense", time, &[ramp(time)], None);
        assert_eq!(published.len(), 1, "{published:?}");
        assert_eq!(published[0].1, DigitalValue::one());
        let at = published[0].2;
        assert!(
            (at - (crossing + delay)).abs() <= 4.0 * f64::EPSILON * at,
            "accepted at {time:e}: the edge is dated at the crossing plus its delay, {at:e}"
        );
        assert_eq!(ctx.partial_vector_value("out", 0), 0.0, "released");
    }
}
