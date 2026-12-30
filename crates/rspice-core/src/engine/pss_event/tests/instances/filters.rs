//! Verilog-A `laplace_*` and `zi_*` filters in the recurrence of an event-shot period.

use super::*;
use crate::engine::pss_event::mesh;

/// The sampler with the filter `transfer`, of the input's voltage less
/// `feedback` times its output's, for the lag that drives the switch.
fn filtered(name: &str, transfer: &str, feedback: &str) -> String {
    let model = module(
        name,
        &format!(
            "module {name}(a, b);\n\
             inout a, b;\n\
             electrical a, b;\n\
             analog V(b) <+ {transfer};\n\
             endmodule\n"
        )
        .replace("@", &format!("V(a){feedback}")),
    );
    sampler("c2 x 0 300p", &format!(".va \"{model}\" {name}"))
        .replace("r1 in c 1k\n", &format!("xl in c {name}\nrl c 0 1k\n"))
        .replace("c1 c 0 300p\n", "")
}

/// [`assert_meets_the_map`] on a mesh of even steps, cleared around its
/// landings as the solve clears it. A filter that still rings after the
/// stabilization moves them from where the run before the period had them, in
/// among the short steps that run took after each.
///
/// A search dates a landing to 1e-9 of the step it is in. It nears the crossing
/// of a control that bends from one side, and always stops there. The chord of
/// a control on a ramp is the control, so its search stops at the crossing
/// itself or one such time before it, as rounding has it. The switch turns
/// V(x) by at most the 1 V behind 1k that charges its 300p, and an end lies
/// that much off for each of the two landings `on_ramps`.
fn assert_filter_meets_the_map(name: &str, deck: &str, config: &PssConfig, on_ramps: bool) {
    const STEPS: u32 = 256;
    let turned = 1.0 / (1.0e3 * 300.0e-12);
    let landed = if on_ramps {
        2.0 * turned * 1.0e-9 * config.period() / Value::from(STEPS)
    } else {
        0.0
    };
    on_orbit(deck, config, |orbit, image, z, _| {
        let even: Vec<Value> = (1..=STEPS)
            .map(|step| image.time + Value::from(step) / Value::from(STEPS) * config.period())
            .collect();
        let period = orbit.traverse(image, z, &even).expect("one period");
        let landings = mesh::landings(&period, &even);
        let last = even.last().copied();
        let clear = mesh::clear_of(&even, &landings, image.time, |time| Some(time) == last);
        let columns = coordinates(orbit, z);
        assert_meets_within(name, orbit, image, (z, &clear), (2, landed), &columns);
    });
}

/// A filter drives the switch, so where its states start moves both
/// landings: a pole, two complex poles of quality 30 beside the drive, a
/// filter that passes a fifth of its input at once inside a loop, and one
/// filter in the input of another.
#[test]
fn the_recurrence_meets_the_differenced_period_map_of_filters_that_move_a_switch() {
    let quality = |frequency: f64, q: f64| {
        let w = std::f64::consts::TAU * frequency;
        format!("{{1}},{{1,{:e},{:e}}}", 1.0 / (q * w), 1.0 / (w * w))
    };
    let cases = [
        ("va_pole", "laplace_nd(@,{1},{1,3e-7})".to_owned(), ""),
        (
            "va_ring",
            format!("0.25*laplace_nd(@,{})", quality(1.05e6, 30.0)),
            "",
        ),
        (
            "va_lead",
            "2*laplace_nd(@,{1,1e-7},{1,5e-7})".to_owned(),
            "-V(b)",
        ),
        (
            "va_nested",
            "laplace_nd(@+0.5*laplace_nd(V(a),{1,1e-7},{1,2e-7}),{1,2e-7},{1,5e-7})".to_owned(),
            "",
        ),
    ];
    for (name, transfer, feedback) in cases {
        let deck = filtered(name, &transfer, feedback);
        for method in [IntegrationMethod::Trapezoidal, IntegrationMethod::Gear2] {
            let config = sampler_config(Some(method));
            assert_filter_meets_the_map(&format!("{name}, {method:?}"), &deck, &config, false);
        }
    }
}

/// The rate of a filter's output, which the switch reads. The charge it
/// differentiates is a function of the filter's states, so a period that
/// starts with one moved alone starts the rate off. Gear's method damps that,
/// where the trapezoid alternates it past the switch's threshold: by the
/// trapezoid the map is met along what a period can end with.
#[test]
fn the_recurrence_meets_the_differenced_period_map_of_the_rate_of_a_filter() {
    let transfer = "1e-7*ddt(laplace_nd(@,{1},{1,1e-7}))+0.5*V(a)";
    let deck = filtered("va_filter_rate", transfer, "");
    let config = sampler_config(Some(IntegrationMethod::Gear2));
    assert_filter_meets_the_map("rate of a filter", &deck, &config, false);
    let trapezoid = sampler_config(Some(IntegrationMethod::Trapezoidal));
    on_orbit(&deck, &trapezoid, |orbit, image, z, mesh| {
        let directions = period_ends(orbit, image, (z, mesh));
        assert!(
            directions.iter().any(|(name, _)| name.contains("filter")),
            "a filter's state outlasts a period"
        );
        let name = "rate of a filter by the trapezoid";
        assert_meets_along(name, orbit, image, (z, mesh), 2, &directions);
    });
}

