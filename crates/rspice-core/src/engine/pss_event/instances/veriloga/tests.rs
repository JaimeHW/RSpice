use super::*;
use crate::abort_signal::NoAbort;
use crate::analysis::PssConfig;
use crate::circuit::XspiceCompanionPolicy;
use crate::numerics::integration::CompanionCoefficients;
use crate::{Engine, Netlist, SimulationConfig};

/// The step of length `h` to `time` on `coefficients`.
fn step(h: Value, coefficients: CompanionCoefficients) -> AcceptedStep {
    AcceptedStep {
        step: h,
        coefficients,
        follows: 0.0,
        dated_by: None,
        dated_logic: None,
        restart: false,
    }
}

/// What an instance integrates a step of length `h` on, by the circuit's own
/// policy.
fn used(
    coefficients: CompanionCoefficients,
    one_step_order2: bool,
    h: Value,
) -> (IntegrationCoefficients, IntegrationCoefficients) {
    XspiceCompanionPolicy {
        coefficients: &coefficients,
        xyce_one_step_order2: one_step_order2,
    }
    .veriloga_rules(h)
    .expect("the rules are finite")
    .coefficients()
}

/// An instance's step is held to the circuit's coefficients themselves, not
/// to the formula's name. A step whose length the two read a rounding apart
/// agrees; another order, another ratio to the step before, another length,
/// and the one-step second-order rule of the Xyce dialect, which integrates
/// an instance's charges and its integrals each on a rule of its own, do not.
#[test]
fn an_instances_companion_is_compared_by_the_coefficients_it_used() {
    let (time, h) = (1.0e-3, 1.0e-9);
    let euler = CompanionCoefficients::backward_euler();
    let trapezoid = CompanionCoefficients::trapezoidal();
    let gear = CompanionCoefficients::gear2_variable_step(h, h);
    for (name, coefficients) in [("euler", euler), ("trapezoid", trapezoid), ("gear", gear)] {
        assert!(
            same_companion(used(coefficients, false, h), &step(h, coefficients), time),
            "{name} is its own"
        );
        // `(t + h) − t` is the length the accepted times give.
        let read = (time + h) - time;
        assert_ne!(read, h, "the times round");
        assert!(
            same_companion(
                used(coefficients, false, h),
                &step(read, coefficients),
                time
            ),
            "{name} is its own to the times' rounding"
        );
    }
    let stretched = CompanionCoefficients::gear2_variable_step(h, 1.001 * h);
    for (name, taken, circuit) in [
        (
            "trapezoid for euler",
            used(trapezoid, false, h),
            step(h, euler),
        ),
        (
            "euler for trapezoid",
            used(euler, false, h),
            step(h, trapezoid),
        ),
        ("gear for euler", used(gear, false, h), step(h, euler)),
        (
            "gear of another ratio",
            used(stretched, false, h),
            step(h, gear),
        ),
        (
            "a step a thousandth longer",
            used(trapezoid, false, h),
            step(1.001 * h, trapezoid),
        ),
        (
            "one-step second order",
            used(trapezoid, true, h),
            step(h, trapezoid),
        ),
        ("no rule", used(trapezoid, false, 0.0), step(h, trapezoid)),
    ] {
        assert!(!same_companion(taken, &circuit, time), "{name}");
    }
    // One rule of the two is enough.
    let mixed = (used(trapezoid, false, h).0, used(euler, false, h).1);
    assert!(!same_companion(mixed, &step(h, trapezoid), time));
}

/// Three charges in a loop put dependent weights on their three rows: the
/// rows' partials do not say how the loop's charge splits, and the measured
/// ones keep that part while the rows' sums become exact.
#[test]
fn measured_slot_partials_are_completed_to_the_rows_own() {
    let weights = vec![
        vec![1.0, -1.0, 0.0],
        vec![0.0, 1.0, -1.0],
        vec![1.0, 0.0, -1.0],
    ];
    let exact = [[2.0, -2.0, 0.0], [0.0, 3.0, -3.0], [5.0, 0.0, -5.0]];
    let stored: Vec<Vec<Value>> = (0..3)
        .map(|row| {
            (0..3)
                .map(|col| {
                    (0..3)
                        .map(|slot| weights[slot][row] * exact[slot][col])
                        .sum()
                })
                .collect()
        })
        .collect();
    // Measured to a millionth.
    let mut reads: Vec<Vec<Value>> = exact
        .iter()
        .enumerate()
        .map(|(slot, row)| {
            row.iter()
                .enumerate()
                .map(|(col, value)| value + 1.0e-6 * (1 + slot + 2 * col) as Value)
                .collect()
        })
        .collect();
    assert!(complete(&weights, &mut reads, &stored, 1.0e-13));
    for (row, stored) in stored.iter().enumerate() {
        for (col, stored) in stored.iter().enumerate() {
            let carried: Value = (0..3)
                .map(|slot| weights[slot][row] * reads[slot][col])
                .sum();
            assert!(
                (carried - stored).abs() <= 1.0e-13,
                "row {row}, column {col}: {carried} against {stored}"
            );
        }
    }
    for (slot, exact) in exact.iter().enumerate() {
        for (col, exact) in exact.iter().enumerate() {
            assert!((reads[slot][col] - exact).abs() <= 1.0e-5);
        }
    }
    // A charge on one row alone is on none of the loop's.
    let mut stray = stored.clone();
    stray[0][0] += 1.0e-3;
    assert!(!complete(&weights, &mut reads.clone(), &stray, 1.0e-13));
}

