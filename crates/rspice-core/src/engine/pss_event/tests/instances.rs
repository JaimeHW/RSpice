//! Runtime Verilog-A instances on event-shot orbits.

use super::*;
use crate::engine::pss_event::instances::Declined;
use crate::numerics::integration::IntegrationMethod;

mod filters;
mod noise;
mod small_signal;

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
/// Gear's first step was once of order two, which reads the charge before the
/// start, and a module's was left as the transient before the period had it.
/// The period leaned back toward that transient: this decay came to 1.00078, a
/// capacitor that charges itself, against 0.99667, and the orbit's mean
/// voltage missed the pulse's by 1.4e-4 V.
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

/// The recurrence of `deck`'s orbit is the period map's derivative: it meets
/// the map's central differences to the differences' own error, along every
/// coordinate. `crossings` is how many instants the orbit moves with its
/// state.
fn assert_meets_the_map(name: &str, deck: &str, config: &PssConfig, crossings: usize) {
    on_orbit(deck, config, |orbit, image, z, mesh| {
        let columns = coordinates(orbit, z);
        assert_meets_along(name, orbit, image, (z, mesh), crossings, &columns);
    });
}

/// Each coordinate of `z` moved alone, by its own unit.
fn coordinates(orbit: &super::super::newton::Orbit<'_>, z: &[Value]) -> Vec<(String, Vec<Value>)> {
    (0..z.len())
        .map(|index| {
            let mut direction = vec![0.0; z.len()];
            direction[index] = orbit.basis.scale(index, z[index]);
            (orbit.basis.name(index).to_string(), direction)
        })
        .collect()
}

/// What a traversal's end may be off by in a coordinate's own unit: as in
/// [`a_modules_capacitor_is_the_circuits_own_in_the_recurrence`], a step
/// rounds at most sixteen times, and the `steps` add up.
fn traversal_rounding(steps: usize) -> Value {
    16.0 * steps as Value * Value::EPSILON
}

/// How the recurrence and the map's central differences of relative step
/// `h` = 1e-4 move a period's end along each of `directions`, every
/// coordinate in its own unit, and that they agree to the differences' own
/// error.
///
/// Differences of step `h` err by their truncation `c·h²` and by the two
/// ends' rounding `ρ` over `h`.
///
/// - The differences of step `2h` err by `4c·h²`, so a third of what they
///   are apart from those of step `h` is the truncation. A much wider step
///   would not show it: where a crossing moves, the map is not that smooth.
/// - `ρ` is at most [`traversal_rounding`], or what the differences show
///   where that is more: those of step `h/10` err by `10ρ/h`.
fn assert_meets_along(
    name: &str,
    orbit: &super::super::newton::Orbit<'_>,
    image: &crate::engine::transient::state_capture::CapturedTransientState,
    period: (&[Value], &[Value]),
    crossings: usize,
    directions: &[(String, Vec<Value>)],
) {
    assert_meets_within(name, orbit, image, period, (crossings, 0.0), directions);
}

/// [`assert_meets_along`], where a period's end may lie `landed` off in a
/// coordinate's own unit for where its landings were found, beside `ρ`.
fn assert_meets_within(
    name: &str,
    orbit: &super::super::newton::Orbit<'_>,
    image: &crate::engine::transient::state_capture::CapturedTransientState,
    (z, mesh): (&[Value], &[Value]),
    (crossings, landed): (usize, Value),
    directions: &[(String, Vec<Value>)],
) {
    const STEP: Value = 1.0e-4;
    let base = orbit.traverse(image, z, mesh).expect("one period");
    let crossed = base.events.iter().filter(|event| event.state_dependent);
    assert_eq!(crossed.count(), crossings, "{name}: {:?}", base.events);
    let recurrence = orbit
        .linearize(image, z, mesh)
        .expect("the recurrence runs")
        .unwrap_or_else(|declined| panic!("{name}: {declined:?}"))
        .recurrence;
    let phi = recurrence.monodromy().expect("the steps solve");
    let units: Vec<Value> = (0..z.len())
        .map(|index| orbit.basis.scale(index, z[index]))
        .collect();
    let exact: Vec<Vec<Value>> = phi
        .iter()
        .zip(&units)
        .map(|(row, unit)| {
            directions
                .iter()
                .map(|(_, d)| row.iter().zip(d).map(|(a, b)| a * b).sum::<Value>() / unit)
                .collect()
        })
        .collect();
    let [wide, central, fine] = [2.0 * STEP, STEP, 0.1 * STEP].map(|step| {
        let mut moved = vec![vec![0.0; directions.len()]; z.len()];
        for (column, (_, direction)) in directions.iter().enumerate() {
            let end = |sign: Value| {
                let start: Vec<Value> = z
                    .iter()
                    .zip(direction)
                    .map(|(z, d)| z + sign * step * d)
                    .collect();
                let traversal = orbit.traverse(image, &start, mesh).expect("one period");
                assert_keeps_the_steps(&traversal, &base);
                traversal.z_end
            };
            let (after, before) = (end(1.0), end(-1.0));
            for (row, values) in moved.iter_mut().enumerate() {
                values[column] = (after[row] - before[row]) / (2.0 * step * units[row]);
            }
        }
        moved
    });
    let largest = central
        .iter()
        .flatten()
        .fold(0.0_f64, |m, v| m.max(v.abs()));
    let truncation = worst_relative(&wide, &central).0 / 3.0;
    let rounding = (0.1 * worst_relative(&fine, &central).0)
        .max(traversal_rounding(recurrence.len()) / STEP / largest)
        + landed / STEP / largest;
    let allowed = truncation + rounding;
    let (miss, (row, col)) = worst_relative(&exact, &central);
    let at = format!("{} along {}", orbit.basis.name(row), directions[col].0);
    eprintln!(
        "{name}: |exact - central| = {miss:e} of the largest entry, allowed {allowed:e} \
         ({truncation:e} truncation, {rounding:e} rounding), at {at} = {:e}",
        exact[row][col]
    );
    assert!(
        miss <= allowed,
        "{name}: the recurrence misses the map by {miss:e} at {at}, beyond the differences' own \
         {allowed:e}"
    );
}

