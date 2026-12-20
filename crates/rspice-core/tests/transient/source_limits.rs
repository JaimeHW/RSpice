use rspice_core::{Engine, Netlist};

const RISE: f64 = 1e-9;
const FALL: f64 = 1.001e-9;
const MAX_STEP: f64 = 100e-12;
const STOP: f64 = 10e-9;

#[test]
fn source_current_uses_the_solved_side_at_both_pwl_edges() {
    for second in ["", "I2 0 a PWL(0 0 1n 0 1n -250u 1001p -250u 1001p 0)"] {
        let deck = Netlist::parse(&format!(
            "* independent currents with coincident transitions\n\
             I1 0 a PWL(0 0 1n 0 1n 1m 1001p 1m 1001p 0)\n\
             {second}\nR1 a 0 1k\n.tran 100p 10n 0 100p\n.end"
        ))
        .unwrap();
        let result = Engine::default().run_tran(&deck, STOP, MAX_STEP).unwrap();
        let current = |name| result.try_branch_current_waveform_named(name).unwrap();
        let i1 = current("I1");
        let i2 = result.try_branch_current_waveform_named("I2");
        let ir = current("R1");
        let v = result.try_voltage_waveform_named("a").unwrap();
        for (i, &t) in result.time.iter().enumerate() {
            let drive = i1[i] + i2.map_or(0., |branch| branch[i]);
            assert!(
                (drive - ir[i]).abs() < 1e-10,
                "t={t:e} I={drive:e}, I(R1)={:e}",
                ir[i]
            );
            assert!((v[i] * drive - v[i] * ir[i]).abs() < 1e-10);
        }
        for (time, incoming) in [(RISE, 0.0), (FALL, 1e-3)] {
            let i = result.time.iter().position(|&t| t == time).unwrap();
            assert_eq!(i1[i], incoming);
            assert_eq!(i1[i + 1], 1e-3 - incoming);
        }
    }
}
