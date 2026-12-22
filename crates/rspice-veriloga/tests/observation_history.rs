//! Reading a module's variables between two iterates changes neither.
//!
//! An observation is not an iterate: a named limiter it could reach must not
//! publish a candidate or advance its history. Every build runs this, so the
//! interpreter, the machine code and the bytecode route answer alike.

mod support;
use support::DeviceFixture;

const LIMITED: &str = r#"
module limited(p,n); inout p,n; electrical p,n;
    parameter real step=0.25;
    real junction, reported, unread;
    analog function real clip; input proposed, previous, most; real proposed, previous, most;
        clip = proposed>previous+most ? previous+most : proposed;
    endfunction
    analog begin
        junction = $limit(V(p,n), clip, step);
        reported = 3*junction;
        UNREAD
        I(p,n) <+ exp(junction)-1;
    end
endmodule
"#;

/// Six Newton iterates over two accepted points: the currents' bits, and
/// whether a limiter moved each. With `observe`, every named variable is
/// read back twice after each of them.
fn iterate(fixture: &DeviceFixture, observe: bool) -> Vec<(u64, bool)> {
    let mut device = fixture.device("X", &[1, 0]);
    let mut trace = Vec::new();
    for bias in [0.2, 2.0] {
        for _ in 0..3 {
            device.update_voltages(&[bias]);
            let current = device.try_evaluate().expect("the iterate evaluates")[0];
            if observe {
                let before = device.checkpoint_state().ok();
                for _ in 0..2 {
                    fixture.observe(&mut device);
                    let junction = device.variable("junction").expect("a named variable");
                    let reported = device.variable("reported").expect("a named variable");
                    assert_eq!(reported.to_bits(), (3.0 * junction).to_bits());
                }
                assert_eq!(device.checkpoint_state().ok(), before);
            }
            trace.push((current.to_bits(), !device.limiter_converged()));
        }
        device.try_advance_state().expect("the point is accepted");
    }
    trace
}

#[test]
fn an_observation_between_iterates_leaves_a_named_limiter_alone() {
    let fixture = DeviceFixture::compile(&LIMITED.replace("UNREAD", ""));
    let alone = iterate(&fixture, false);
    assert!(
        alone.iter().any(|(_, limiting)| *limiting),
        "nothing limited"
    );
    assert_eq!(iterate(&fixture, true), alone);
}

/// Every limiter, whether an equation reads it or only a variable does, is
/// read back at an accepted point as the voltage it was handed, and a `ddx`
/// through it keeps the voltage's own derivative. The bias moves by several
/// times the limiter's step, so a limited value would show.
#[test]
fn a_limited_variable_is_the_proposed_value_at_an_accepted_point() {
    const CLIP: &str = "analog function real clip; input proposed, previous, most;
        real proposed, previous, most;
        clip = proposed>previous+most ? previous+most : proposed; endfunction";
    for (limit, function) in [
        ("$limit(V(p,n), 0.25)", ""),
        ("$limit(V(p,n), \"pnjlim\", 0.0258, 0.7)", ""),
        ("$limit(V(p,n), clip, 0.25)", CLIP),
    ] {
        for current in ["V(p,n)", "exp(V(p,n))-1", "exp(junction)-1"] {
            let fixture = DeviceFixture::compile(&format!(
                "module limited(p,n); inout p,n; electrical p,n; real junction, slope;
                {function}
                analog begin
                    junction = {limit};
                    slope = ddx(junction*junction, V(p));
                    I(p,n) <+ {current};
                end endmodule"
            ));
            let run = |often: bool| {
                let mut device = fixture.device("X", &[1, 0]);
                for bias in [0.2, 2.0, 2.75] {
                    let mut iterates = 0;
                    loop {
                        device.update_voltages(&[bias]);
                        device.try_evaluate().expect("the iterate evaluates");
                        iterates += 1;
                        if device.limiter_converged() {
                            break;
                        }
                        assert!(
                            iterates < 40,
                            "{limit}, {current}: the limiter never settles"
                        );
                        if often {
                            fixture.observe(&mut device);
                            fixture.observe(&mut device);
                        }
                    }
                    let limits = device.limits_newton_steps() && bias == 2.0;
                    assert!(
                        !limits || iterates > 1,
                        "{limit}, {current}: nothing limited"
                    );
                    fixture.observe(&mut device);
                    let read = |name| device.variable(name).map(f64::to_bits);
                    let expected = [Some(bias.to_bits()), Some((2.0 * bias).to_bits())];
                    assert_eq!(
                        [read("junction"), read("slope")],
                        expected,
                        "{limit}, {current} at {bias} V"
                    );
                    device.try_advance_state().expect("the point is accepted");
                }
            };
            run(false);
            run(true);
        }
    }
}