/// Where a period moved from `z` along each coordinate ends, less where the
/// period from `z` does: directions the state can be moved in once a period
/// has run, each at most one unit of any coordinate long. They are measured,
/// so the recurrence under test has no part in them. A coordinate whose move
/// is lost over the period, to within a thousand times a traversal's
/// rounding, gives none.
fn period_ends(
    orbit: &super::super::newton::Orbit<'_>,
    image: &crate::engine::transient::state_capture::CapturedTransientState,
    (z, mesh): (&[Value], &[Value]),
) -> Vec<(String, Vec<Value>)> {
    let base = orbit.traverse(image, z, mesh).expect("one period").z_end;
    let units: Vec<Value> = (0..z.len())
        .map(|index| orbit.basis.scale(index, z[index]))
        .collect();
    coordinates(orbit, z)
        .into_iter()
        .filter_map(|(name, direction)| {
            let start: Vec<Value> = z
                .iter()
                .zip(&direction)
                .map(|(z, d)| z + 1.0e-3 * d)
                .collect();
            let end = orbit
                .traverse(image, &start, mesh)
                .expect("one period")
                .z_end;
            let moved: Vec<Value> = end.iter().zip(&base).map(|(a, b)| a - b).collect();
            let longest = moved
                .iter()
                .zip(&units)
                .fold(0.0_f64, |m, (moved, unit)| m.max((moved / unit).abs()));
            (longest > 1.0e3 * traversal_rounding(mesh.len())).then(|| {
                (
                    format!("where {name} takes a period"),
                    moved.iter().map(|moved| moved / longest).collect(),
                )
            })
        })
        .collect()
}

/// [`assert_meets_the_map`] of modules whose charges are not independent:
/// two on one voltage, or three around a loop. The state holds each charge
/// apart, but no period ends with one of them moved alone, since each is a
/// function of the voltages it ends at. A period that starts so has the
/// modules' rates alternate under the trapezoid while their sum does not,
/// and the modules restart such a rate once it shows. That is a decision the
/// period from `z` does not take, so differences along one charge alone
/// compare two different maps.
///
/// So the map is met twice: along every coordinate with the modules' rates
/// left as they are, which covers every column; and as the modules run,
/// along each direction in which a period can end (`as_run`).
fn assert_dependent_charges_meet_the_map(
    name: &str,
    deck: &str,
    config: &PssConfig,
    crossings: usize,
    as_run: bool,
) {
    on_orbit(deck, config, |orbit, image, z, mesh| {
        let mut held = image.clone();
        for device in held.circuit.veriloga_devices_mut().iter_mut() {
            device.ignore_ddt_ringing();
        }
        assert_meets_along(
            &format!("{name}, rates held"),
            orbit,
            &held,
            (z, mesh),
            crossings,
            &coordinates(orbit, z),
        );
        if as_run {
            let directions = period_ends(orbit, image, (z, mesh));
            let charges = directions
                .iter()
                .filter(|(name, _)| name.contains("state"))
                .count();
            assert!(charges >= 2, "{name}: {charges} charges outlast a period");
            assert_meets_along(
                &format!("{name}, as run"),
                orbit,
                image,
                (z, mesh),
                crossings,
                &directions,
            );
        }
    });
}

/// The sampler of [`the_recurrence_carries_a_state_controlled_switchs_saltation`]
/// with `held` for the capacitor its switch charges.
fn sampler(held: &str, models: &str) -> String {
    format!(
        "sampler\n\
         vin in 0 sin(0 1 1meg)\n\
         r1 in c 1k\n\
         c1 c 0 300p\n\
         vb b 0 dc 1\n\
         s1 b x c 0 swm\n\
         r2 x 0 2k\n\
         {held}\n\
         .model swm sw vt=0.2 vh=0.05 ron=1k roff=1e9\n\
         {models}\n.end\n"
    )
}

fn sampler_config(method: Option<IntegrationMethod>) -> PssConfig {
    PssConfig {
        integration_method: method,
        ..PssConfig::new(1.0e6).with_tstab(5.0e-6)
    }
}

