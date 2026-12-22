//! Runtime Verilog-A instances on event-shot orbits.

use super::*;
use crate::numerics::integration::IntegrationMethod;

/// `source` behind the disciplines, as a module file named `name`; its path.
fn module(name: &str, source: &str) -> String {
    write_module(name, &format!("`include \"disciplines.vams\"\n{source}"))
}

/// The orbit `deck` settles into over its stabilization, given to `read`
/// with its boundary image, its coordinates there and its mesh.
fn on_orbit<T>(
    deck: &str,
    config: &PssConfig,
    read: impl FnOnce(
        &super::super::newton::Orbit<'_>,
        &crate::engine::transient::state_capture::CapturedTransientState,
        &[Value],
        &[Value],
    ) -> T,
) -> T {
    let netlist = Netlist::parse(deck).expect("the deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let prepared = engine
        .prepare_event_orbit(&netlist, None, config, None, &NoAbort)
        .expect("the orbit stabilizes");
    let orbit = prepared.orbit(&netlist, config, &NoAbort);
    let z = prepared
        .basis
        .read(&prepared.image)
        .expect("the boundary's coordinates");
    read(&orbit, &prepared.image, &z, &prepared.mesh)
}

const CAPACITOR: &str = "module va_cap(p, n);\n\
    inout p, n;\n\
    electrical p, n;\n\
    parameter real c = 1p;\n\
    analog I(p, n) <+ ddt(c * V(p, n));\n\
    endmodule\n";

/// A capacitor charges through a resistor from a 1 MHz pulse, its time
/// constant `tau` 300 periods. A period ends the capacitor's voltage at
/// `exp(-T/tau)` of any move of the voltage it starts from, whatever drives
/// it, by every companion formula and for a module's capacitor as for the
/// circuit's own.
///
/// The formulas miss that decay by less than one step at the longest rate,
/// `h/tau`: each meets it to second order but for a period's first step,
/// whose rate no formula misses by its whole. `h` is a 256th of the period.
///
/// Gear's first step is of order two and reads the charge before the start.
/// A module's was once left as the transient before the period had it, so
/// that the period leaned back toward that transient: this decay came to
/// 1.00078, a capacitor that charges itself, against 0.99667, and the orbit's
/// mean voltage missed the pulse's by 1.4e-4 V.
#[test]
fn a_period_lets_go_of_the_history_before_its_start_for_a_modules_charge_too() {
    let model = module("va_cap_decay", CAPACITOR);
    let (period, tau, c): (Value, Value, Value) = (1.0e-6, 300.0e-6, 300.0e-12);
    let expected = (-period / tau).exp();
    let allowed = period / 256.0 / tau;
    for method in [
        IntegrationMethod::BackwardEuler,
        IntegrationMethod::Trapezoidal,
        IntegrationMethod::Gear2,
    ] {
        for (held, models) in [
            ("c1 x 0 300p".to_owned(), String::new()),
            (
                "xc x 0 va_cap c=300p".to_owned(),
                format!(".va \"{model}\" va_cap"),
            ),
        ] {
            let deck = format!(
                "slow rc\nvin in 0 pulse(0 1 0 1n 1n 0.499u 1u)\nr1 in x 1meg\n{held}\n\
                 {models}\n.end\n"
            );
            let config = PssConfig {
                integration_method: Some(method),
                ..PssConfig::new(1.0 / period).with_tstab(5.0 * period)
            };
            let decay = on_orbit(&deck, &config, |orbit, image, z, mesh| {
                let x = (0..z.len())
                    .find(|&index| orbit.basis.name(index).eq_ignore_ascii_case("V(x)"))
                    .expect("V(x) is a coordinate");
                let end = |moved: Value| {
                    let mut start = z.to_vec();
                    start[x] += moved;
                    // The module's charge closes the coordinates.
                    if !models.is_empty() {
                        *start.last_mut().expect("its charge") += c * moved;
                    }
                    orbit
                        .traverse(image, &start, mesh)
                        .expect("one period")
                        .z_end[x]
                };
                (end(0.1) - end(-0.1)) / 0.2
            });
            eprintln!("{method:?}, {held}: {decay} against {expected}, to {allowed:e}");
            assert!(
                (decay - expected).abs() <= allowed,
                "{method:?}, {held}: a period keeps {decay} of its start, not {expected}"
            );
        }
    }
}
