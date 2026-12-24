//! A module linear in its unknowns that neither integrates nor reads the time
//! is evaluated once, and the time steps after stamp what that found. Each
//! circuit here is solved with such modules and with the same equations read
//! through a variable of the module, which are evaluated wherever they are
//! stamped. A debug build of the engine also compares every kept stamp with an
//! evaluation at the point it is stamped for.

use crate::transient_checkpoint::assert_scheduled_deck_resumes_exactly;
use crate::veriloga_source_fixture::Fixture;
use rspice_core::engine::{Engine, SimulationConfig, TransientResult};
use rspice_core::netlist::Netlist;

/// One module per thing a coefficient or a source may be made from.
const MODULES: &str = r#"`include "disciplines.vams"
module conduct(p, n);
    inout p, n; electrical p, n;
    parameter real r = 1000.0;
    parameter real tc = 0.0;
    real volts, g, stepping;
    analog begin
        volts = V(p, n);
        g = (1.0 + tc * ($temperature - 300.15)) / r;
        if (analysis("tran")) stepping = 1.0; else stepping = 0.0;
        I(p, n) <+ g * VOLTS + $simparam("gmin", 0.0) * VOLTS;
        I(p, n) <+ stepping * 1.0e-6 * $mfactor;
    end
endmodule
module series(p, n);
    inout p, n; electrical p, n;
    parameter real r = 10.0;
    parameter real offset = 0.0;
    real amps;
    analog begin
        amps = I(p, n);
        V(p, n) <+ r * AMPS + offset;
    end
endmodule
module store(p, n);
    inout p, n; electrical p, n;
    parameter real c = 1.0e-9;
    analog I(p, n) <+ ddt(c * V(p, n));
endmodule
module junction(p, n);
    inout p, n; electrical p, n;
    analog I(p, n) <+ 1.0e-14 * (limexp(V(p, n) / 0.02585) - 1.0);
endmodule
"#;

/// The modules evaluated once, or with every unknown read through a variable.
fn modules(once: bool) -> String {
    let (volts, amps) = if once {
        ("V(p, n)", "I(p, n)")
    } else {
        ("volts", "amps")
    };
    let mut source = MODULES.replace("VOLTS", volts).replace("AMPS", amps);
    if once {
        source = source
            .replace("        volts = V(p, n);\n", "")
            .replace("        amps = I(p, n);\n", "")
            .replace("real volts, g", "real g")
            .replace("    real amps;\n", "");
    }
    source
}

/// Pulse edges for breakpoints and short steps, a junction for further Newton
/// iterations and given-up steps, charges for the history.
fn deck(source: &str) -> String {
    format!(
        "* linear modules among others\n\
         vin in 0 pulse(0 2 100n 1n 1n 300n 800n)\n\
         x1 in a series r=50 offset=0.01\n\
         x2 a b conduct r=1k tc=2m\n\
         x3 b 0 store c=20p\n\
         x4 b 0 junction\n\
         x5 b c series r=5\n\
         x6 c 0 conduct r=10k m=3\n\
         x7 a c store c=5p\n\
         .hdl \"{source}\"\n\
         .temp 60\n\
         .tran 2n 2u\n\
         .end\n"
    )
}

fn written(fixture: &Fixture, once: bool) -> String {
    fixture
        .write(if once { "once.va" } else { "each.va" }, &modules(once))
        .display()
        .to_string()
        .replace('\\', "/")
}

fn solve(deck: &str, config: SimulationConfig) -> TransientResult {
    let netlist = Netlist::parse(deck).expect("the deck parses");
    Engine::new(config)
        .run_tran(&netlist, 2.0e-6, 2.0e-9)
        .expect("the transient runs")
}

#[test]
fn a_module_evaluated_once_gives_the_waveforms_of_one_evaluated_at_every_stamp() {
    let fixture = Fixture::new("linear_module_stamps");
    let grid = (0..=1000)
        .map(|step| f64::from(step) * 2.0e-9)
        .collect::<Vec<_>>();
    let locked = SimulationConfig {
        locked_time_grid: Some(std::sync::Arc::new(grid)),
        ..SimulationConfig::default()
    };
    let [once, each] =
        [true, false].map(|once| solve(&deck(&written(&fixture, once)), locked.clone()));
    assert_eq!(once.time, each.time);
    assert_eq!(once.node_names, each.node_names);
    for (name, (once, each)) in once
        .node_names
        .iter()
        .zip(once.voltages.iter().zip(&each.voltages))
    {
        for (row, (once, each)) in once.iter().zip(each).enumerate() {
            assert!(
                (once - each).abs() <= 1.0e-12 * each.abs().max(1.0),
                "{name} row {row}: {once} evaluated once, {each} at every stamp"
            );
        }
    }
}