/// The period maps of two decks alike but for one capacitor, the circuit's
/// own in `native` and a module's in `twin`, whose charge is the twin's last
/// coordinate: how far they are apart, as a share of the largest entry, with
/// the rows of every step that hold a charge checked to be the same.
///
/// The circuit's capacitor takes its charge from V(x), so a unit of V(x) is a
/// unit of the module's V(x) and `capacitance(V(x))` of its charge.
fn twins_apart(
    (native, twin): (&str, &str),
    config: &PssConfig,
    charge: impl Fn(Value) -> (Value, Value),
) -> (Value, usize) {
    let (phi, z, mesh, times, dynamic) = on_orbit(native, config, |orbit, image, z, mesh| {
        let linearized = orbit
            .linearize(image, z, mesh)
            .expect("the recurrence runs")
            .expect("native elements are carried");
        let steps = linearized.recurrence.len();
        (
            linearized.recurrence.monodromy().expect("the steps solve"),
            z.to_vec(),
            mesh.to_vec(),
            linearized.times,
            (0..steps)
                .map(|index| linearized.recurrence.dynamic_rows(index))
                .collect::<Vec<_>>(),
        )
    });
    on_orbit(twin, config, |orbit, image, own, _| {
        let n = z.len();
        assert_eq!(own.len(), n + 1, "the module's charge is a coordinate");
        let x = (0..n)
            .find(|&index| orbit.basis.name(index).eq_ignore_ascii_case("V(x)"))
            .expect("V(x) is a coordinate");
        let (stored, capacitance) = charge(z[x]);
        let mut start = z.clone();
        start.push(stored);
        let linearized = orbit
            .linearize(image, &start, &mesh)
            .expect("the recurrence runs")
            .expect("the module is carried");
        assert_eq!(linearized.times, times, "both take the same steps");
        for (index, dynamic) in dynamic.iter().enumerate() {
            assert_eq!(
                &linearized.recurrence.dynamic_rows(index),
                dynamic,
                "step {index} holds its charges on the same rows"
            );
        }
        let own = linearized.recurrence.monodromy().expect("the steps solve");
        let scale = phi.iter().flatten().fold(0.0_f64, |m, v| m.max(v.abs()));
        let mut apart = 0.0_f64;
        for (row, native) in phi.iter().enumerate() {
            for (col, native) in native.iter().enumerate() {
                let charged = if col == x {
                    capacitance * own[row][n]
                } else {
                    0.0
                };
                apart = apart.max((own[row][col] + charged - native).abs() / scale);
            }
        }
        (apart, times.len() - 1)
    })
}

/// A module's capacitor is the circuit's own to the recurrence, by every
/// companion formula and across the order-one steps that leave the switch's
/// two landings: the period map is the same to rounding, and the same rows
/// hold a charge at every step. `m` parallel modules are one of `m` times
/// the capacitance.
///
/// Both maps take the same steps on the same coefficients, so they differ by
/// rounding alone. A step's variation is the sum of its four history terms,
/// each a product and an addition, solved for on two unknowns, so it errs by
/// at most sixteen roundings of the largest variation there is, the unit one
/// the period starts from; the steps add up.
#[test]
fn a_modules_capacitor_is_the_circuits_own_in_the_recurrence() {
    let model = module("va_cap_twin", CAPACITOR);
    let native = sampler("c2 x 0 300p", "");
    for method in [
        IntegrationMethod::Trapezoidal,
        IntegrationMethod::Gear2,
        IntegrationMethod::BackwardEuler,
    ] {
        for (instance, each) in [("c=300p", 300.0e-12), ("c=100p m=3", 100.0e-12)] {
            let twin = sampler(
                &format!("xc x 0 va_cap {instance}"),
                &format!(".va \"{model}\" va_cap"),
            );
            let (apart, steps) = twins_apart(
                (&native, &twin),
                &sampler_config(Some(method)),
                // Each module's own charge; the map's entry in it is that of
                // all `m` together.
                |v| (each * v, each),
            );
            let allowed = 16.0 * steps as Value * Value::EPSILON;
            eprintln!("{method:?}, {instance}: the maps are {apart:e} apart, of {allowed:e}");
            assert!(
                apart <= allowed,
                "{method:?}, {instance}: the maps are {apart:e} apart, beyond {allowed:e}"
            );
        }
    }
}

/// A current's hold on a switch's instant stops at a module's capacitor as at
/// the circuit's own. The switch reads `d`, which holds no charge, through a
/// resistor from `c`, which does: a current into `d` moves the instant at
/// once and one into `c` only as it charges it. The two decks' reaches solve
/// the same conductances, so they agree to the rounding noise takes for none,
/// 64ε of the largest.
#[test]
fn a_modules_capacitor_shields_an_instant_as_the_circuits_own_does() {
    let model = module("va_cap_reach", CAPACITOR);
    let deck = |held: &str, models: &str| {
        sampler("c2 x 0 300p", models)
            .replace("c1 c 0 300p\n", held)
            .replace(
                "s1 b x c 0 swm\n",
                "rd c d 1k\nrg d 0 10k\ns1 b x d 0 swm\n",
            )
    };
    let native = deck("c1 c 0 300p\n", "");
    let twin = deck("xc c 0 va_cap c=300p\n", &format!(".va \"{model}\" va_cap"));
    let config = sampler_config(None);
    let reaches = |deck: &str, start: Option<(&[Value], &[Value])>| {
        on_orbit(deck, &config, |orbit, image, z, mesh| {
            let node = |name: &str| {
                (0..z.len())
                    .find(|&index| orbit.basis.name(index).eq_ignore_ascii_case(name))
                    .expect("a node of the deck")
            };
            let (c, d) = (node("V(c)"), node("V(d)"));
            let (z, mesh) = match start {
                Some((native, mesh)) => {
                    let mut start = native.to_vec();
                    start.push(300.0e-12 * native[c]);
                    assert_eq!(start.len(), z.len(), "the module's charge is a coordinate");
                    (start, mesh.to_vec())
                }
                None => (z.to_vec(), mesh.to_vec()),
            };
            let linearized = orbit
                .linearize(image, &z, &mesh)
                .expect("the recurrence runs")
                .expect("the deck is carried");
            let reaches: Vec<_> = (0..linearized.recurrence.len())
                .filter_map(|index| {
                    let (gradient, reach) =
                        linearized.recurrence.instantaneous_reach(index, &[])?;
                    Some((index, gradient.to_vec(), reach))
                })
                .collect();
            (reaches, z, mesh, (c, d))
        })
    };
    let (own, z, mesh, (c, d)) = reaches(&native, None);
    let (modules, ..) = reaches(&twin, Some((&z, &mesh)));
    assert_eq!(own.len(), 2, "the switch closes and opens");
    assert_eq!(
        modules.len(),
        own.len(),
        "the module's deck has the same instants"
    );
    for ((step, gradient, own), (at, slope, modules)) in own.iter().zip(&modules) {
        assert_eq!((step, gradient), (at, slope), "the instants are the same");
        assert!(own[d] != 0.0, "a current into d moves the instant");
        assert_eq!(
            (own[c], modules[c]),
            (0.0, 0.0),
            "one into c does not at once"
        );
        let largest = own.iter().fold(0.0_f64, |m, v| m.max(v.abs()));
        for (row, (own, module)) in own.iter().zip(modules).enumerate() {
            assert!(
                (own - module).abs() <= 64.0 * Value::EPSILON * largest,
                "step {step}, row {row}: {module:e} against the circuit's {own:e}"
            );
        }
    }
}