/// A sampled filter of eight samples a period drives the switch: on ramps that
/// the threshold is crossed on, where what it holds moves both landings; in a
/// loop through its own output; on ramps with no rest between them, one of
/// which is under way where the period starts; and by jumps, at which the
/// switch changes when the filter samples.
#[test]
fn the_recurrence_meets_the_differenced_period_map_of_samplers_that_move_a_switch() {
    let ramped = |ramp: &str, den: &str| format!("zi_nd(@,{{0.5}},{{{den}}},1.25e-7,{ramp},3e-8)");
    let cases = [
        ("va_ramped", ramped("1e-7", "1,-0.5"), ""),
        ("va_sampled_loop", ramped("1e-7", "1,-0.2,0.1"), "-0.5*V(b)"),
        ("va_never_still", ramped("1.25e-7", "1,-0.5"), ""),
    ];
    for (name, transfer, feedback) in cases {
        let deck = filtered(name, &transfer, feedback);
        for method in [IntegrationMethod::Trapezoidal, IntegrationMethod::Gear2] {
            let config = sampler_config(Some(method));
            assert_filter_meets_the_map(&format!("{name}, {method:?}"), &deck, &config, true);
        }
    }
    let jumping = filtered("va_jumping", "0", "").replace(".end\n", "");
    let model = module(
        "va_jumps",
        "module va_jumps(a, b);\n\
         inout a, b;\n\
         electrical a, b;\n\
         real y;\n\
         analog begin\n\
         y = zi_nd(V(a), {0.3, 0.2}, {1, -0.5}, 1.25e-7, 0, 3e-8);\n\
         V(b) <+ y;\n\
         end\n\
         endmodule\n",
    );
    let deck = format!("{jumping}.va \"{model}\" va_jumps\n.end\n")
        .replace("xl in c va_jumping", "xl in c va_jumps");
    assert_filter_meets_the_map("va_jumps", &deck, &sampler_config(None), false);
}

/// Three modules in parallel, each a current of a filter whose input's gain
/// an `@(initial_step)` sets, with a filter beside it in the branch a
/// parameter does not take: that one runs on, and nothing reads it.
#[test]
fn the_recurrence_meets_the_differenced_period_map_of_a_filter_nothing_reads() {
    let model = module(
        "va_switched_filter",
        "module va_switched_filter(a, b);\n\
         inout a, b;\n\
         electrical a, b;\n\
         parameter integer on = 1;\n\
         real gain, y;\n\
         analog begin\n\
         @(initial_step) gain = 1.5;\n\
         if (on) y = laplace_nd(gain * V(a), {1}, {1, 3e-7});\n\
         else y = laplace_nd(V(a), {1}, {1, 2e-7, 1e-14});\n\
         I(b) <+ (V(b) - y) / 3k;\n\
         end\n\
         endmodule\n",
    );
    let deck = sampler(
        "c2 x 0 300p",
        &format!(".va \"{model}\" va_switched_filter"),
    )
    .replace("r1 in c 1k\n", "xl in c va_switched_filter m=3\n");
    on_orbit(&deck, &sampler_config(None), |orbit, image, z, mesh| {
        let columns = coordinates(orbit, z);
        let filters = columns.iter().filter(|(name, _)| name.contains("filter"));
        assert_eq!(filters.count(), 3, "{columns:?}");
        assert_meets_along("filter nothing reads", orbit, image, (z, mesh), 2, &columns);
    });
}

/// A filter's states are powers of its poles' speed apart, and its
/// coordinates are not: written and read, they come back bit for bit, and
/// none is larger over the period than a few times the output.
#[test]
fn a_filters_coordinates_are_of_its_outputs_size_and_round_trip() {
    let w = std::f64::consts::TAU * 1.0e9;
    let transfer = format!(
        "laplace_nd(@,{{1}},{{1,{:e},{:e},{:e}}})",
        2.0 / w,
        2.0 / w.powi(2),
        w.powi(-3)
    );
    let deck = filtered("va_fast", &transfer, "");
    on_orbit(&deck, &sampler_config(None), |orbit, image, z, mesh| {
        let period = orbit.traverse(image, z, mesh).expect("one period");
        assert_eq!(period.filter_peaks.coordinates.len(), 3);
        // The output is the input to one part in a hundred: ω/ω_c is 1e-3.
        let output = period.filter_peaks.outputs[0];
        assert!((output - 1.0).abs() <= 1.0e-2, "{output}");
        // The coordinate of the output's own state is at most twice it: its
        // weight is a power of two within a factor two of C, and each
        // derivative of it is ω/ω_c of the last.
        let largest = period
            .filter_peaks
            .coordinates
            .iter()
            .fold(0.0_f64, |m, v| m.max(*v));
        assert!(
            (0.5..=2.0).contains(&(largest / output)),
            "{:?}",
            period.filter_peaks
        );
        let moved: Vec<Value> = z.iter().map(|z| z * (1.0 + 1.0e-3) + 1.0e-3).collect();
        let written = orbit.basis.write(image, &moved).expect("a finite point");
        let read = orbit.basis.read(&written).expect("the same coordinates");
        let bits = |z: &[Value]| z.iter().map(|z| z.to_bits()).collect::<Vec<_>>();
        assert_eq!(bits(&read), bits(&moved));
    });
}