/// After its edge the source drives two nodes that 10 mF tie together with
/// 1e10 S and more, and the rounding of that swallows the microsiemens to
/// ground. The solves of such steps are refused and repeated, with the stamps
/// the modules keep, and only so does the run come to its end: at the voltage
/// of the resistor to ground, which carries all of the current.
#[test]
fn a_solve_refused_for_its_rounding_is_repeated_with_the_stamps_the_modules_keep() {
    let fixture = Fixture::new("linear_module_repeated_solve");
    // Evaluated once, and at every stamp.
    for (file, volts, before, after) in [
        ("once.va", "V(p, n)", "analog", ""),
        (
            "each.va",
            "volts",
            "real volts; analog begin volts = V(p, n);",
            "end",
        ),
    ] {
        let source = fixture.write(
            file,
            &format!(
                "`include \"disciplines.vams\"
                 module conduct(p, n); inout p, n; electrical p, n; parameter real r = 1.0;
                 {before} I(p, n) <+ {volts} / r; {after} endmodule
                 module store(p, n); inout p, n; electrical p, n; parameter real c = 1.0;
                 {before} I(p, n) <+ ddt(c * {volts}); {after} endmodule
                 "
            ),
        );
        let config = SimulationConfig::default();
        let tolerances = config.convergence_config.clone();
        let result = solve(
            &format!(
                "* nodes tied together\n\
                 .hdl \"{}\"\n\
                 i1 0 a pulse(0 1u 1u 1p 1p 1 2)\n\
                 x1 a b store c=10m\n\
                 x2 a b conduct r=1\n\
                 x3 b 0 conduct r=1meg\n\
                 .end\n",
                source.display().to_string().replace('\\', "/")
            ),
            config,
        );
        let b = result.try_voltage_waveform_named("b").expect("waveform");
        for (time, b) in result.time.iter().zip(b) {
            let expected = ((time - 1.0e-6) / 1.0e-12).clamp(0.0, 1.0);
            let allowed = tolerances.voltage_reltol * expected + tolerances.voltage_abstol;
            assert!(
                (b - expected).abs() <= allowed,
                "{file}: V(b) = {b:.6e} at {time:.6e} s, expected {expected:.6e}"
            );
        }
    }
}

/// Nothing of a kept stamp is in a checkpoint, so the run resumed from one
/// finds it again, to the bit.
#[test]
fn a_resumed_run_finds_the_stamps_it_keeps_to_the_bit() {
    let fixture = Fixture::new("linear_module_resume");
    assert_scheduled_deck_resumes_exactly(
        "linear modules",
        &deck(&written(&fixture, true)),
        2.0e-6,
        0.9e-6,
        2.0e-9,
        SimulationConfig::default(),
    );
}

/// The operating point fixes `g`; the first time step finds `stepping`.
#[test]
fn a_variable_no_unknown_reaches_reads_as_of_the_running_analysis() {
    let fixture = Fixture::new("linear_module_variables");
    let source = modules(true).replace(
        "real g, stepping;",
        "(* desc = \"g\" *) real g; (* desc = \"stepping\" *) real stepping;",
    );
    let path = fixture.write("described.va", &source).display().to_string();
    let result = solve(&deck(&path.replace('\\', "/")), SimulationConfig::default());
    let recorded = |variable: &str| {
        &result
            .device_op_traces
            .iter()
            .find(|trace| {
                trace.device_name.eq_ignore_ascii_case("x2") && trace.parameter == variable
            })
            .unwrap_or_else(|| panic!("x2 records {variable}"))
            .values
    };
    let g = (1.0 + 2.0e-3 * (333.15 - 300.15)) / 1.0e3;
    assert!(
        recorded("g")
            .iter()
            .all(|&value| (value - g).abs() <= 1.0e-15)
    );
    assert!(recorded("stepping")[1..].iter().all(|&value| value == 1.0));
}

/// A coefficient without a value is reported from the time step it is stamped
/// for, naming the instance, as an evaluation there reports it.
#[test]
fn a_coefficient_without_a_value_is_reported_as_an_evaluation_reports_it() {
    let fixture = Fixture::new("linear_module_error");
    let [once, each] = [true, false].map(|once| {
        let source = modules(once).replace(
            "g = (1.0 + tc * ($temperature - 300.15)) / r;",
            "g = 1.0 / (analysis(\"tran\") ? 0.0 : r);",
        );
        let path = fixture
            .write(if once { "once.va" } else { "each.va" }, &source)
            .display()
            .to_string();
        let netlist = Netlist::parse(&deck(&path.replace('\\', "/"))).expect("the deck parses");
        Engine::new(SimulationConfig::default())
            .run_tran(&netlist, 2.0e-6, 2.0e-9)
            .expect_err("a division by zero has no value")
            .to_string()
    });
    // The two sources word the contribution their own way.
    let [once, each] = [&once, &each].map(|error| error.split_once(" (").expect("a quote").0);
    assert_eq!(once, each);
    assert!(
        once.contains("'x2'") && once.ends_with("contribution 0"),
        "{once}"
    );
}