/// A module's junction charge, which bends with its voltage, is the
/// circuit's own diode's to the recurrence: each step takes the charge's
/// slope at its end and the step's before it at its start, never one slope
/// twice.
///
/// The two orbits are solved apart, each to the traversal's Newton test of a
/// volt. The junction's capacitance follows its voltage by
/// `C'/C = 1/(2(VJ + V)) ≤ 1/(2·VJ)`, and an entry of the map is a decay
/// `e^{-L}`, `L` at most 3 here, whose exponent every step's capacitance
/// scales. So an entry moves by at most `3/(2·VJ)` of itself a volt.
#[test]
fn a_modules_junction_charge_is_a_diodes_in_the_recurrence() {
    let model = module(
        "va_junction_twin",
        "module va_junction(p, n);\n\
         inout p, n;\n\
         electrical p, n;\n\
         parameter real cjo = 400p;\n\
         parameter real vj = 0.7;\n\
         analog I(p, n) <+ ddt(2.0 * cjo * vj * (1.0 - sqrt(1.0 - V(p, n) / vj)))\n\
         + 1.0e-12 * V(p, n);\n\
         endmodule\n",
    );
    let native = sampler("d1 0 x dj", ".model dj d(is=1e-30 cjo=400p vj=0.7 m=0.5)");
    let twin = sampler(
        "xc 0 x va_junction",
        &format!(".va \"{model}\" va_junction"),
    );
    let (cjo, vj) = (400.0e-12, 0.7);
    for method in [IntegrationMethod::Trapezoidal, IntegrationMethod::Gear2] {
        let (apart, _) = twins_apart((&native, &twin), &sampler_config(Some(method)), |v| {
            let root = (1.0 + v / vj).sqrt();
            // The junction's voltage is −V(x).
            (2.0 * cjo * vj * (1.0 - root), -cjo / root)
        });
        let allowed = 3.0 / (2.0 * vj) * TRAVERSAL_VOLT;
        eprintln!("{method:?} junction: the maps are {apart:e} apart, of {allowed:e}");
        assert!(
            apart <= allowed,
            "{method:?}: the maps are {apart:e} apart, beyond {allowed:e}"
        );
    }
}

#[test]
fn the_recurrence_meets_the_differenced_period_map_of_a_nonlinear_charge() {
    let model = module(
        "va_junction_map",
        "module va_junction(p, n);\n\
         inout p, n;\n\
         electrical p, n;\n\
         parameter real cjo = 400p;\n\
         parameter real vj = 0.7;\n\
         analog I(p, n) <+ ddt(2.0 * cjo * vj * (1.0 - sqrt(1.0 - V(p, n) / vj)));\n\
         endmodule\n",
    );
    let deck = sampler(
        "xc 0 x va_junction",
        &format!(".va \"{model}\" va_junction"),
    );
    assert_meets_the_map("nonlinear charge", &deck, &sampler_config(None), 2);
}

/// A lag the module integrates itself drives the switch, so its integral's
/// start moves both landings.
#[test]
fn the_recurrence_meets_the_differenced_period_map_of_an_idt_that_moves_a_switch() {
    let model = module(
        "va_lag_map",
        "module va_lag(a, b);\n\
         inout a, b;\n\
         electrical a, b;\n\
         parameter real tau = 300n;\n\
         analog V(b) <+ idt((V(a) - V(b)) / tau, 0.0);\n\
         endmodule\n",
    );
    let deck = sampler("c2 x 0 300p", &format!(".va \"{model}\" va_lag"))
        .replace("r1 in c 1k\n", "xl in c va_lag\nrl c 0 1k\n")
        .replace("c1 c 0 300p\n", "");
    for method in [IntegrationMethod::Trapezoidal, IntegrationMethod::Gear2] {
        assert_meets_the_map(
            &format!("idt, {method:?}"),
            &deck,
            &sampler_config(Some(method)),
            2,
        );
    }
}