/// Three charges around a loop put two independent sums on their three rows,
/// so the rows' partials would not show a charge that is measured wrongly.
/// Each measured partial is the module's own, before and after the rows'
/// partials complete it.
///
/// A central difference is exact for these charges, quadratic in their
/// voltages, but for rounding. Each of its two values rounds at most eight
/// times (a voltage's difference and its step, and five operations on it) at
/// the size of `C·(|V(x)| + |V(y)|)`, so the difference over `2·step` errs by
/// at most `8·ε·C·(|V(x)| + |V(y)|)/step`, and `step` is at least `ε^(1/3)`.
/// Completing moves no charge by more than the largest error it finds.
#[test]
fn measured_charges_of_a_loop_are_the_modules_own() {
    let path = std::env::temp_dir().join(format!("rspice_va_loop_slots_{}.va", std::process::id()));
    std::fs::write(
        &path,
        "`include \"disciplines.vams\"\n\
         module va_loop(p, n, r);\n\
         inout p, n, r;\n\
         electrical p, n, r;\n\
         analog begin\n\
         I(p, n) <+ ddt(100p * V(p, n) * (1.0 + 0.2 * V(p, n)));\n\
         I(n, r) <+ ddt(150p * V(n, r) * (1.0 - 0.1 * V(n, r)));\n\
         I(r, p) <+ ddt(80p * V(r, p) * (1.0 + 0.1 * V(r, p)));\n\
         end\n\
         endmodule\n",
    )
    .expect("the module is written");
    let deck = format!(
        "loop\nvin in 0 sin(0.3 1 1meg)\nr1 in x 1k\nxc x y 0 va_loop\nry y 0 1k\n\
         .va \"{}\" va_loop\n.end\n",
        path.display()
    );
    let netlist = Netlist::parse(&deck).expect("the deck parses");
    let prepared = Engine::new(SimulationConfig::default())
        .prepare_event_orbit(
            &netlist,
            None,
            &PssConfig::new(1.0e6).with_tstab(2.0e-6),
            None,
            &NoAbort,
        )
        .expect("the orbit stabilizes");
    let start = &prepared.image;
    let tolerances = StepTolerances {
        relative: 1.0e-6,
        current: 1.0e-15,
        voltage: 1.0e-9,
    };
    let mut instances = Instance::all(start, &prepared.basis, 1.0e-9, tolerances)
        .unwrap_or_else(|declined| panic!("the module is carried: {declined:?}"));
    let instance = &mut instances[0];
    instance
        .stamp(
            start.time,
            &start.circuit,
            &start.solution,
            None,
            &mut Stamped::default(),
        )
        .unwrap_or_else(|declined| panic!("the module is read: {declined:?}"));
    let latest = instance.latest.as_ref().expect("the module was read");
    let columns = instance.charge_columns();
    let measured = instance
        .measured_charges(&instance.slots, latest)
        .expect("the charges are measured");
    let completed = instance
        .charge_slots(&instance.slots, latest)
        .expect("the rows' partials complete them");
    let at = |name: &str| {
        (0..start.solution.len())
            .find(|&index| prepared.basis.name(index).eq_ignore_ascii_case(name))
            .expect("a node of the deck")
    };
    let (x, y) = (at("V(x)"), at("V(y)"));
    let (vx, vy) = (start.solution[x], start.solution[y]);
    let across = 100.0e-12 * (1.0 + 0.4 * (vx - vy));
    let own = [
        [across, -across],
        [0.0, 150.0e-12 * (1.0 - 0.2 * vy)],
        [-80.0e-12 * (1.0 - 0.2 * vx), 0.0],
    ];
    let largest = own.iter().flatten().fold(0.0_f64, |m, c| m.max(c.abs()));
    let allowed = 8.0 * Value::EPSILON * largest * (vx.abs() + vy.abs()) / Value::EPSILON.cbrt();
    assert_eq!(completed.len(), 3, "each charge is a coordinate");
    for (slot, own) in own.iter().enumerate() {
        let SlotMap::Charge { reads, .. } = &completed[slot] else {
            panic!("charge {slot} is an ordinary one");
        };
        for (column, own) in [x, y].into_iter().zip(own) {
            let place = columns
                .iter()
                .position(|&known| known == column)
                .expect("the module reads the node");
            let measured = measured[slot][place];
            let completed: Value = reads
                .iter()
                .filter(|(read, _)| *read == column)
                .map(|(_, value)| value)
                .sum();
            eprintln!(
                "charge {slot}, unknown {column}: {own:e}, measured {:e} off, completed {:e} off, \
                 of {allowed:e}",
                measured - own,
                completed - own
            );
            assert!(
                (measured - own).abs() <= allowed,
                "charge {slot} is measured"
            );
            assert!(
                (completed - own).abs() <= allowed,
                "charge {slot} is completed"
            );
        }
    }
}
