use super::*;

/// The two states after `a` time constants in which the input runs from
/// `input[0]` to `input[1]` in a straight line, by the classical Runge-Kutta
/// rule on the network's own equations. With 4000 steps or more its error is
/// below 1e-12 of the largest current for the lengths used here.
pub(in crate::engine::transient::bjt) fn integrated(
    states: [f64; 2],
    input: [f64; 2],
    a: f64,
) -> [f64; 2] {
    follow(states, a, |s| input[0] + (input[1] - input[0]) * (s / a))
}

fn follow(mut x: [f64; 2], a: f64, input: impl Fn(f64) -> f64) -> [f64; 2] {
    let steps = 4000 * a.ceil() as usize;
    let h = a / steps as f64;
    let slope = |s: f64, [x1, x2]: [f64; 2]| [input(s) - x2, 3.0 * (x1 - x2)];
    let along = |x: [f64; 2], k: [f64; 2], h: f64| [x[0] + h * k[0], x[1] + h * k[1]];
    for i in 0..steps {
        let s = i as f64 * h;
        let k1 = slope(s, x);
        let k2 = slope(s + 0.5 * h, along(x, k1, 0.5 * h));
        let k3 = slope(s + 0.5 * h, along(x, k2, 0.5 * h));
        let k4 = slope(s + h, along(x, k3, h));
        for j in 0..2 {
            x[j] += h / 6.0 * (k1[j] + 2.0 * (k2[j] + k3[j]) + k4[j]);
        }
    }
    x
}

const DELAY: f64 = 1.7e-10;

fn moving() -> ExcessPhaseState {
    ExcessPhaseState {
        time: 3e-9,
        delay: DELAY,
        input: 2e-3,
        states: [1.4e-3, 0.9e-3],
        previous_dt: 0.0,
        previous_input: 0.0,
    }
}

/// A step gives the network's own states at its end, whatever its length, and
/// the slope is the derivative of what it adds to the transport current.
#[test]
fn a_step_is_the_exact_response_to_a_straight_line() {
    let start = moving();
    for a in [1e-3, 0.1, 1.0, 5.0, 40.0, 60.0] {
        let time = start.time + a * DELAY;
        let input = -1e-3;
        let step = start.step(time, input).unwrap();
        // The clock's own rounding at 3 ns moves a step of 0.17 ps by 2e-12
        // of itself.
        let expected = integrated(start.states, [start.input, input], a);
        for (state, expected) in step.states.iter().zip(expected) {
            assert!(
                (state - expected).abs() <= 1e-11 * 3e-3,
                "a={a}: {state:e}, integrated {expected:e}"
            );
        }
        assert!((step.correction - (step.states[1] - input)).abs() <= 1e-15 * 3e-3);
        // The step is linear in the input, so any difference gives the slope.
        let other = start.step(time, 1e-3).unwrap();
        let slope = (other.correction - step.correction) / 2e-3;
        assert!(
            (step.correction_slope - slope).abs() <= 1e-12,
            "a={a}: slope {}, difference {slope}",
            step.correction_slope
        );
    }
}

/// A settled network under a steady current keeps its states and adds
/// nothing, to the last bit, for any step.
#[test]
fn a_steady_current_leaves_a_settled_network_alone() {
    let start = ExcessPhaseState::at_rest(0.0, DELAY, 1.234_567_890_123e-3).unwrap();
    for a in [1e-6, 0.3, 7.0, 1e6] {
        let step = start.step(a * DELAY, start.input).unwrap();
        assert_eq!(step.states, start.states);
        assert_eq!(step.correction, 0.0);
    }
}

/// The step control bounds what the straight line leaves out. A parabola has
/// the curvature the control measures at every point, so the error it states
/// for this step has to cover the larger error of the two states, to the 5 %
/// it claims, and at no more than three times it, for each needless halving
/// of the error costs a quarter more steps.
#[test]
fn the_step_limit_covers_the_error_of_the_straight_line() {
    for a in [0.05, 0.5, 2.0, 6.0] {
        let bend = 1e-4 / (a * a);
        let input = |s: f64| 2e-3 + 1e-4 * s + bend * s * s;
        let start = ExcessPhaseState {
            input: input(0.0),
            previous_dt: a * DELAY,
            previous_input: input(-a),
            ..moving()
        };
        let time = start.time + a * DELAY;
        let step = start.step(time, input(a)).unwrap();
        let exact = follow(start.states, a, input);
        let error = (0..2)
            .map(|i| (step.states[i] - exact[i]).abs())
            .fold(0.0, f64::max);
        let stated = start.straight_line_error(time, input(a)).unwrap();
        assert!(
            stated >= 0.95 * error && stated <= 3.0 * error,
            "a={a}: error {error:e}, stated {stated:e}"
        );
        // The scale is the step that would state the tolerance instead.
        for tolerance in [1e-3 * stated, 0.5 * stated, 100.0 * stated] {
            let scale = start
                .straight_line_scale(time, input(a), tolerance)
                .unwrap();
            let [short, scaled] = [a, a * scale].map(|a| a * (a * a / 6.0).min(1.0));
            assert!((scaled / short * stated / tolerance - 1.0).abs() <= 1e-12);
        }
    }
}