/// A period's trapezoid runs at order one only over the steps that restart
/// it: the period's first, and those that leave a landing until a millionth
/// of the period past it. The transient's truncation test weighs the two
/// orders by the step each would allow, and under tolerances of a hundredth
/// of the default ones it would keep most of the period at order one, to
/// where a moved start changes.
#[test]
fn tight_tolerances_do_not_change_a_periods_formula() {
    let model = module(
        "va_coil_map",
        "module va_coil(p, n);\n\
         inout p, n;\n\
         electrical p, n;\n\
         analog I(p, n) <+ idt(V(p, n), 0.0) / 1m;\n\
         endmodule\n",
    );
    let models = format!(".options reltol=1e-8 abstol=1e-14 vntol=1e-8\n.va \"{model}\" va_coil");
    let config = sampler_config(Some(IntegrationMethod::Trapezoidal));
    let resolved = 1.0e-6 / config.fundamental_freq;
    for (name, coil) in [("module", "xl x 0 va_coil"), ("circuit's own", "l2 x 0 1m")] {
        let deck = sampler(&format!("c2 x 0 180p\n{coil}"), &models);
        on_orbit(&deck, &config, |orbit, image, z, mesh| {
            let base = orbit.traverse(image, z, mesh).expect("one period");
            let linearized = orbit
                .linearize(image, z, mesh)
                .expect("the recurrence runs")
                .expect("the deck is carried");
            let landings: Vec<Value> = base.events.iter().map(|event| event.before).collect();
            let starts: Vec<Value> = (0..linearized.recurrence.len())
                .filter(|&index| linearized.recurrence.first_order(index))
                .map(|index| linearized.times[index])
                .collect();
            eprintln!("{name}: order one from {starts:?}, landings at {landings:?}");
            assert_eq!(landings.len(), 2);
            assert_eq!(starts[0], image.time);
            for landing in &landings {
                assert!(starts.contains(landing), "{name}: {landing:e} s restarts");
            }
            for start in &starts[1..] {
                assert!(
                    landings
                        .iter()
                        .any(|landing| (0.0..resolved).contains(&(start - landing))),
                    "{name}: order one from {start:e} s"
                );
            }
        });
    }
}

/// A current quadratic in a charge's rate is no charge's rate itself, so the
/// rate is an unknown of the recurrence.
#[test]
fn the_recurrence_meets_the_differenced_period_map_of_a_current_that_is_no_charges_rate() {
    let model = module(
        "va_rate_map",
        "module va_rate(p, n);\n\
         inout p, n;\n\
         electrical p, n;\n\
         real rate;\n\
         analog begin\n\
         rate = ddt(300p * V(p, n));\n\
         I(p, n) <+ rate * (1.0 + 200.0 * rate);\n\
         end\n\
         endmodule\n",
    );
    let deck = sampler("xc x 0 va_rate", &format!(".va \"{model}\" va_rate"));
    assert_meets_the_map("carried ddt", &deck, &sampler_config(None), 2);
}

/// Three parallel modules, each with a charge, an integral of its voltage
/// that draws current and a rate that enters quadratically, are carried with
/// every row at three times one module's. Each module holds two charges on
/// one voltage.
#[test]
fn the_recurrence_meets_the_differenced_period_map_of_parallel_modules() {
    let model = module(
        "va_parallel_map",
        "module va_parallel(p, n);\n\
         inout p, n;\n\
         electrical p, n;\n\
         real rate;\n\
         analog begin\n\
         rate = ddt(30p * V(p, n));\n\
         I(p, n) <+ ddt(60p * V(p, n)) + rate * (1.0 + 600.0 * rate)\n\
         + idt(V(p, n), 0.0) / 3m;\n\
         end\n\
         endmodule\n",
    );
    let deck = sampler(
        "xc x 0 va_parallel m=3",
        &format!(".va \"{model}\" va_parallel"),
    );
    assert_dependent_charges_meet_the_map(
        "three in parallel",
        &deck,
        &sampler_config(None),
        2,
        true,
    );
}

/// Three charges around a loop: each terminal's current is the difference of
/// two of their rates, so the three rows hold two independent sums of three
/// charges. Each charge is a coordinate of the period all the same.
#[test]
fn the_recurrence_meets_the_differenced_period_map_of_charges_in_a_loop() {
    let model = module(
        "va_loop_map",
        "module va_loop(p, n, r);\n\
         inout p, n, r;\n\
         electrical p, n, r;\n\
         analog begin\n\
         I(p, n) <+ ddt(100p * V(p, n) * (1.0 + 0.2 * V(p, n)));\n\
         I(n, r) <+ ddt(150p * V(n, r) * (1.0 - 0.1 * V(n, r)));\n\
         I(r, p) <+ ddt(80p * V(r, p) * (1.0 + 0.1 * V(r, p)));\n\
         end\n\
         endmodule\n",
    );
    let deck = sampler(
        "xc x y 0 va_loop\nry y 0 1k",
        &format!(".va \"{model}\" va_loop"),
    );
    // The trapezoid restarts a rate on this orbit itself.
    for (method, as_run) in [
        (IntegrationMethod::Trapezoidal, false),
        (IntegrationMethod::Gear2, true),
    ] {
        assert_dependent_charges_meet_the_map(
            &format!("charges in a loop, {method:?}"),
            &deck,
            &sampler_config(Some(method)),
            2,
            as_run,
        );
    }
}

/// A module's capacitor straight on a sine source starts its rate a step's
/// error off, which the trapezoid keeps and alternates, and the circuit takes
/// two steps by other rules. The recurrence names the instance and the time;
/// by Gear's method, which damps it, it carries the module.
#[test]
fn a_rate_the_trapezoid_alternates_is_declined_by_name() {
    let model = module("va_cap_gate", CAPACITOR);
    let models = format!(".va \"{model}\" va_cap");
    for gate in ["xg in 0 va_cap c=300p", "rg in g 0.1\nxg g 0 va_cap c=300p"] {
        let deck = sampler(&format!("c2 x 0 300p\n{gate}"), &models);
        let trapezoid = sampler_config(Some(IntegrationMethod::Trapezoidal));
        let reason = why_declined(&deck, &trapezoid);
        for word in ["'xg'", "`ddt`", "alternate at t = ", "Gear"] {
            assert!(reason.contains(word), "{gate}: {word:?} is in {reason:?}");
        }
        assert_meets_the_map(
            gate,
            &deck,
            &sampler_config(Some(IntegrationMethod::Gear2)),
            2,
        );
    }
}

