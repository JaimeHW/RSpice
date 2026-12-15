//! Stateful calls retain their history when a stamp's reactive Jacobian
//! is built from the charge inside ddt.

mod support;

use rspice_veriloga::device::{VerilogADevice, VerilogAEvaluationSnapshot};
use std::f64::consts::TAU;
use support::DeviceFixture;

const DELAY: &str = "absdelay(V(a),0.25)";
const SLEW: &str = "slew(V(a),1,-1)";
const FILTER: &str = "laplace_nd(V(a),'{1},'{1,1})";

fn fixture(body: &str) -> DeviceFixture {
    DeviceFixture::compile(&format!(
        "module nested(a,y); inout a,y; electrical a,y; real x;
         analog begin {body} end endmodule"
    ))
}

fn instance(fixture: &DeviceFixture) -> VerilogADevice {
    let mut device = fixture.device("X", &[1, 2]);
    #[cfg(feature = "native")]
    assert!(device.is_using_native());
    device.set_branch_current_indices(&[3]);
    device
}

#[test]
fn direct_split_and_sibling_operators_match_their_complex_transfer() {
    let bias = [0.5, 0.0, 0.0];
    // s = j tau at 1 Hz. The three gains are s exp(-s/4), s and s/(1+s).
    let scale = 1.0 + TAU * TAU;
    for (call, re, im) in [
        (DELAY, TAU, 0.0),
        (SLEW, 0.0, TAU),
        (FILTER, TAU * TAU / scale, TAU / scale),
    ] {
        // Each inner operator has unit DC gain at this bias. A product
        // inside ddt differentiates both factors, one outside only scales it.
        for (body, factor) in [
            (format!("V(y)<+ddt({call});"), 1.0),
            (format!("x={call}; V(y)<+ddt(x);"), 1.0),
            (format!("x={call}; V(y)<+ddt(x*x);"), 1.0),
            (format!("V(y)<+ddt({call}*{call});"), 1.0),
            (format!("V(y)<+ddt({call})*{call};"), 0.5),
        ] {
            let mut device = instance(&fixture(&body));
            device.update_voltages(&bias);
            device.try_evaluate().unwrap();
            device.set_analysis_type(1);
            let mut gain = [0.0; 2];
            device
                .try_stamp_small_signal_complex(&bias, 1.0, |r, c, real, imag| {
                    if (r, c) == (2, 0) {
                        gain[0] -= real;
                        gain[1] -= imag;
                    }
                })
                .unwrap();
            let error = (gain[0] - re * factor).hypot(gain[1] - im * factor);
            assert!(error < 1e-7, "{body}: {gain:?}, error={error}");
        }
    }
}

fn evaluate(device: &mut VerilogADevice, step: usize, voltage: f64) -> f64 {
    device.set_analysis_type(2);
    device.set_time(step as f64 * 0.125);
    device.set_timestep(0.125);
    device.update_voltages(&[voltage, 0.0, 0.0]);
    device.try_evaluate().unwrap()[0]
}

#[test]
fn nested_and_split_histories_agree_after_rejection_and_restore() {
    for call in [DELAY, SLEW, FILTER] {
        let direct = fixture(&format!("V(y)<+ddt({call});"));
        let mut nested = instance(&direct);
        let mut split = instance(&fixture(&format!("x={call}; V(y)<+ddt(x);")));
        // Reload a fresh allocation, as on a cache hit. The compiled
        // operator slots must still address the checkpoint's histories.
        let mut cached = direct;
        let encoded = serde_json::to_vec(&cached.model).unwrap();
        cached.model = serde_json::from_slice(&encoded).unwrap();
        let mut resumed = instance(&cached);
        let mut snapshot = VerilogAEvaluationSnapshot::default();
        for (step, voltage) in [0.0, 0.25, 1.0, 0.5, -0.5, 0.25, 1.0]
            .into_iter()
            .enumerate()
        {
            if step == 3 {
                let accepted = nested.checkpoint_state().unwrap();
                nested.capture_evaluation_state(&mut snapshot);
                evaluate(&mut nested, step, 100.0);
                nested.set_time(accepted.accepted.time);
                nested.restore_evaluation_state(&snapshot).unwrap();
                assert_eq!(nested.checkpoint_state().unwrap(), accepted);
                resumed.validate_checkpoint_state(&accepted).unwrap();
                resumed.apply_validated_checkpoint_state(&accepted);
            }
            let expected = evaluate(&mut split, step, voltage);
            let actual = evaluate(&mut nested, step, voltage);
            assert!((actual - expected).abs() < 1e-12, "{call} at step {step}");
            split.try_advance_state().unwrap();
            nested.try_advance_state().unwrap();
            if step >= 3 {
                assert_eq!(evaluate(&mut resumed, step, voltage), actual);
                resumed.try_advance_state().unwrap();
                assert_eq!(
                    resumed.checkpoint_state().unwrap(),
                    nested.checkpoint_state().unwrap()
                );
            }
        }
    }
}

#[test]
fn repeated_macro_calls_and_instances_keep_separate_delay_buffers() {
    let model = DeviceFixture::compile(
        "`define DELAY(z) absdelay(z,0.25)
         module nested(a,y); inout a,y; electrical a,y;
         analog V(y)<+ddt(`DELAY(V(a))*`DELAY(V(a)) + `DELAY(2*V(a)));
         endmodule",
    );
    let mut a = instance(&model);
    let mut b = instance(&model);
    for (step, voltage) in [0.0, 0.5, 1.0, -0.5].into_iter().enumerate() {
        evaluate(&mut a, step, voltage);
        evaluate(&mut b, step, -voltage);
        a.try_advance_state().unwrap();
        b.try_advance_state().unwrap();
    }
    for (device, expected) in [(&a, -0.5), (&b, 0.5)] {
        let delays = device.checkpoint_state().unwrap().accepted.delay_buffers;
        assert_eq!(delays.len(), 3);
        for (delay, voltage) in delays.iter().zip([expected, expected, 2.0 * expected]) {
            assert_eq!(delay.samples.last().unwrap().1, voltage);
        }
    }
}
