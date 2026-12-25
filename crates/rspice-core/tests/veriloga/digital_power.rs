//! Independent outcomes for the nine negative-exponent disagreements and
//! the complete expressions that exposed them. See tools/ci/veriloga_followup/power.md.
use rspice_core::xspice::verilog::{HdlSchedule, HdlTestbenchOptions, run_digital_testbench};

fn check(source: &str, expected: &[String]) {
    for schedule in [HdlSchedule::default(), HdlSchedule::ReverseActive] {
        let options = HdlTestbenchOptions {
            top_module: Some("top".into()),
            verilog_mode: true,
            schedule,
            ..Default::default()
        };
        let result =
            run_digital_testbench(&[("power.v".into(), source.to_owned())], &options).unwrap();
        let actual: Vec<_> = result
            .records
            .iter()
            .map(|record| record.text.trim())
            .collect();
        assert_eq!(actual, expected);
    }
}

#[test]
fn integral_power_retains_signed_exponent_and_contextual_base() {
    let expected = [
        "00".into(),
        format!("{:080b}", 1),
        "00000000".into(),
        "0000".into(),
        "0000".into(),
        "00000".into(),
        "00000".into(),
        "00000".into(),
        "1".repeat(80),
        "xxxxxxxx".into(),
        "00000001".into(),
        "00000001".into(),
        "00000001".into(),
        "xxxxxxxx".into(),
        "xxxxxxxx".into(),
        "00000001".into(),
    ];
    check(include_str!("fixtures/power.v"), &expected);
}

#[test]
fn integral_power_keeps_the_original_comparison_shift_cast_and_xz_contexts() {
    // m is 69-bit and negative. In the last expression the left side
    // is signed -1 raised to a negative odd exponent, still -1.
    let signed_m = 0x1bd9d7413d201fcabbi128 - (1i128 << 69);
    let expected = [
        format!("{:080b}", 1),
        format!("{:080b}", 1),
        format!("{:080b}", 0),
        format!("{:080b}", 397),
        format!("{:080b}", 0),
        format!("{:080b}", 0),
        "0000000".into(),
        "1111111".into(),
        format!("{:080b}", -1 - signed_m),
    ];
    check(include_str!("fixtures/power-context.v"), &expected);
}