/// A nested `ddt` that goes on by Gear's rule inside the period.
fn nested_deck(name: &str) -> String {
    let model = module(
        name,
        "module va_nested(a, b);\n\
         inout a, b;\n\
         electrical a, b;\n\
         analog I(a, b) <+ 1e-20 * ddt(ddt(V(a, b) * (1.0 + V(a, b) * V(a, b))));\n\
         endmodule\n",
    );
    format!(
        "nested\nv1 in 0 sin(0 1 1meg)\nx1 in 0 va_nested\nr1 in b 1k\nc1 b 0 100p\n\
         .va \"{model}\" va_nested\n.options trtol=2 reltol=1e-3\n.end\n"
    )
}

/// Where a nested `ddt` goes on by Gear's rule inside the period, its instance
/// takes the step by two rules. The recurrence names the instance and the
/// time, and the period map comes from differences.
#[test]
fn a_nested_ddt_off_the_trapezoid_is_declined_by_name() {
    let config = PssConfig::new(1.0e6).with_tstab(2.0e-6);
    let reason = why_declined(&nested_deck("va_nested_map"), &config);
    for word in ["'x1'", "nested ddt()", "to t = ", "Gear"] {
        assert!(reason.contains(word), "{word:?} is in {reason:?}");
    }
}

/// A gain an `@(initial_step)` sets stays as it is over every period, so it
/// is a coordinate the period keeps, and the orbit's start moves with it.
#[test]
fn the_recurrence_meets_the_differenced_period_map_of_a_gain_an_initial_step_sets() {
    let model = module(
        "va_gain_map",
        "module va_gain(a, b);\n\
         inout a, b;\n\
         electrical a, b;\n\
         real gain;\n\
         analog begin\n\
         @(initial_step) gain = 1.5;\n\
         I(b) <+ (V(b) - gain * V(a)) / 1k;\n\
         end\n\
         endmodule\n",
    );
    let deck = sampler("c2 x 0 300p", &format!(".va \"{model}\" va_gain"))
        .replace("r1 in c 1k\n", "xg in c va_gain\n");
    assert_meets_the_map("kept gain", &deck, &sampler_config(None), 2);
}

/// The phase-locked loop of
/// [`an_idtmod_vco_locks_where_its_phase_advances_one_turn_a_period`]: the
/// `idtmod`'s phase wraps inside the period and its sine does not see it.
#[test]
fn the_recurrence_meets_the_differenced_period_map_of_an_idtmod_loop() {
    let model = idtmod_vco("idtmod_vco_map", "1.0");
    let deck = format!(
        "idtmod pll\n\
         VREF ref 0 SIN(0 1 100k)\n\
         B1 pd 0 V=V(ref)*V(vco)\n\
         RL pd ctl 10k\n\
         CL ctl 0 2n\n\
         XV ctl vco idtmod_vco f0=95k kv=20k\n\
         .va \"{model}\" idtmod_vco\n\
         .end\n"
    );
    assert_meets_the_map(
        "idtmod loop",
        &deck,
        &PssConfig::new(100.0e3).with_tstab(600.0e-6),
        0,
    );
}

/// An `idt` with an assert that never holds over the orbit runs on, and is
/// carried as one without.
#[test]
fn an_idt_whose_assert_never_holds_is_carried() {
    let model = module(
        "va_reset_quiet",
        "module va_reset(a, b, r);\n\
         inout a, b, r;\n\
         electrical a, b, r;\n\
         analog V(b) <+ idt((V(a) - V(b)) / 300n, 0.0, V(r) > 0.5);\n\
         endmodule\n",
    );
    let deck = sampler("c2 x 0 300p", &format!(".va \"{model}\" va_reset"))
        .replace(
            "r1 in c 1k\n",
            "xl in c r va_reset\nrl c 0 1k\nvr r 0 pulse(0 0.4 0.2u 10n 10n 0.1u 1u)\n",
        )
        .replace("c1 c 0 300p\n", "");
    assert_meets_the_map("quiet assert", &deck, &sampler_config(None), 2);
}

/// Why the recurrence of `deck`'s orbit is declined.
fn why_declined(deck: &str, config: &PssConfig) -> String {
    on_orbit(deck, config, |orbit, image, z, mesh| {
        let declined = orbit
            .linearize(image, z, mesh)
            .expect("the traversal runs")
            .err();
        let Some(Declined(Some(obstacle))) = declined else {
            panic!("the recurrence is declined by name: {declined:?}");
        };
        eprintln!("{}", obstacle.sentence);
        obstacle.sentence
    })
}

/// A module by its name and source, how the deck instantiates it, and what
/// the recurrence says of it.
type Unstated = (
    &'static str,
    &'static str,
    &'static str,
    &'static [&'static str],
);

