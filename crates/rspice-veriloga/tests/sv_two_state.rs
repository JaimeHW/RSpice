//! Two-state representation boundaries and artifact invariants.
use rspice_veriloga::{
    VerilogACompiler,
    ast::SourceLanguage::Verilog2005,
    canonical_ir::{
        FourStateValue,
        digital::{DigitalInitialValue, DigitalSignalKind},
    },
    four_state::FourStateBit::{HighImpedance, One, Unknown, Zero},
};

#[test]
fn two_state_conversion_clears_both_unknown_encodings_across_word_boundaries() {
    for width in [1, 7, 8, 31, 32, 33, 53, 63, 64, 65, 129] {
        for shift in 0..4 {
            let mut value = FourStateValue::zero(width);
            let mut expected = FourStateValue::zero(width);
            for bit in 0..width {
                let digit = [Zero, One, Unknown, HighImpedance][((bit + shift) % 4) as usize];
                value.set_bit(bit, digit);
                if digit == One {
                    expected.set_bit(bit, One);
                }
            }
            value.coerce_two_state();
            assert_eq!(value, expected, "width {width}, shift {shift}");
            value.coerce_two_state();
            assert_eq!(value, expected);
        }
    }
}

#[test]
fn two_state_declarations_retain_type_and_only_known_initial_bits() {
    let source = "module m;
        bit [3:0] saved=4'b10xz;
        byte a8; shortint a16; int a32; longint a64;
        bit signed [3:0] signed_bits; int unsigned u32;
        logic [3:0] original=4'b10xz; integer legacy;
        wire w;
        initial legacy = saved;
    endmodule";
    let compiler = VerilogACompiler::default();
    let unit = compiler
        .prepare_testbench_roots(&[("m.sv".into(), source.into())], Verilog2005, None)
        .unwrap();
    let plan = unit.compile(Some("m")).unwrap().digital;
    let index = |name: &str| {
        plan.signals
            .iter()
            .position(|s| s.name == name)
            .unwrap_or_else(|| panic!("missing signal {name}"))
    };
    for (name, width, signed) in [
        ("saved", 4, false),
        ("a8", 8, true),
        ("a16", 16, true),
        ("a32", 32, true),
        ("a64", 64, true),
        ("signed_bits", 4, true),
        ("u32", 32, false),
    ] {
        let s = &plan.signals[index(name)];
        assert_eq!(
            (s.kind, s.width, s.signed),
            (DigitalSignalKind::TwoState, width, signed),
            "{name}"
        );
    }
    for name in ["legacy", "original", "w"] {
        assert_eq!(plan.signals[index(name)].kind, DigitalSignalKind::FourState);
    }
    for (name, expected) in [("saved", "1000"), ("original", "10xz")] {
        let Some(DigitalInitialValue::FourState(value)) = &plan.signals[index(name)].initial_value
        else {
            panic!("missing initializer of {name}");
        };
        assert_eq!(value.spelling(), expected);
    }
    let mut invalid = plan.clone();
    invalid.signals[index("saved")].initial_value =
        plan.signals[index("original")].initial_value.clone();
    assert!(
        invalid.validate().unwrap_err()[0]
            .message
            .contains("initializer")
    );
    let mut invalid = plan.clone();
    invalid.signals[index("w")].kind = DigitalSignalKind::TwoState;
    assert!(
        invalid.validate().unwrap_err()[0]
            .message
            .contains("variable storage")
    );
}