/// Instances whose state the recurrence does not state.
const UNSTATED: [Unstated; 9] = [
    (
        "va_saw",
        "module va_saw(a);\ninout a;\nelectrical a;\n\
             analog V(a) <+ idtmod(2.0e6 + 0.0 * V(a), 0.25, 1.0);\nendmodule\n",
        "xs s va_saw\nrs s 0 1k",
        &["'xs'", "`idtmod`", "jump", "sin(2*pi*phase)"],
    ),
    (
        "va_reset",
        "module va_reset(a, b, r);\ninout a, b, r;\nelectrical a, b, r;\n\
             analog V(b) <+ idt(V(a) / 1u, 0.0, V(r) > 0.5);\nendmodule\n",
        "xs b s r va_reset\nrs s 0 1k\nvr r 0 pulse(0 1 0.2u 10n 10n 0.1u 1u)",
        &["'xs'", "restarts an `idt`", "its assert is nonzero at t = "],
    ),
    (
        // The integral stays at its initial value, where a restart
        // changes nothing it holds.
        "va_reset_at_rest",
        "module va_reset_at_rest(a, b, r);\ninout a, b, r;\nelectrical a, b, r;\n\
             analog V(b) <+ idt(0.0 * V(a), 0.0, V(r) > 0.5);\nendmodule\n",
        "xs b s r va_reset_at_rest\nrs s 0 1k\nvr r 0 pulse(0 1 0.2u 10n 10n 0.1u 1u)",
        &["'xs'", "restarts an `idt`", "its assert is nonzero at t = "],
    ),
    (
        "va_child_reset",
        "module child(a, b, r);\ninout a, b, r;\nelectrical a, b, r;\n\
             analog V(b) <+ idt(0.0 * V(a), 0.0, V(r) > 0.5);\nendmodule\n\
         module va_child_reset(a, b, r);\ninout a, b, r;\nelectrical a, b, r;\n\
             child sub(a, b, r);\nendmodule\n",
        "xs b s r va_child_reset\nrs s 0 1k\nvr r 0 pulse(0 1 0.2u 10n 10n 0.1u 1u)",
        &["'xs'", "restarts an `idt`", "its assert is nonzero at t = "],
    ),
    (
        "va_user_slot",
        "module va_user_slot(a, b);\ninout a, b;\nelectrical a, b;\n\
             real \\$rspice$idt_start$4 ;\nanalog begin\n\
             if (V(a) > 0.0) \\$rspice$idt_start$4 = V(a);\n\
             V(b) <+ \\$rspice$idt_start$4 ;\nend\nendmodule\n",
        "xs in s va_user_slot\nrs s 0 1k",
        &["'xs'", "changes `$rspice$idt_start$4`", "at t = "],
    ),
    (
        "va_keep",
        "module va_keep(a, b);\ninout a, b;\nelectrical a, b;\nreal kept;\n\
             analog begin\nif (V(a) > 0.0) kept = V(a);\nV(b) <+ kept;\nend\nendmodule\n",
        "xs in s va_keep\nrs s 0 1k",
        &["'xs'", "changes `kept`", "at t = "],
    ),
    (
        "va_timed",
        "module va_timed(a);\ninout a;\nelectrical a;\n\
             analog V(a) <+ sin(6.283185307179586e6 * $abstime);\nendmodule\n",
        "xs s va_timed\nrs s 0 1k",
        &["'xs'", "reads `$abstime`"],
    ),
    (
        "va_crossing",
        "module va_crossing(a, b);\ninout a, b;\nelectrical a, b;\nreal held;\n\
             analog begin\n@(cross(V(a), +1)) held = 0.3;\nV(b) <+ held;\nend\nendmodule\n",
        "xs in s va_crossing\nrs s 0 1k",
        &["'xs'", "uses `cross`"],
    ),
    (
        "va_ramp",
        "module va_ramp(a, b);\ninout a, b;\nelectrical a, b;\n\
             analog V(b) <+ transition(V(a) > 0.0, 0, 20n);\nendmodule\n",
        "xs in s va_ramp\nrs s 0 1k",
        &["'xs'", "uses `transition`"],
    ),
];

/// The sampler with `instance` of the module `name`, whose source is
/// `source`, beside it.
fn unstated_deck(name: &str, source: &str, instance: &str) -> String {
    let model = module(name, source);
    sampler("c2 x 0 300p", &format!(".va \"{model}\" {name}"))
        .replace("r2 x 0 2k\n", &format!("r2 x 0 2k\n{instance}\n"))
}

/// An instance whose state the recurrence does not state is declined, and
/// the reason names it and what it does.
#[test]
fn an_instance_the_recurrence_does_not_state_is_declined_by_what_it_does() {
    for (name, source, instance, words) in UNSTATED {
        let reason = why_declined(
            &unstated_deck(name, source, instance),
            &sampler_config(None),
        );
        for word in words {
            assert!(reason.contains(word), "{name}: {word:?} is in {reason:?}");
        }
    }
}

/// A module the recurrence declines keeps its PSS: the search takes the
/// map's differences, and says that no recurrence confirmed them.
#[test]
fn a_declined_instance_keeps_its_orbit_on_differences() {
    let model = module(
        "va_saw_orbit",
        "module va_saw(a);\ninout a;\nelectrical a;\n\
         analog V(a) <+ idtmod(2.0e6 + 0.0 * V(a), 0.25, 1.0);\nendmodule\n",
    );
    let deck = sampler(
        "c2 x 0 300p\nxs s va_saw\nrs s 0 1k",
        &format!(".va \"{model}\" va_saw"),
    );
    let netlist = Netlist::parse(&deck).expect("the deck parses");
    let event = Engine::new(SimulationConfig::default())
        .run_event_pss(&netlist, None, &sampler_config(None), None, &NoAbort)
        .expect("the orbit solves");
    assert!(!event.analysis.recurrence_confirmed);
}

/// A module the recurrence carries has its orbit confirmed by it.
#[test]
fn a_carried_instances_orbit_is_confirmed_by_the_recurrence() {
    let model = module("va_cap_orbit", CAPACITOR);
    let deck = sampler("xc x 0 va_cap c=300p", &format!(".va \"{model}\" va_cap"));
    let netlist = Netlist::parse(&deck).expect("the deck parses");
    let event = Engine::new(SimulationConfig::default())
        .run_event_pss(&netlist, None, &sampler_config(None), None, &NoAbort)
        .expect("the orbit solves");
    assert!(event.analysis.recurrence_confirmed);
}

/// A comparator that watches one threshold with a rising and a falling
/// `cross` changes state twice a period: each way fires the detector of that
/// way, and the other one's silent crossing is no event. Counted as one, the
/// two would be simultaneous and the orbit's order ambiguous.
///
/// Its input is a sine without an offset, high for half the period, and its
/// output's two ramps are alike, so the output's mean is one half. The
/// waveform's samples date each corner to within the longest step.
#[test]
fn a_comparator_with_a_detector_each_way_changes_state_twice_a_period() {
    let model = module(
        "va_comparator",
        "module va_comparator(a, y);\ninout a, y;\nelectrical a, y;\nreal q;\n\
         analog begin\n\
         @(initial_step) q = 0;\n\
         @(cross(V(a), +1)) q = 1;\n\
         @(cross(V(a), -1)) q = 0;\n\
         V(y) <+ transition(q, 0, 20n, 20n);\nend\nendmodule\n",
    );
    let deck = format!(
        "comparator\n\
         vin in 0 sin(0 1 1meg)\n\
         r1 in c 1k\n\
         c1 c 0 30p\n\
         xq c y va_comparator\n\
         r2 y f 1k\n\
         c2 f 0 30p\n\
         .va \"{model}\" va_comparator\n.end\n"
    );
    let config = PssConfig::new(1.0e6).with_tstab(1.0e-6);
    let fired = on_orbit(&deck, &config, |orbit, image, z, mesh| {
        let period = orbit.traverse(image, z, mesh).expect("one period");
        let mut fired: Vec<String> = period
            .events
            .iter()
            .filter(|event| event.state_dependent)
            .map(|event| orbit.basis.discrete_name(event.quantity).to_string())
            .collect();
        fired.sort();
        fired
    });
    assert_eq!(fired.len(), 2, "{fired:?}");
    assert_ne!(fired[0], fired[1]);
    let netlist = Netlist::parse(&deck).expect("the deck parses");
    let event = Engine::new(SimulationConfig::default())
        .run_event_pss(&netlist, None, &config, None, &NoAbort)
        .expect("the orbit solves");
    let result = &event.analysis.result;
    let longest = result
        .time
        .windows(2)
        .map(|pair| pair[1] - pair[0])
        .fold(0.0, Value::max);
    let mean = mean(result, "y");
    let allowed = longest / 1.0e-6;
    assert!(
        (mean - 0.5).abs() <= allowed,
        "the output's mean is {mean}, not 0.5 to {allowed:e}"
    );
}

/// A phase that nothing pulls back repeats from any start, so the PSS keeps
/// the one the stabilization handed over, and noise in the phase's input,
/// which is zero in a steady state, does not change it: the recurrence states
/// the noisy module's period, the quiet one's is differenced, and both are the
/// same orbit.
///
/// The phase is `f₀·t` from zero, a whole number of turns at the period's
/// start. The stabilization's ten turns round it by an ulp of them a step, and
/// the sine by 2π times that. Everything else the quiet run corrects by
/// differences, which read a column to an ulp over their step a point.
#[test]
fn noise_in_a_free_phase_leaves_the_steady_state_as_it_was() {
    let start = |name: &str, noise: &str| {
        let model = module(
            name,
            &format!(
                "module {name}(out);\n\
                 inout out;\n\
                 electrical out;\n\
                 analog V(out) <+ sin(6.283185307179586\n\
                 * idtmod(100.0e3{noise}, 0.0, 1.0, 0.0));\n\
                 endmodule\n"
            ),
        );
        let netlist = Netlist::parse(&format!(
            "a free-running phase closes a switch\n\
                 xv vco {name}\n\
                 rv vco 0 1k\n\
                 vd d 0 dc 1\n\
                 s1 d sw vco 0 swm\n\
                 rs sw 0 1k\n\
                 eb g 0 sw 0 1\n\
                 rf g f 10k\n\
                 cf f 0 1n\n\
                 .model swm sw vt=0 vh=0.1 ron=1 roff=1meg\n\
                 .va \"{model}\" {name}\n.end\n"
        ))
        .expect("the deck parses");
        let config = PssConfig::new(100.0e3).with_tstab(100.0e-6);
        let point = Engine::new(SimulationConfig::default())
            .run_pss_operating_point_with_abort(&netlist, config, &NoAbort)
            .expect("the orbit certifies");
        let result = &point.analysis().result;
        let read = |node| waveform(result, node)[0];
        (
            point.analysis().recurrence_confirmed,
            result.time.len() as Value,
            [read("vco"), read("f")],
        )
    };
    let (exact, points, noisy) = start("free_noisy", " + white_noise(1.0, \"fm\")");
    let (differenced, _, quiet) = start("free_quiet", "");
    assert!(exact && !differenced);
    eprintln!("{points} points, V(vco) and V(f): {noisy:?} with noise, {quiet:?} without");
    let ulps = points * Value::EPSILON;
    for sine in [noisy[0], quiet[0]] {
        assert!(
            sine.abs() <= 2.0 * std::f64::consts::PI * 10.0 * 10.0 * ulps,
            "{sine:e}"
        );
    }
    let apart = (noisy[1] - quiet[1]).abs();
    assert!(apart <= ulps / 1.0e-4, "V(f) is {apart:e} apart");
}
